//go:build linux && scarf_static

package demo

import (
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"debug/elf"
	"encoding/hex"
	"errors"
	"os"
	"os/signal"
	"path/filepath"
	"runtime/pprof"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/ekesti/scarf"
)

func TestStaticBinaryHasZeroGlibc(t *testing.T) {
	lib := openDemo(t)
	if got := lib.AddF64(10, 32); got != 42 {
		t.Fatalf("AddF64 = %v, want 42", got)
	}

	// 1. Verify /proc/self/exe has NO PT_INTERP and NO DT_NEEDED.
	ef, err := elf.Open("/proc/self/exe")
	if err != nil {
		t.Fatalf("elf.Open(/proc/self/exe): %v", err)
	}
	defer func() { _ = ef.Close() }()

	for _, p := range ef.Progs {
		if p.Type == elf.PT_INTERP {
			t.Fatalf("/proc/self/exe unexpectedly has PT_INTERP (not a pure static binary)")
		}
	}
	if needed, _ := ef.DynString(elf.DT_NEEDED); len(needed) > 0 {
		t.Fatalf("/proc/self/exe unexpectedly has DT_NEEDED: %v", needed)
	}

	// 2. Verify NO glibc/libdl/ld-linux shared objects are mapped in memory.
	mapsBytes, err := os.ReadFile("/proc/self/maps")
	if err != nil {
		t.Fatalf("read /proc/self/maps: %v", err)
	}
	maps := string(mapsBytes)
	for _, forbidden := range []string{"libc.so", "libdl.so", "libpthread.so", "ld-linux", "libgcc_s.so"} {
		if strings.Contains(maps, forbidden) {
			t.Fatalf("forbidden dynamic library %q found in /proc/self/maps", forbidden)
		}
	}
}

func TestGoNilPointerPanicSurvivesStaticBoot(t *testing.T) {
	lib := openDemo(t)
	if got := lib.AddF64(1, 2); got != 3 {
		t.Fatalf("AddF64 = %v, want 3", got)
	}

	// Trigger a real SIGSEGV via nil pointer dereference in Go and confirm Go's
	// restored signal handler turns it into a recoverable Go panic.
	var recovered any
	func() {
		defer func() { recovered = recover() }()
		var p *int
		_ = *p
	}()
	if recovered == nil {
		t.Fatal("expected nil pointer dereference panic to be recovered")
	}
	if !strings.Contains(recovered.(error).Error(), "nil pointer") {
		t.Fatalf("unexpected panic value: %v", recovered)
	}
}

func TestPprofAndSignalsDuringHeavyStaticCalls(t *testing.T) {
	lib := openDemo(t)
	before := scarf.ActiveCallbackCount()

	// Start Go CPU profiler (100Hz SIGPROF across the process).
	var profBuf bytes.Buffer
	if err := pprof.StartCPUProfile(&profBuf); err != nil {
		t.Fatalf("StartCPUProfile: %v", err)
	}

	// Listen for SIGUSR1 and fire a burst of signals during Rust execution.
	sigCh := make(chan os.Signal, 256)
	signal.Notify(sigCh, syscall.SIGUSR1)
	defer signal.Stop(sigCh)

	stopSigs := make(chan struct{})
	var sigsSent atomic.Int64
	go func() {
		pid := os.Getpid()
		for {
			select {
			case <-stopSigs:
				return
			default:
				_ = syscall.Kill(pid, syscall.SIGUSR1)
				sigsSent.Add(1)
				time.Sleep(500 * time.Microsecond)
			}
		}
	}()

	c := lib.NewCounter(0)
	defer c.Close()

	var wg sync.WaitGroup
	const goroutines = 32
	for g := range goroutines {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			pts := []Vec2{{X: 3, Y: 4}, {X: 5, Y: 12}}
			for i := range 80 {
				if got := lib.AddF64(float64(id), float64(i)); got != float64(id+i) {
					t.Errorf("AddF64(%d,%d) = %v", id, i, got)
					return
				}
				if got := lib.SumPod(pts); got != 194 {
					t.Errorf("SumPod = %v, want 194", got)
					return
				}
				c.Add(1)
				if i%20 == 0 {
					l := &recordingListener{}
					if done := lib.RunWithBorrowedCallback(3, l); done != 3 {
						t.Errorf("RunWithBorrowedCallback = %d, want 3", done)
						return
					}
					if done := lib.RunOnWorkerThread(2, &recordingListener{}); done != 2 {
						t.Errorf("RunOnWorkerThread = %d, want 2", done)
						return
					}
					if _, err := lib.TriggerPanic("sig-stress"); err == nil {
						t.Errorf("TriggerPanic returned nil")
						return
					}
				}
			}
			sum, err := lib.ComputeAsync(context.Background(), 10, 0)
			if err != nil || sum != 55 {
				t.Errorf("ComputeAsync = (%d, %v)", sum, err)
			}
		}(g)
	}
	wg.Wait()
	close(stopSigs)
	pprof.StopCPUProfile()

	if got := c.Get(); got != goroutines*80 {
		t.Fatalf("counter = %d, want %d", got, goroutines*80)
	}
	if profBuf.Len() == 0 {
		t.Fatal("expected non-empty pprof CPU profile")
	}
	// Confirm at least one SIGUSR1 was delivered cleanly to Go.
	select {
	case <-sigCh:
	case <-time.After(time.Second):
		t.Fatalf("no SIGUSR1 received (sent=%d)", sigsSent.Load())
	}
	if after := scarf.ActiveCallbackCount(); after != before {
		t.Fatalf("callback leak: before=%d after=%d", before, after)
	}
}

type recursiveListener struct {
	lib   *Library
	depth int
	sum   atomic.Int64
}

func (r *recursiveListener) OnStep(step uint32, _ string) bool {
	// Call back into Rust synchronously from inside a Go callback.
	v := r.lib.AddF64(float64(step), 10)
	r.sum.Add(int64(v))
	if r.depth > 0 {
		nested := &recursiveListener{lib: r.lib, depth: r.depth - 1}
		done := r.lib.RunWithBorrowedCallback(2, nested)
		if done != 2 {
			panic("nested RunWithBorrowedCallback failed")
		}
		r.sum.Add(nested.sum.Load())
	}
	return true
}

func (r *recursiveListener) TransformBlob(data []byte) []byte {
	dst := make([]byte, len(data))
	if _, err := r.lib.XorInto(data, 0x33, dst); err != nil {
		panic(err)
	}
	return dst
}

func TestRecursiveReentrancyGoRustGoRust(t *testing.T) {
	lib := openDemo(t)

	// 4 levels deep: Go -> Rust -> Go -> Rust -> Go -> Rust -> Go -> Rust.
	rl := &recursiveListener{lib: lib, depth: 3}
	done := lib.RunWithBorrowedCallback(2, rl)
	if done != 2 {
		t.Fatalf("done = %d, want 2", done)
	}
	if rl.sum.Load() == 0 {
		t.Fatal("expected non-zero recursive sum")
	}

	// Also test callback invoking Rust from a Rust background OS thread.
	bg := &recursiveListener{lib: lib, depth: 1}
	bgDone := lib.RunOnWorkerThread(4, bg)
	if bgDone != 4 {
		t.Fatalf("RunOnWorkerThread recursive done = %d, want 4", bgDone)
	}
	if bg.sum.Load() == 0 {
		t.Fatal("expected non-zero background recursive sum")
	}

	// Callback calling XorInto back into Rust.
	in := []byte("reentrant-xor-payload")
	out := lib.TransformViaCallback(in, rl)
	roundtrip := make([]byte, len(out))
	if _, err := lib.XorInto(out, 0x33, roundtrip); err != nil {
		t.Fatalf("XorInto roundtrip: %v", err)
	}
	if !bytes.Equal(roundtrip, in) {
		t.Fatalf("roundtrip = %q, want %q", roundtrip, in)
	}
}

func TestWorkerPoolSaturationBeyond64Goroutines(t *testing.T) {
	lib := openDemo(t)
	c := lib.NewCounter(0)
	defer c.Close()

	// Launch 128 concurrent goroutines (> staticMaxWorkers=64) to exercise lazy
	// worker auto-growth to 64 and futex slotWaiters backpressure with zero deadlocks.
	const goroutines = 128
	const iters = 50
	var wg sync.WaitGroup
	for g := range goroutines {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			for i := range iters {
				if got := lib.AddF64(float64(id), float64(i)); got != float64(id+i) {
					t.Errorf("AddF64 = %v", got)
					return
				}
				c.Add(1)
			}
		}(g)
	}
	wg.Wait()

	if got := c.Get(); got != goroutines*iters {
		t.Fatalf("counter = %d, want %d", got, goroutines*iters)
	}
}

func TestEmbeddedGzipStaticPIEZeroFilesystem(t *testing.T) {
	raw, err := os.ReadFile(demoLibPath(t))
	if err != nil {
		t.Fatal(err)
	}
	rawSum := sha256.Sum256(raw)
	rawHex := hex.EncodeToString(rawSum[:])

	var gzBuf bytes.Buffer
	gz := gzip.NewWriter(&gzBuf)
	if _, err := gz.Write(raw); err != nil {
		t.Fatal(err)
	}
	if err := gz.Close(); err != nil {
		t.Fatal(err)
	}

	// Unwritable cacheDir proves embedded static-PIE loads 100% in memory.
	lib, err := Open(
		scarf.WithEmbedded(gzBuf.Bytes()),
		scarf.WithSHA256(rawHex),
		scarf.WithCacheDir("/nonexistent/readonly/scarf-cache"),
	)
	if err != nil {
		t.Fatalf("Open(gzip embedded static-PIE): %v", err)
	}
	defer func() { _ = lib.Close() }()

	if got := lib.Greet("scratch"); got != "hello, scratch!" {
		t.Fatalf("Greet = %q, want %q", got, "hello, scratch!")
	}
}

func TestMultipleStaticPIELibrariesInOneProcess(t *testing.T) {
	lib1 := openDemo(t)

	raw, err := os.ReadFile(demoLibPath(t))
	if err != nil {
		t.Fatal(err)
	}
	copyPath := filepath.Join(t.TempDir(), "demo-static-copy")
	if err := os.WriteFile(copyPath, raw, 0o755); err != nil {
		t.Fatal(err)
	}
	lib2, err := Open(scarf.WithPath(copyPath))
	if err != nil {
		t.Fatalf("Open second static-PIE: %v", err)
	}
	defer func() { _ = lib2.Close() }()

	// Verify independent state and address-range routing across both images.
	c1 := lib1.NewCounter(10)
	defer c1.Close()
	c2 := lib2.NewCounter(1000)
	defer c2.Close()

	var wg sync.WaitGroup
	for range 16 {
		wg.Add(2)
		go func() {
			defer wg.Done()
			for range 50 {
				c1.Add(1)
			}
		}()
		go func() {
			defer wg.Done()
			for range 50 {
				c2.Add(2)
			}
		}()
	}
	wg.Wait()

	if got := c1.Get(); got != 10+16*50 {
		t.Fatalf("c1 = %d, want %d", got, 10+16*50)
	}
	if got := c2.Get(); got != 1000+16*100 {
		t.Fatalf("c2 = %d, want %d", got, 1000+16*100)
	}
	if done := lib2.RunWithBorrowedCallback(4, &recordingListener{}); done != 4 {
		t.Fatalf("lib2 callback done = %d, want 4", done)
	}
}

func TestRejectsDynamicGlibcELF(t *testing.T) {
	dynPath := filepath.Join("..", "..", "target", "release", "libdemo.so")
	if _, err := os.Stat(dynPath); errors.Is(err, os.ErrNotExist) {
		t.Skip("dynamic libdemo.so not built")
	}
	_, err := Open(scarf.WithPath(dynPath))
	if err == nil {
		t.Fatal("expected error loading dynamic glibc .so in scarf_static mode")
	}
	if !strings.Contains(err.Error(), "PT_INTERP") && !strings.Contains(err.Error(), "DT_NEEDED") {
		t.Fatalf("unexpected error message: %v", err)
	}
}

type barrierRecursiveListener struct {
	lib       *Library
	entered   *atomic.Int32
	allIn     chan struct{}
	threshold int32
	doneCount *atomic.Int32
}

func (b *barrierRecursiveListener) OnStep(step uint32, _ string) bool {
	if b.entered.Add(1) == b.threshold {
		close(b.allIn)
	}
	<-b.allIn
	// Every worker slot is now paused in a Go callback; calling back into Rust
	// must route through nested slot borrowing without deadlocking.
	if got := b.lib.AddF64(float64(step), 5); got != float64(step+5) {
		panic("nested AddF64 mismatch")
	}
	b.doneCount.Add(1)
	return true
}

func (b *barrierRecursiveListener) TransformBlob(data []byte) []byte { return data }

func TestStatic64WayRecursiveCallbackNoDeadlock(t *testing.T) {
	lib := openDemo(t)

	// Launch 72 concurrent goroutines (> staticMaxWorkers=64) that all enter
	// Go callbacks simultaneously before calling back into Rust.
	const total = 72
	const barrierCount = 64
	var entered atomic.Int32
	var doneCount atomic.Int32
	allIn := make(chan struct{})

	doneCh := make(chan struct{})
	go func() {
		var wg sync.WaitGroup
		for range total {
			wg.Add(1)
			go func() {
				defer wg.Done()
				l := &barrierRecursiveListener{
					lib:       lib,
					entered:   &entered,
					allIn:     allIn,
					threshold: barrierCount,
					doneCount: &doneCount,
				}
				if n := lib.RunWithBorrowedCallback(1, l); n != 1 {
					t.Errorf("RunWithBorrowedCallback = %d, want 1", n)
				}
			}()
		}
		wg.Wait()
		close(doneCh)
	}()

	select {
	case <-doneCh:
	case <-time.After(10 * time.Second):
		t.Fatalf("deadlock in 64-way saturated recursive callbacks (entered=%d done=%d)", entered.Load(), doneCount.Load())
	}
	if got := doneCount.Load(); got != total {
		t.Fatalf("doneCount = %d, want %d", got, total)
	}
}

func TestConcurrentEmbeddedFirstOpenSingleBoot(t *testing.T) {
	raw, err := os.ReadFile(demoLibPath(t))
	if err != nil {
		t.Fatal(err)
	}
	// Unique gzip header comment yields a fresh digest distinct from earlier tests.
	var gzBuf bytes.Buffer
	gz := gzip.NewWriter(&gzBuf)
	gz.Comment = "concurrent-single-boot-test"
	if _, err := gz.Write(raw); err != nil {
		t.Fatal(err)
	}
	if err := gz.Close(); err != nil {
		t.Fatal(err)
	}
	gzBytes := gzBuf.Bytes()

	const racers = 16
	start := make(chan struct{})
	libs := make([]*Library, racers)
	errs := make([]error, racers)
	var wg sync.WaitGroup
	for i := range racers {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			<-start
			libs[idx], errs[idx] = Open(scarf.WithEmbedded(gzBytes))
		}(i)
	}
	close(start)
	wg.Wait()

	for i := range racers {
		if errs[i] != nil {
			t.Fatalf("goroutine %d Open failed: %v", i, errs[i])
		}
		defer func(l *Library) { _ = l.Close() }(libs[i])
	}
	// All racers must resolve the exact same symbol address (single booted image).
	wantSym := libs[0].symFnAddF64
	for i := 1; i < racers; i++ {
		if libs[i].symFnAddF64 != wantSym {
			t.Fatalf("goroutine %d booted duplicate static image (sym 0x%x != 0x%x)", i, libs[i].symFnAddF64, wantSym)
		}
	}
}

func TestSearchDirPrecedenceOverEmbedded(t *testing.T) {
	raw, err := os.ReadFile(demoLibPath(t))
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	staged := filepath.Join(dir, scarf.PlatformLibFilename(DefaultLibName))
	if err := os.WriteFile(staged, raw, 0o755); err != nil {
		t.Fatal(err)
	}
	// WithSearchDirs must take precedence over WithEmbedded (even if embedded is invalid).
	lib, err := Open(
		scarf.WithSearchDirs(dir),
		scarf.WithEmbedded([]byte("not-an-elf")),
	)
	if err != nil {
		t.Fatalf("Open(SearchDirs+Embedded): %v", err)
	}
	defer func() { _ = lib.Close() }()
	if got := lib.AddF64(4, 5); got != 9 {
		t.Fatalf("AddF64 = %v, want 9", got)
	}
}

func TestRejectsNonScarfStaticPIEBeforeClone(t *testing.T) {
	raw, err := os.ReadFile(demoLibPath(t))
	if err != nil {
		t.Fatal(err)
	}
	// Corrupt only the symbol name "__scarf_static_trampoline" in a copy so
	// the loader rejects it before calling clone().
	corrupted := bytes.Replace(raw, []byte("__scarf_static_trampoline"), []byte("__other_static_trampoline"), 1)
	badPath := filepath.Join(t.TempDir(), "not-scarf-static")
	if err := os.WriteFile(badPath, corrupted, 0o755); err != nil {
		t.Fatal(err)
	}

	start := time.Now()
	_, err = Open(scarf.WithPath(badPath))
	if err == nil {
		t.Fatal("expected error for static-PIE missing __scarf_static_trampoline")
	}
	if !strings.Contains(err.Error(), "__scarf_static_trampoline") {
		t.Fatalf("unexpected error: %v", err)
	}
	if elapsed := time.Since(start); elapsed > time.Second {
		t.Fatalf("rejection took too long (%v); should fail before clone()", elapsed)
	}
}

func BenchmarkDemoAddF64Parallel(b *testing.B) {
	lib := openDemo(b)
	b.ReportAllocs()
	b.ResetTimer()
	b.RunParallel(func(pb *testing.PB) {
		var sink float64
		for pb.Next() {
			sink += lib.AddF64(1.25, 2.75)
		}
		_ = sink
	})
}

func BenchmarkDemoXorInto64KB(b *testing.B) {
	lib := openDemo(b)
	src := bytes.Repeat([]byte{0xab}, 64*1024)
	dst := make([]byte, len(src))
	b.SetBytes(int64(len(src)))
	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		if _, err := lib.XorInto(src, 0x5a, dst); err != nil {
			b.Fatal(err)
		}
	}
}
