//go:build linux && scarf_static && (amd64 || arm64)

package scarf

import (
	"bytes"
	"compress/gzip"
	"crypto/rand"
	"crypto/sha256"
	"debug/elf"
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"runtime"
	"strings"
	"structs"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
	"unsafe"
)

const (
	staticMagic   uint64 = 0x5343_4152_4653_5441 // "SCARFSTA"
	staticVersion uint32 = 3

	staticMaxWorkers   = 64
	staticMaxArgs      = 32
	staticInlineArgs   = 5
	staticOverflowArgs = staticMaxArgs - staticInlineArgs
	staticMaxAsyncCB   = 32
	staticWakeRingCap  = 1024
	staticWakeRingMask = staticWakeRingCap - 1

	reqCall       uint32 = 1
	reqCbDone     uint32 = 2
	reqShutdown   uint32 = 3
	reqNestedCall uint32 = 4

	respDone       uint32 = 1
	respCbReq      uint32 = 2
	respNestedDone uint32 = 3

	asyncCbFree    uint32 = 0
	asyncCbClaimed uint32 = 1
	asyncCbReq     uint32 = 2
	asyncCbDone    uint32 = 3
	asyncCbRunning uint32 = 4

	wakeKindWake uint32 = 1

	futexWaitPrivate uintptr = 128
	futexWakePrivate uintptr = 129

	// Linux clone flags: share VM/FS/FILES/SIGHAND/THREAD + kernel TID lifecycle.
	cloneVM            uintptr = 0x00000100
	cloneFS            uintptr = 0x00000200
	cloneFiles         uintptr = 0x00000400
	cloneSighand       uintptr = 0x00000800
	cloneThread        uintptr = 0x00010000
	cloneChildCleartid uintptr = 0x00200000
	cloneChildSettid   uintptr = 0x01000000

	// Linux ELF auxv tags.
	atNull   uint64 = 0
	atPhdr   uint64 = 3
	atPhent  uint64 = 4
	atPhnum  uint64 = 5
	atPagesz uint64 = 6
	atBase   uint64 = 7
	atEntry  uint64 = 9
	atRandom uint64 = 25

	staticMinBootStackSize = 2 * 1024 * 1024
	staticBootTimeout      = 10 * time.Second
)

func cloneStartThread(flags, childSP, entryAddr, childTidPtr uintptr) int64
func cpuPause()

type staticCallSlot struct {
	_ structs.HostLayout

	// Cache line 0 (bytes 0..63): Go -> Rust
	reqSeq       atomic.Uint32
	reqKind      uint32
	rustSleeping atomic.Uint32
	argc         uint32
	fnPtr        uintptr
	argsLo       [staticInlineArgs]uintptr

	// Cache line 1 (bytes 64..127): Rust -> Go
	respSeq    atomic.Uint32
	respKind   uint32
	goSleeping atomic.Uint32
	_rpad0     uint32
	ret        uintptr
	_rpad1     [40]byte

	// Cache lines 2..7 (bytes 128..511): overflow args & callbacks
	argsHi   [staticOverflowArgs]uintptr
	cbArgs   [7]uintptr
	cbRet    uintptr
	_tailPad [104]byte
}

type staticAsyncCbSlot struct {
	_            structs.HostLayout
	state        atomic.Uint32
	rustSleeping atomic.Uint32
	cbArgs       [7]uintptr
	cbRet        uintptr
	_pad         [56]byte
}

type staticWakeEvent struct {
	_    structs.HostLayout
	seq  atomic.Uint64
	cbID uint64
	kind uint32
	_pad uint32
}

type staticControlBlock struct {
	_                 structs.HostLayout
	magic             uint64
	version           uint32
	ready             atomic.Uint32
	shutdown          atomic.Uint32
	spinIters         uint32
	trampolineAddr    atomic.Uintptr
	workerCount       atomic.Uint32
	wantWorkers       atomic.Uint32
	asyncCbNotify     atomic.Uint32
	asyncCbGoSleeping atomic.Uint32
	wakeHead          atomic.Uint64
	wakeTail          atomic.Uint64
	structSize        uint64
	slotsOffset       uint64
	asyncCbOffset     uint64
	wakeRingOffset    uint64
	childTid          atomic.Uint32
	spawnCapped       atomic.Uint32
	_hdrPad           [24]byte
	slots             [staticMaxWorkers]staticCallSlot
	asyncCbSlots      [staticMaxAsyncCB]staticAsyncCbSlot
	wakeRing          [staticWakeRingCap]staticWakeEvent
}

// Compile-time layout assertions matching Rust `static_runtime.rs`.
var (
	_ [512]byte = [unsafe.Sizeof(staticCallSlot{})]byte{}
	_ [64]byte  = [unsafe.Offsetof(staticCallSlot{}.respSeq)]byte{}
	_ [128]byte = [unsafe.Offsetof(staticCallSlot{}.argsHi)]byte{}
	_ [128]byte = [unsafe.Sizeof(staticAsyncCbSlot{})]byte{}
	_ [24]byte  = [unsafe.Sizeof(staticWakeEvent{})]byte{}
	_ [128]byte = [unsafe.Offsetof(staticControlBlock{}.slots)]byte{}
)

type kernelSigaction struct {
	_        structs.HostLayout
	handler  uintptr
	flags    uint64
	restorer uintptr
	mask     uint64
}

type slotSeqState struct {
	claimed  atomic.Uint32
	cbBorrow atomic.Uint32 // 0 = not in cb, 1 = paused in cb (borrowable), 2 = borrowed by nested call
	reqSeq   uint32
	respSeq  uint32
	_        [48]byte
}

type slotHint struct {
	idx int
}

type staticImage struct {
	base           uintptr
	end            uintptr
	mem            []byte
	ctrlMem        []byte
	stackMem       []byte
	ctrl           *staticControlBlock
	trampolineAddr uintptr
	syms           map[string]uintptr

	knownCount  atomic.Uint32
	hintRR      atomic.Uint32
	slotWaiters atomic.Int32
	slotNotify  atomic.Uint32
	growMu      sync.Mutex
	goSpin      uint32
	hintPool    sync.Pool
	slotSeqs    [staticMaxWorkers]slotSeqState
}

var (
	staticLoadMu   sync.Mutex
	staticBootMu   sync.Mutex
	staticImagesMu sync.Mutex
	staticImagesBy = make(map[string]*staticImage)
	staticByHandle = make(map[uintptr]*staticImage)
	staticSingle   atomic.Pointer[staticImage]
	staticList     atomic.Pointer[[]*staticImage]
)

func futexWait(addr *atomic.Uint32, expected uint32) {
	_, _, _ = syscall.Syscall6(
		syscall.SYS_FUTEX,
		uintptr(unsafe.Pointer(addr)),
		futexWaitPrivate,
		uintptr(expected),
		0, 0, 0,
	)
}

func futexWaitTimeout(addr *atomic.Uint32, expected uint32, d time.Duration) {
	ts := syscall.NsecToTimespec(d.Nanoseconds())
	_, _, _ = syscall.Syscall6(
		syscall.SYS_FUTEX,
		uintptr(unsafe.Pointer(addr)),
		futexWaitPrivate,
		uintptr(expected),
		uintptr(unsafe.Pointer(&ts)),
		0, 0,
	)
}

func futexWake(addr *atomic.Uint32, count uint32) {
	_, _, _ = syscall.Syscall6(
		syscall.SYS_FUTEX,
		uintptr(unsafe.Pointer(addr)),
		futexWakePrivate,
		uintptr(count),
		0, 0, 0,
	)
}

func rtSigaction(sig int, act, oldact *kernelSigaction) error {
	_, _, errno := syscall.Syscall6(
		syscall.SYS_RT_SIGACTION,
		uintptr(sig),
		uintptr(unsafe.Pointer(act)),
		uintptr(unsafe.Pointer(oldact)),
		8, 0, 0,
	)
	if errno != 0 {
		return errno
	}
	return nil
}

func alignDown(v, align uint64) uint64 {
	return v &^ (align - 1)
}

func alignUp(v, align uint64) uint64 {
	return (v + align - 1) &^ (align - 1)
}

func wantELFMachine() elf.Machine {
	if runtime.GOARCH == "arm64" {
		return elf.EM_AARCH64
	}
	return elf.EM_X86_64
}

func loadStaticPIEBytes(raw []byte, label string) (*staticImage, error) {
	if isGzipData(raw) {
		gz, err := gzip.NewReader(bytes.NewReader(raw))
		if err != nil {
			return nil, fmt.Errorf("scarf static: gzip reader %s: %w", label, err)
		}
		decompressed, err := io.ReadAll(gz)
		_ = gz.Close()
		if err != nil {
			return nil, fmt.Errorf("scarf static: gunzip %s: %w", label, err)
		}
		raw = decompressed
	}
	if len(raw) < 64 {
		return nil, fmt.Errorf("scarf static: %s too small for ELF64 header", label)
	}

	ef, err := elf.NewFile(bytes.NewReader(raw))
	if err != nil {
		return nil, fmt.Errorf("scarf static: parse ELF %s: %w", label, err)
	}
	defer func() { _ = ef.Close() }()

	if ef.Class != elf.ELFCLASS64 || ef.ByteOrder != binary.LittleEndian {
		return nil, fmt.Errorf("scarf static: %s must be little-endian ELF64", label)
	}
	if ef.Machine != wantELFMachine() {
		return nil, fmt.Errorf("scarf static: %s architecture mismatch: got %v, want %v", label, ef.Machine, wantELFMachine())
	}
	if ef.Type != elf.ET_DYN {
		return nil, fmt.Errorf("scarf static: %s must be ET_DYN static-PIE (got %v)", label, ef.Type)
	}

	for _, p := range ef.Progs {
		if p.Type == elf.PT_INTERP {
			return nil, fmt.Errorf("scarf static: %s has PT_INTERP (dynamic glibc/musl ELF); build with -C target-feature=+crt-static -C relocation-model=pie", label)
		}
	}
	if needed, _ := ef.DynString(elf.DT_NEEDED); len(needed) > 0 {
		return nil, fmt.Errorf("scarf static: %s has DT_NEEDED %v; expected zero-dependency static-PIE", label, needed)
	}

	pageSize := uint64(os.Getpagesize())
	var (
		hasLoad     bool
		entryInExec bool
		minVaddr    uint64
		maxVaddr    uint64
		loads       []*elf.Prog
	)
	for _, p := range ef.Progs {
		if p.Type != elf.PT_LOAD || p.Memsz == 0 {
			continue
		}
		if p.Flags&elf.PF_X != 0 && ef.Entry >= p.Vaddr && ef.Entry < p.Vaddr+p.Memsz {
			entryInExec = true
		}
		lo := alignDown(p.Vaddr, pageSize)
		hi := alignUp(p.Vaddr+p.Memsz, pageSize)
		if !hasLoad || lo < minVaddr {
			minVaddr = lo
		}
		if !hasLoad || hi > maxVaddr {
			maxVaddr = hi
		}
		hasLoad = true
		loads = append(loads, p)
	}
	if !hasLoad || maxVaddr <= minVaddr {
		return nil, fmt.Errorf("scarf static: %s has no PT_LOAD segments", label)
	}
	if !entryInExec {
		return nil, fmt.Errorf("scarf static: %s entry point 0x%x is not in an executable PT_LOAD segment", label, ef.Entry)
	}

	// Validate exported scarf symbols BEFORE mapping/cloning so an arbitrary
	// non-scarf Static-PIE is rejected immediately without executing its _start.
	rawSyms := make(map[string]uint64)
	if dyns, err := ef.DynamicSymbols(); err == nil {
		for _, s := range dyns {
			if s.Section != elf.SHN_UNDEF && s.Value != 0 && s.Name != "" {
				rawSyms[s.Name] = s.Value
			}
		}
	}
	if len(rawSyms) == 0 {
		if allSyms, err := ef.Symbols(); err == nil {
			for _, s := range allSyms {
				if s.Section != elf.SHN_UNDEF && s.Value != 0 && s.Name != "" {
					rawSyms[s.Name] = s.Value
				}
			}
		}
	}
	if _, ok := rawSyms["__scarf_static_trampoline"]; !ok {
		return nil, fmt.Errorf("scarf static: %s does not export __scarf_static_trampoline (link with -Wl,--export-dynamic-symbol=__scarf_* and scarf::static_main!)", label)
	}

	mapSize := maxVaddr - minVaddr
	mem, err := syscall.Mmap(
		-1, 0, int(mapSize),
		syscall.PROT_READ|syscall.PROT_WRITE,
		syscall.MAP_PRIVATE|syscall.MAP_ANONYMOUS,
	)
	if err != nil {
		return nil, fmt.Errorf("scarf static: mmap image (%d bytes): %w", mapSize, err)
	}
	cleanupMem := true
	defer func() {
		if cleanupMem {
			_ = syscall.Munmap(mem)
		}
	}()

	numPages := int(mapSize / pageSize)
	pageProts := make([]int, numPages)

	for _, p := range loads {
		if p.Filesz > p.Memsz {
			return nil, fmt.Errorf("scarf static: invalid PT_LOAD filesz (%d) > memsz (%d)", p.Filesz, p.Memsz)
		}
		if p.Off+p.Filesz > uint64(len(raw)) {
			return nil, fmt.Errorf("scarf static: truncated PT_LOAD at off 0x%x", p.Off)
		}
		dstOff := p.Vaddr - minVaddr
		copy(mem[dstOff:dstOff+p.Filesz], raw[p.Off:p.Off+p.Filesz])

		prot := 0
		if p.Flags&elf.PF_R != 0 {
			prot |= syscall.PROT_READ
		}
		if p.Flags&elf.PF_W != 0 {
			prot |= syscall.PROT_WRITE
		}
		if p.Flags&elf.PF_X != 0 {
			prot |= syscall.PROT_EXEC
		}
		firstPage := int((alignDown(p.Vaddr, pageSize) - minVaddr) / pageSize)
		lastPage := int((alignUp(p.Vaddr+p.Memsz, pageSize) - minVaddr) / pageSize)
		for pg := firstPage; pg < lastPage; pg++ {
			pageProts[pg] |= prot
		}
	}

	// Apply coalesced page protections (never leaving text segments W+X).
	for pg := 0; pg < numPages; {
		prot := pageProts[pg]
		endPg := pg + 1
		for endPg < numPages && pageProts[endPg] == prot {
			endPg++
		}
		if prot != (syscall.PROT_READ | syscall.PROT_WRITE) {
			startOff := uint64(pg) * pageSize
			endOff := uint64(endPg) * pageSize
			if err := syscall.Mprotect(mem[startOff:endOff], prot); err != nil {
				return nil, fmt.Errorf("scarf static: mprotect [0x%x..0x%x] prot=%d: %w", startOff, endOff, prot, err)
			}
		}
		pg = endPg
	}

	base := uintptr(unsafe.Pointer(&mem[0]))
	loadBias := base - uintptr(minVaddr)

	// Locate in-memory program headers for AT_PHDR (needed by musl dl_iterate_phdr / unwind).
	ePhoff := binary.LittleEndian.Uint64(raw[32:40])
	ePhentsize := binary.LittleEndian.Uint16(raw[54:56])
	ePhnum := binary.LittleEndian.Uint16(raw[56:58])
	var phdrAddr uint64
	for _, p := range ef.Progs {
		if p.Type == elf.PT_PHDR {
			phdrAddr = uint64(loadBias) + p.Vaddr
			break
		}
	}
	if phdrAddr == 0 {
		for _, p := range loads {
			if ePhoff >= p.Off && ePhoff < p.Off+p.Filesz {
				phdrAddr = uint64(loadBias) + p.Vaddr + (ePhoff - p.Off)
				break
			}
		}
	}
	if phdrAddr == 0 {
		return nil, fmt.Errorf("scarf static: could not locate in-memory program headers in %s", label)
	}

	syms := make(map[string]uintptr, len(rawSyms))
	for name, val := range rawSyms {
		syms[name] = loadBias + uintptr(val)
	}

	entryAddr := loadBias + uintptr(ef.Entry)

	// Allocate page-aligned ControlBlock outside Go's GC heap.
	ctrlSize := int(alignUp(uint64(unsafe.Sizeof(staticControlBlock{})), pageSize))
	ctrlMem, err := syscall.Mmap(
		-1, 0, ctrlSize,
		syscall.PROT_READ|syscall.PROT_WRITE,
		syscall.MAP_PRIVATE|syscall.MAP_ANONYMOUS,
	)
	if err != nil {
		return nil, fmt.Errorf("scarf static: mmap control block: %w", err)
	}
	cleanupCtrl := true
	defer func() {
		if cleanupCtrl {
			_ = syscall.Munmap(ctrlMem)
		}
	}()

	ctrl := (*staticControlBlock)(unsafe.Pointer(&ctrlMem[0]))
	ctrl.magic = staticMagic
	ctrl.version = staticVersion
	ctrl.structSize = uint64(unsafe.Sizeof(staticControlBlock{}))
	ctrl.slotsOffset = uint64(unsafe.Offsetof(staticControlBlock{}.slots))
	ctrl.asyncCbOffset = uint64(unsafe.Offsetof(staticControlBlock{}.asyncCbSlots))
	ctrl.wakeRingOffset = uint64(unsafe.Offsetof(staticControlBlock{}.wakeRing))
	ctrl.childTid.Store(1)

	var spinIters uint32
	if runtime.NumCPU() >= 2 && os.Getenv("SCARF_STATIC_NO_SPIN") == "" {
		spinIters = 4000
	}
	ctrl.spinIters = spinIters

	initialWorkers := min(max(runtime.GOMAXPROCS(0), 2), 16)
	ctrl.wantWorkers.Store(uint32(initialWorkers))
	for i := range staticWakeRingCap {
		ctrl.wakeRing[i].seq.Store(uint64(i))
	}

	// Capture host process environment so Rust std::env::var and musl see
	// deployment settings (SSL_CERT_FILE, HTTP_PROXY, TZ, HOME, TMPDIR, etc.).
	hostEnv := os.Environ()
	envBytes := 0
	for _, kv := range hostEnv {
		envBytes += len(kv) + 1
	}
	initialFrameNeed := uint64(envBytes + (len(hostEnv)+32)*8 + 1024)
	stackSize := max(uint64(staticMinBootStackSize), alignUp(initialFrameNeed+1024*1024, pageSize))

	stackMem, err := syscall.Mmap(
		-1, 0, int(stackSize),
		syscall.PROT_READ|syscall.PROT_WRITE,
		syscall.MAP_PRIVATE|syscall.MAP_ANONYMOUS,
	)
	if err != nil {
		return nil, fmt.Errorf("scarf static: mmap bootstrap stack: %w", err)
	}
	cleanupStack := true
	defer func() {
		if cleanupStack {
			_ = syscall.Munmap(stackMem)
		}
	}()
	_ = syscall.Mprotect(stackMem[:pageSize], syscall.PROT_NONE)

	// Build standard Linux initial stack layout for musl rcrt1.o `_start`.
	stackBase := uintptr(unsafe.Pointer(&stackMem[0]))
	sp := len(stackMem)

	pushBytes := func(b []byte) uint64 {
		sp -= len(b)
		copy(stackMem[sp:sp+len(b)], b)
		return uint64(stackBase) + uint64(sp)
	}

	var randBytes [16]byte
	_, _ = rand.Read(randBytes[:])
	randPtr := pushBytes(randBytes[:])
	argv0Ptr := pushBytes([]byte("scarf\x00"))
	argv1Ptr := pushBytes([]byte(fmt.Sprintf("0x%x\x00", uintptr(unsafe.Pointer(ctrl)))))

	envPtrs := make([]uint64, len(hostEnv))
	for i, kv := range hostEnv {
		buf := make([]byte, len(kv)+1)
		copy(buf, kv)
		envPtrs[i] = pushBytes(buf)
	}

	words := make([]uint64, 0, 22+len(envPtrs))
	words = append(words,
		2,        // argc
		argv0Ptr, // argv[0]
		argv1Ptr, // argv[1]
		0,        // argv terminator
	)
	words = append(words, envPtrs...)
	words = append(words,
		0, // envp terminator
		atPhdr, phdrAddr,
		atPhent, uint64(ePhentsize),
		atPhnum, uint64(ePhnum),
		atPagesz, pageSize,
		atBase, 0,
		atEntry, uint64(entryAddr),
		atRandom, randPtr,
		atNull, 0,
	)

	sp -= len(words) * 8
	sp &^= 15 // SysV / AAPCS64 require 16-byte stack alignment at _start
	for i, w := range words {
		binary.LittleEndian.PutUint64(stackMem[sp+i*8:sp+(i+1)*8], w)
	}
	childSP := stackBase + uintptr(sp)

	// Boot musl + Rust std::rt on a cloned thread while preserving Go's
	// process-wide SIGSEGV/SIGBUS/SIGPIPE handlers.
	staticBootMu.Lock()
	runtime.LockOSThread()
	savedSigs := []int{int(syscall.SIGSEGV), int(syscall.SIGBUS), int(syscall.SIGPIPE)}
	savedActs := make([]kernelSigaction, len(savedSigs))
	savedOK := make([]bool, len(savedSigs))
	for i, sig := range savedSigs {
		if rtSigaction(sig, nil, &savedActs[i]) == nil {
			savedOK[i] = true
		}
	}

	flags := cloneVM | cloneFS | cloneFiles | cloneSighand | cloneThread | cloneChildSettid | cloneChildCleartid
	tid := cloneStartThread(flags, childSP, entryAddr, uintptr(unsafe.Pointer(&ctrl.childTid)))
	var bootErr error
	childLive := false
	if tid < 0 {
		bootErr = fmt.Errorf("scarf static: clone failed: %w", syscall.Errno(-tid))
	} else {
		childLive = true
		deadline := time.Now().Add(staticBootTimeout)
		for ctrl.ready.Load() == 0 {
			if ctrl.childTid.Load() == 0 {
				bootErr = fmt.Errorf("scarf static: bootstrap thread exited before signaling ready")
				childLive = false
				break
			}
			if time.Now().After(deadline) {
				bootErr = fmt.Errorf("scarf static: timed out waiting for runtime init")
				break
			}
			futexWaitTimeout(&ctrl.ready, 0, 20*time.Millisecond)
		}
		if bootErr == nil {
			if st := ctrl.ready.Load(); st != 1 {
				bootErr = fmt.Errorf("scarf static: runtime init failed with status %d", st)
			}
		}
	}

	// Restore Go's signal handlers before releasing bootMu.
	for i, sig := range savedSigs {
		if savedOK[i] {
			_ = rtSigaction(sig, &savedActs[i], nil)
		}
	}
	runtime.UnlockOSThread()
	staticBootMu.Unlock()

	if bootErr != nil {
		// Never unmap image/stack/control block while the cloned thread might
		// still be executing its exit sequence.
		if childLive {
			exitDeadline := time.Now().Add(time.Second)
			for ctrl.childTid.Load() != 0 && time.Now().Before(exitDeadline) {
				futexWaitTimeout(&ctrl.childTid, ctrl.childTid.Load(), 20*time.Millisecond)
			}
			if ctrl.childTid.Load() != 0 {
				cleanupMem = false
				cleanupCtrl = false
				cleanupStack = false
			}
		}
		return nil, bootErr
	}

	var goSpin uint32
	if spinIters > 0 {
		goSpin = 1000
	}

	img := &staticImage{
		base:           base,
		end:            base + uintptr(mapSize),
		mem:            mem,
		ctrlMem:        ctrlMem,
		stackMem:       stackMem,
		ctrl:           ctrl,
		trampolineAddr: ctrl.trampolineAddr.Load(),
		syms:           syms,
		goSpin:         goSpin,
	}
	spawned := ctrl.workerCount.Load()
	if spawned == 0 {
		spawned = 1
	}
	if spawned > staticMaxWorkers {
		spawned = staticMaxWorkers
	}
	img.knownCount.Store(spawned)
	img.hintPool.New = func() any {
		n := img.knownCount.Load()
		if n == 0 {
			n = 1
		}
		idx := int((img.hintRR.Add(1) - 1) % n)
		return &slotHint{idx: idx}
	}

	cleanupMem = false
	cleanupCtrl = false
	cleanupStack = false

	go img.runAsyncDispatcher()
	return img, nil
}

func registerStaticImage(key string, img *staticImage) uintptr {
	staticImagesMu.Lock()
	defer staticImagesMu.Unlock()
	staticImagesBy[key] = img
	staticByHandle[img.base] = img
	cur := staticList.Load()
	var next []*staticImage
	if cur != nil {
		next = make([]*staticImage, len(*cur)+1)
		copy(next, *cur)
		next[len(*cur)] = img
	} else {
		next = []*staticImage{img}
	}
	staticList.Store(&next)
	if len(next) == 1 {
		staticSingle.Store(img)
	} else {
		staticSingle.Store(nil)
	}
	return img.base
}

func openSharedLib(path string) (uintptr, error) {
	raw, err := os.ReadFile(path)
	if err != nil {
		return 0, err
	}
	img, err := loadStaticPIEBytes(raw, path)
	if err != nil {
		return 0, err
	}
	return registerStaticImage(path, img), nil
}

func tryOpenEmbeddedInMemory(data []byte, expectedSHA256 string) (uintptr, string, bool, error) {
	sum := sha256.Sum256(data)
	hexSum := hex.EncodeToString(sum[:])

	if expectedSHA256 != "" {
		if !strings.EqualFold(hexSum, strings.TrimSpace(expectedSHA256)) {
			if isGzipData(data) {
				gz, err := gzip.NewReader(bytes.NewReader(data))
				if err != nil {
					return 0, "", true, fmt.Errorf("scarf static: gunzip embedded: %w", err)
				}
				raw, err := io.ReadAll(gz)
				_ = gz.Close()
				if err != nil {
					return 0, "", true, fmt.Errorf("scarf static: gunzip embedded: %w", err)
				}
				rawSum := sha256.Sum256(raw)
				rawHex := hex.EncodeToString(rawSum[:])
				if !strings.EqualFold(rawHex, strings.TrimSpace(expectedSHA256)) {
					return 0, "", true, fmt.Errorf("scarf: sha256 mismatch for embedded static image: got %s, want %s", rawHex, expectedSHA256)
				}
				data = raw
			} else {
				return 0, "", true, fmt.Errorf("scarf: sha256 mismatch for embedded static image: got %s, want %s", hexSum, expectedSHA256)
			}
		}
	}

	key := "embedded:" + hexSum
	staticLoadMu.Lock()
	defer staticLoadMu.Unlock()

	staticImagesMu.Lock()
	if existing, ok := staticImagesBy[key]; ok {
		staticImagesMu.Unlock()
		return existing.base, key, true, nil
	}
	staticImagesMu.Unlock()

	img, err := loadStaticPIEBytes(data, key)
	if err != nil {
		return 0, "", true, err
	}
	return registerStaticImage(key, img), key, true, nil
}

func lookupSymbol(handle uintptr, name string) (uintptr, error) {
	staticImagesMu.Lock()
	img := staticByHandle[handle]
	staticImagesMu.Unlock()
	if img == nil {
		return 0, fmt.Errorf("unknown static library handle 0x%x", handle)
	}
	addr, ok := img.syms[name]
	if !ok {
		return 0, fmt.Errorf("symbol %q not exported in static-PIE .dynsym", name)
	}
	return addr, nil
}

func trampolineAddrForLib(handle uintptr) uintptr {
	staticImagesMu.Lock()
	img := staticByHandle[handle]
	staticImagesMu.Unlock()
	if img == nil {
		return 0
	}
	return img.trampolineAddr
}

// GlobalTrampolineAddr returns the active static trampoline address when a
// single Static-PIE image is loaded (or 0 before Open).
func GlobalTrampolineAddr() uintptr {
	if img := staticSingle.Load(); img != nil {
		return img.trampolineAddr
	}
	if list := staticList.Load(); list != nil && len(*list) > 0 {
		return (*list)[0].trampolineAddr
	}
	return 0
}

func findStaticImage(fn uintptr) *staticImage {
	if img := staticSingle.Load(); img != nil {
		return img
	}
	list := staticList.Load()
	if list == nil {
		panic("scarf static: no static-PIE image loaded")
	}
	for _, img := range *list {
		if fn >= img.base && fn < img.end {
			return img
		}
	}
	panic(fmt.Sprintf("scarf static: function pointer 0x%x does not belong to any loaded static-PIE", fn))
}

func (img *staticImage) acquireSlot() (int, *slotHint, bool) {
	hint := img.hintPool.Get().(*slotHint)
	preferred := hint.idx
	// Fast path: 1 uncontended CAS on this P's own padded slot cache line.
	if img.slotSeqs[preferred].claimed.CompareAndSwap(0, 1) {
		return preferred, hint, false
	}
	return img.acquireSlotSlow(hint, preferred)
}

func (img *staticImage) acquireSlotSlow(hint *slotHint, start int) (int, *slotHint, bool) {
	for {
		n := int(img.knownCount.Load())
		for off := 1; off <= n; off++ {
			idx := (start + off) % n
			if img.slotSeqs[idx].claimed.Load() == 0 && img.slotSeqs[idx].claimed.CompareAndSwap(0, 1) {
				hint.idx = idx
				return idx, hint, false
			}
		}
		if img.tryGrowWorkers() {
			continue
		}
		// All live workers are currently busy. If any worker is paused inside a
		// Go callback, borrow its slot for a nested call to prevent deadlocks
		// under 64-way recursive callbacks.
		for off := range n {
			idx := (start + off) % n
			if img.slotSeqs[idx].cbBorrow.Load() == 1 && img.slotSeqs[idx].cbBorrow.CompareAndSwap(1, 2) {
				return idx, hint, true
			}
		}
		// Dekker-safe wait when all workers are actively executing Rust code.
		gen := img.slotNotify.Load()
		img.slotWaiters.Add(1)
		n = int(img.knownCount.Load())
		for idx := range n {
			if img.slotSeqs[idx].claimed.Load() == 0 && img.slotSeqs[idx].claimed.CompareAndSwap(0, 1) {
				img.slotWaiters.Add(-1)
				hint.idx = idx
				return idx, hint, false
			}
			if img.slotSeqs[idx].cbBorrow.Load() == 1 && img.slotSeqs[idx].cbBorrow.CompareAndSwap(1, 2) {
				img.slotWaiters.Add(-1)
				return idx, hint, true
			}
		}
		futexWait(&img.slotNotify, gen)
		img.slotWaiters.Add(-1)
	}
}

func (img *staticImage) tryGrowWorkers() bool {
	if img.knownCount.Load() >= staticMaxWorkers || img.ctrl.spawnCapped.Load() != 0 {
		return false
	}
	img.growMu.Lock()
	defer img.growMu.Unlock()

	known := img.knownCount.Load()
	if known >= staticMaxWorkers || img.ctrl.spawnCapped.Load() != 0 {
		return false
	}

	nextWant := min(known*2, staticMaxWorkers)
	if nextWant <= known {
		nextWant = known + 1
	}
	img.ctrl.wantWorkers.Store(nextWant)
	futexWake(&img.ctrl.wantWorkers, 1)

	for {
		cur := img.ctrl.workerCount.Load()
		capped := img.ctrl.spawnCapped.Load() != 0
		if cur >= nextWant || capped {
			if cur > known {
				img.knownCount.Store(cur)
				if img.slotWaiters.Load() > 0 {
					img.slotNotify.Add(1)
					futexWake(&img.slotNotify, cur-known)
				}
				return true
			}
			return false
		}
		futexWait(&img.ctrl.workerCount, cur)
	}
}

func (img *staticImage) releaseSlot(idx int, hint *slotHint, nested bool) {
	if nested {
		img.slotSeqs[idx].cbBorrow.Store(1)
		if img.slotWaiters.Load() > 0 {
			img.slotNotify.Add(1)
			futexWake(&img.slotNotify, 1)
		}
		img.hintPool.Put(hint)
		return
	}
	img.slotSeqs[idx].claimed.Store(0)
	if img.slotWaiters.Load() > 0 {
		img.slotNotify.Add(1)
		futexWake(&img.slotNotify, 1)
	}
	img.hintPool.Put(hint)
}

func (img *staticImage) runSlotCallback(idx int, slot *staticCallSlot, seqSt *slotSeqState, nested bool) (uint32, uint32) {
	// Capture callback arguments onto the Go stack before making this slot
	// borrowable by nested calls.
	cb0, cb1, cb2, cb3, cb4, cb5, cb6 := slot.cbArgs[0], slot.cbArgs[1], slot.cbArgs[2], slot.cbArgs[3], slot.cbArgs[4], slot.cbArgs[5], slot.cbArgs[6]

	if !nested {
		seqSt.cbBorrow.Store(1)
		if img.slotWaiters.Load() > 0 {
			img.slotNotify.Add(1)
			futexWake(&img.slotNotify, 1)
		}
	}

	cbRet := dispatchTrampoline(cb0, cb1, cb2, cb3, cb4, cb5, cb6)

	if !nested {
		// Reclaim exclusive access to the slot before writing cbRet / reqSeq.
		for !seqSt.cbBorrow.CompareAndSwap(1, 0) {
			runtime.Gosched()
		}
	}

	slot.cbRet = cbRet
	nextReq := seqSt.reqSeq + 1
	seqSt.reqSeq = nextReq
	slot.reqKind = reqCbDone
	slot.reqSeq.Store(nextReq)
	if slot.rustSleeping.Load() != 0 {
		futexWake(&slot.reqSeq, 1)
	}
	return nextReq, seqSt.respSeq
}

func (img *staticImage) execSlot(idx int, hint *slotHint, slot *staticCallSlot, nested bool) uintptr {
	seqSt := &img.slotSeqs[idx]
	nextReq := seqSt.reqSeq + 1
	seqSt.reqSeq = nextReq
	lastResp := seqSt.respSeq

	wantDone := respDone
	if nested {
		slot.reqKind = reqNestedCall
		wantDone = respNestedDone
	} else {
		slot.reqKind = reqCall
	}
	slot.reqSeq.Store(nextReq)
	if slot.rustSleeping.Load() != 0 {
		futexWake(&slot.reqSeq, 1)
	}

	spinBudget := img.goSpin
outer:
	for {
		for range spinBudget {
			curResp := slot.respSeq.Load()
			if curResp != lastResp {
				lastResp = curResp
				seqSt.respSeq = lastResp
				if slot.respKind == wantDone {
					ret := slot.ret
					img.releaseSlot(idx, hint, nested)
					return ret
				}
				_, lastResp = img.runSlotCallback(idx, slot, seqSt, nested)
				continue outer
			}
			cpuPause()
		}

		// Fall back to private futex sleep so blocked calls yield their Go P.
		slot.goSleeping.Store(1)
		curResp := slot.respSeq.Load()
		if curResp == lastResp {
			futexWait(&slot.respSeq, lastResp)
		}
		slot.goSleeping.Store(0)

		curResp = slot.respSeq.Load()
		if curResp != lastResp {
			lastResp = curResp
			seqSt.respSeq = lastResp
			if slot.respKind == wantDone {
				ret := slot.ret
				img.releaseSlot(idx, hint, nested)
				return ret
			}
			_, lastResp = img.runSlotCallback(idx, slot, seqSt, nested)
		}
	}
}

func (img *staticImage) callSlice(fn uintptr, args []uintptr) uintptr {
	idx, hint, nested := img.acquireSlot()
	slot := &img.ctrl.slots[idx]
	slot.fnPtr = fn
	n := len(args)
	if n > staticMaxArgs {
		img.releaseSlot(idx, hint, nested)
		panic(fmt.Sprintf("scarf static: too many arguments (%d > %d)", n, staticMaxArgs))
	}
	slot.argc = uint32(n)
	switch n {
	case 0:
	case 1:
		slot.argsLo[0] = args[0]
	case 2:
		slot.argsLo[0] = args[0]
		slot.argsLo[1] = args[1]
	case 3:
		slot.argsLo[0] = args[0]
		slot.argsLo[1] = args[1]
		slot.argsLo[2] = args[2]
	case 4:
		slot.argsLo[0] = args[0]
		slot.argsLo[1] = args[1]
		slot.argsLo[2] = args[2]
		slot.argsLo[3] = args[3]
	case 5:
		slot.argsLo[0] = args[0]
		slot.argsLo[1] = args[1]
		slot.argsLo[2] = args[2]
		slot.argsLo[3] = args[3]
		slot.argsLo[4] = args[4]
	default:
		slot.argsLo[0] = args[0]
		slot.argsLo[1] = args[1]
		slot.argsLo[2] = args[2]
		slot.argsLo[3] = args[3]
		slot.argsLo[4] = args[4]
		copy(slot.argsHi[:n-staticInlineArgs], args[staticInlineArgs:n])
	}
	return img.execSlot(idx, hint, slot, nested)
}

func (img *staticImage) runAsyncDispatcher() {
	ctrl := img.ctrl
	for {
		if ctrl.shutdown.Load() != 0 {
			return
		}
		didWork := img.drainWakeRing()
		if img.dispatchAsyncCallbacks() {
			didWork = true
		}
		if didWork {
			continue
		}

		gen := ctrl.asyncCbNotify.Load()
		ctrl.asyncCbGoSleeping.Store(1)
		if ctrl.asyncCbNotify.Load() == gen && !img.hasPendingAsync() {
			futexWait(&ctrl.asyncCbNotify, gen)
		}
		ctrl.asyncCbGoSleeping.Store(0)
	}
}

func (img *staticImage) hasPendingAsync() bool {
	ctrl := img.ctrl
	pos := ctrl.wakeTail.Load()
	if ctrl.wakeRing[pos&staticWakeRingMask].seq.Load() == pos+1 {
		return true
	}
	for i := range staticMaxAsyncCB {
		if ctrl.asyncCbSlots[i].state.Load() == asyncCbReq {
			return true
		}
	}
	return false
}

func (img *staticImage) drainWakeRing() bool {
	ctrl := img.ctrl
	drained := false
	for {
		pos := ctrl.wakeTail.Load()
		cell := &ctrl.wakeRing[pos&staticWakeRingMask]
		if cell.seq.Load() != pos+1 {
			return drained
		}
		cbID := cell.cbID
		kind := cell.kind
		cell.seq.Store(pos + staticWakeRingCap)
		ctrl.wakeTail.Store(pos + 1)
		drained = true
		if kind == wakeKindWake {
			if v, ok := wakeChans.Load(cbID); ok {
				select {
				case v.(chan struct{}) <- struct{}{}:
				default:
				}
			}
		}
	}
}

func (img *staticImage) dispatchAsyncCallbacks() bool {
	ctrl := img.ctrl
	dispatched := false
	for i := range staticMaxAsyncCB {
		s := &ctrl.asyncCbSlots[i]
		if s.state.Load() == asyncCbReq && s.state.CompareAndSwap(asyncCbReq, asyncCbRunning) {
			dispatched = true
			go func(slot *staticAsyncCbSlot) {
				slot.cbRet = dispatchTrampoline(
					slot.cbArgs[0],
					slot.cbArgs[1],
					slot.cbArgs[2],
					slot.cbArgs[3],
					slot.cbArgs[4],
					slot.cbArgs[5],
					slot.cbArgs[6],
				)
				slot.state.Store(asyncCbDone)
				if slot.rustSleeping.Load() != 0 {
					futexWake(&slot.state, 1)
				}
			}(s)
		}
	}
	return dispatched
}

// Call invokes fn with args inside the in-process zero-glibc Static-PIE runtime.
func Call(fn uintptr, args []uintptr) uintptr {
	return findStaticImage(fn).callSlice(fn, args)
}

// CallReenter invokes fn with args inside the in-process zero-glibc Static-PIE
// runtime. Reentrant synchronous callbacks execute safely on the calling Go
// goroutine's stack without cgo or fakecgo.
func CallReenter(fn uintptr, args []uintptr) uintptr {
	return findStaticImage(fn).callSlice(fn, args)
}

func call1(fn, a0 uintptr) uintptr {
	img := findStaticImage(fn)
	idx, hint, nested := img.acquireSlot()
	slot := &img.ctrl.slots[idx]
	slot.fnPtr = fn
	slot.argc = 1
	slot.argsLo[0] = a0
	return img.execSlot(idx, hint, slot, nested)
}

func call2(fn, a0, a1 uintptr) uintptr {
	img := findStaticImage(fn)
	idx, hint, nested := img.acquireSlot()
	slot := &img.ctrl.slots[idx]
	slot.fnPtr = fn
	slot.argc = 2
	slot.argsLo[0] = a0
	slot.argsLo[1] = a1
	return img.execSlot(idx, hint, slot, nested)
}

func call3(fn, a0, a1, a2 uintptr) uintptr {
	img := findStaticImage(fn)
	idx, hint, nested := img.acquireSlot()
	slot := &img.ctrl.slots[idx]
	slot.fnPtr = fn
	slot.argc = 3
	slot.argsLo[0] = a0
	slot.argsLo[1] = a1
	slot.argsLo[2] = a2
	return img.execSlot(idx, hint, slot, nested)
}

func callReenter1(fn, a0 uintptr) uintptr {
	return call1(fn, a0)
}

func callReenter3(fn, a0, a1, a2 uintptr) uintptr {
	return call3(fn, a0, a1, a2)
}
