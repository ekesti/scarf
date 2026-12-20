package scarf

import (
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"unsafe"

	"ekesti.dev/c0/rt"
)

// LoadOptions configures how a Rust library is located, verified, and loaded.
type LoadOptions struct {
	Path           string
	Name           string
	EnvVar         string
	SearchDirs     []string
	ExpectedSHA256 string
	Embedded       []byte
	CacheDir       string
	Self           bool
	StaticLookup   uintptr
}

// Option configures a LoadOptions value passed to Open or Init.
type Option func(*LoadOptions)

// WithPath loads the shared library from an explicit file path.
func WithPath(path string) Option {
	return func(o *LoadOptions) { o.Path = path }
}

// WithName overrides the platform library stem name (e.g. "mylib" -> libmylib.so).
func WithName(name string) Option {
	return func(o *LoadOptions) { o.Name = name }
}

// WithEnvVar sets the environment variable consulted for an override path.
func WithEnvVar(envVar string) Option {
	return func(o *LoadOptions) { o.EnvVar = envVar }
}

// WithSearchDirs appends directories searched for the shared library.
func WithSearchDirs(dirs ...string) Option {
	return func(o *LoadOptions) { o.SearchDirs = append(o.SearchDirs, dirs...) }
}

// WithSHA256 requires the resolved library file to match the given hex SHA-256 digest.
func WithSHA256(hexDigest string) Option {
	return func(o *LoadOptions) { o.ExpectedSHA256 = hexDigest }
}

// WithEmbedded provides embedded shared library bytes (e.g. from //go:embed),
// raw or gzip-compressed, extracted on demand to a SHA-256-keyed cache directory.
func WithEmbedded(data []byte) Option {
	return func(o *LoadOptions) {
		o.Embedded = data
		o.Self = false
		o.StaticLookup = 0
	}
}

// WithCacheDir sets the directory used when extracting embedded library bytes.
func WithCacheDir(dir string) Option {
	return func(o *LoadOptions) { o.CacheDir = dir }
}

// WithSelf resolves scarf symbols from the current process image via
// dlopen(NULL) / GetModuleHandleW(0). Explicit Path or EnvVar overrides still win.
func WithSelf() Option {
	return func(o *LoadOptions) {
		o.Self = true
		o.Embedded = nil
		o.StaticLookup = 0
	}
}

// WithStaticLookup resolves scarf symbols directly through a linked native
// lookup function of C signature `uintptr_t fn(const uint8_t *name, size_t len)`.
// Unlike dlopen(NULL), this keeps every exported symbol referenced against
// Apple ld64 -dead_strip and ELF --gc-sections and works inside RTLD_LOCAL
// Android JNI libraries. Explicit Path or EnvVar overrides still win.
func WithStaticLookup(fnAddr uintptr) Option {
	return func(o *LoadOptions) {
		o.StaticLookup = fnAddr
		o.Embedded = nil
		o.Self = false
	}
}

// WithSystemLib selects a system-installed or platform-packaged shared library
// by stem name (e.g. Android jniLibs) and clears any previously registered
// embedded or static defaults.
func WithSystemLib(name string) Option {
	return func(o *LoadOptions) {
		o.Name = name
		o.Embedded = nil
		o.Self = false
		o.StaticLookup = 0
	}
}

// ApplyOptions applies opts onto base and returns the resulting LoadOptions.
func ApplyOptions(base LoadOptions, opts ...Option) LoadOptions {
	for _, opt := range opts {
		if opt != nil {
			opt(&base)
		}
	}
	return base
}

type Library struct {
	handle        uintptr
	staticLookup  uintptr
	path          string
	abiInfo       ABIInfo
	podLayouts    []PodLayout
	symFree       uintptr
	symFuturePoll uintptr
	symFutureDrop uintptr
	closed        atomic.Bool
}

func lookupStaticSymbol(fnAddr uintptr, name string) (uintptr, error) {
	if fnAddr == 0 || name == "" {
		return 0, fmt.Errorf("symbol %q not found in static table", name)
	}
	sym := rt.GP2(fnAddr, Ptr(unsafe.Pointer(unsafe.StringData(name))), uintptr(len(name)))
	runtime.KeepAlive(name)
	if sym == 0 {
		return 0, fmt.Errorf("symbol %q not found in static table", name)
	}
	return sym, nil
}

var (
	loadedLibsMu sync.Mutex
	loadedLibs   = make(map[string]uintptr)
)

// openOrReuseSharedLib loads path at most once per process and keeps the
// native image resident. Calling dlclose / FreeLibrary on a Rust cdylib is
// unsafe while background threads, TLS destructors, or global state may still
// execute code in the library (especially on Windows where FreeLibrary unmaps
// executable pages as soon as the loader refcount hits zero).
func openOrReuseSharedLib(path string) (uintptr, error) {
	key := path
	if filepath.IsAbs(path) || strings.ContainsAny(path, "/\\") {
		if abs, err := filepath.Abs(path); err == nil {
			key = abs
		}
		if realPath, err := filepath.EvalSymlinks(key); err == nil {
			key = realPath
		}
	}
	if runtime.GOOS == "windows" {
		key = strings.ToLower(key)
	}

	loadedLibsMu.Lock()
	defer loadedLibsMu.Unlock()
	if h, ok := loadedLibs[key]; ok {
		return h, nil
	}
	h, err := openSharedLib(path)
	if err != nil {
		return 0, err
	}
	loadedLibs[key] = h
	return h, nil
}

func PlatformLibFilename(stem string) string {
	switch runtime.GOOS {
	case "darwin", "ios":
		return "lib" + stem + ".dylib"
	case "windows":
		return stem + ".dll"
	default:
		return "lib" + stem + ".so"
	}
}

func Open(opts LoadOptions, moduleName string, wantProtocol uint32, wantSchemaHash uint64) (*Library, error) {
	explicitPath := opts.Path
	if explicitPath == "" && opts.EnvVar != "" {
		explicitPath = os.Getenv(opts.EnvVar)
	}

	var (
		path         string
		h            uintptr
		staticLookup uintptr
		err          error
	)
	switch {
	case explicitPath == "" && opts.StaticLookup != 0:
		path = "<static>"
		staticLookup = opts.StaticLookup
	case explicitPath == "" && opts.Self:
		path = "<self>"
		h, err = openSelfLib()
		if err != nil {
			return nil, fmt.Errorf("scarf: open current process image: %w", err)
		}
	default:
		path, err = resolveLibraryPath(opts)
		if err != nil {
			// When no file path or embedded payload matched, fall back to the
			// platform dynamic linker with the bare library filename (required
			// on Android where jniLibs are resolved by Bionic via dlopen("libX.so")).
			if explicitPath == "" && opts.Name != "" && len(opts.Embedded) == 0 && opts.ExpectedSHA256 == "" {
				filename := PlatformLibFilename(opts.Name)
				if sysHandle, sysErr := openOrReuseSharedLib(filename); sysErr == nil {
					path = filename
					h = sysHandle
					err = nil
				} else {
					return nil, fmt.Errorf("%w (system loader %q: %v); %s", err, filename, sysErr, missingLibraryHint(opts))
				}
			}
			if err != nil {
				if explicitPath == "" && opts.Name != "" && len(opts.Embedded) == 0 {
					return nil, fmt.Errorf("%w; %s", err, missingLibraryHint(opts))
				}
				return nil, err
			}
		} else {
			if opts.ExpectedSHA256 != "" {
				if err := verifyFileSHA256(path, opts.ExpectedSHA256); err != nil {
					return nil, err
				}
			}
			h, err = openOrReuseSharedLib(path)
			if err != nil {
				return nil, fmt.Errorf("scarf: open %q: %w", path, err)
			}
		}
	}

	resolveSym := func(name string) (uintptr, error) {
		if staticLookup != 0 {
			return lookupStaticSymbol(staticLookup, name)
		}
		return lookupSymbol(h, name)
	}

	prefix := "__scarf_" + moduleName + "_"
	reqSym := func(suffix string) (uintptr, error) {
		name := prefix + suffix
		sym, err := resolveSym(name)
		if err != nil {
			return 0, fmt.Errorf("scarf: lookup %s in %q: %w", name, path, err)
		}
		return sym, nil
	}

	symInfo, err := reqSym("abi_info")
	if err != nil {
		return nil, err
	}
	symPod, err := reqSym("pod_layout")
	if err != nil {
		return nil, err
	}
	symFree, err := reqSym("free")
	if err != nil {
		return nil, err
	}
	symSetTramp, err := reqSym("set_trampoline")
	if err != nil {
		return nil, err
	}
	symFuturePoll, err := reqSym("future_poll")
	if err != nil {
		return nil, err
	}
	symFutureDrop, err := reqSym("future_drop")
	if err != nil {
		return nil, err
	}

	var info ABIInfo
	rt.GP1(symInfo, Ptr(unsafe.Pointer(&info)))
	runtime.KeepAlive(&info)

	if info.ProtocolVersion != wantProtocol {
		return nil, fmt.Errorf(
			"scarf: protocol version mismatch in %q: got %d, want %d",
			path, info.ProtocolVersion, wantProtocol,
		)
	}
	if info.SchemaHash != wantSchemaHash {
		return nil, fmt.Errorf(
			"scarf: schema hash mismatch in %q: got 0x%016x, want 0x%016x (regenerate bindings or rebuild cdylib)",
			path, info.SchemaHash, wantSchemaHash,
		)
	}

	rt.GP1(symSetTramp, GlobalTrampolineAddr())

	layouts := make([]PodLayout, 0, info.PodCount)
	for i := range info.PodCount {
		var raw rawPodLayout
		ok := rt.GP2(symPod, uintptr(i), Ptr(unsafe.Pointer(&raw)))
		runtime.KeepAlive(&raw)
		if ok == 0 {
			break
		}
		layouts = append(layouts, decodePodLayout(raw))
	}

	lib := &Library{
		handle:        h,
		staticLookup:  staticLookup,
		path:          path,
		abiInfo:       info,
		podLayouts:    layouts,
		symFree:       symFree,
		symFuturePoll: symFuturePoll,
		symFutureDrop: symFutureDrop,
	}
	return lib, nil
}

func foreignString(ptr, n uintptr) string {
	if ptr == 0 || n == 0 {
		return ""
	}
	return string(unsafe.Slice((*byte)(foreignPtr(ptr)), n))
}

func decodePodLayout(raw rawPodLayout) PodLayout {
	var fields []PodFieldLayout
	if raw.fieldsPtr != 0 && raw.fieldsLen > 0 {
		rawFields := unsafe.Slice((*rawPodFieldLayout)(foreignPtr(raw.fieldsPtr)), raw.fieldsLen)
		fields = make([]PodFieldLayout, len(rawFields))
		for i, rf := range rawFields {
			fields[i] = PodFieldLayout{Name: foreignString(rf.namePtr, rf.nameLen), Offset: rf.offset}
		}
	}
	return PodLayout{
		Name:   foreignString(raw.namePtr, raw.nameLen),
		Size:   raw.size,
		Align:  raw.align,
		Fields: fields,
	}
}

func (l *Library) Path() string { return l.path }

func (l *Library) ABIInfo() ABIInfo { return l.abiInfo }

func (l *Library) PodLayouts() []PodLayout {
	out := make([]PodLayout, len(l.podLayouts))
	copy(out, l.podLayouts)
	return out
}

func (l *Library) Sym(name string) (uintptr, error) {
	if l.closed.Load() {
		return 0, ErrClosedLibrary
	}

	var (
		sym uintptr
		err error
	)
	if l.staticLookup != 0 {
		sym, err = lookupStaticSymbol(l.staticLookup, name)
	} else {
		sym, err = lookupSymbol(l.handle, name)
	}
	if err != nil {
		return 0, fmt.Errorf("scarf: lookup symbol %q in %q: %w", name, l.path, err)
	}
	return sym, nil
}

func (l *Library) FreeBuf(buf Buf) {
	if buf.Ptr == 0 || buf.Cap == 0 {
		return
	}
	rt.GP3(l.symFree, buf.Ptr, buf.Len, buf.Cap)
}

func (l *Library) TakePanic(buf Buf) *PanicError {
	msg := string(buf.Bytes())
	l.FreeBuf(buf)
	if msg == "" {
		msg = "rust panic"
	}
	return &PanicError{Message: msg}
}

func (l *Library) TakeOwnedBytes(buf Buf) *OwnedBytes {
	return newOwnedBytes(l, buf)
}

// NewObjectHandle creates a concurrency-safe handle tied to this Library's
// lifetime so Close() will not unload the shared library while the object is
// still alive.
func (l *Library) NewObjectHandle(raw uint64, symDrop uintptr) *ObjectHandle {
	return newObjectHandle(l, raw, symDrop)
}

// DropFuture drops a boxed Rust Future, iterator, or Stream handle.
func (l *Library) DropFuture(handle uint64) {
	if handle != 0 {
		rt.ReenterGP1(l.symFutureDrop, uintptr(handle))
	}
}

func (l *Library) pollOnce(handle, wakeCBID uint64) (uintptr, Buf) {
	frame := AcquireFrame()
	status := rt.ReenterGP3(
		l.symFuturePoll,
		uintptr(handle),
		uintptr(wakeCBID),
		uintptr(unsafe.Pointer(&frame.OutBuf)),
	)
	outBuf := frame.OutBuf
	ReleaseFrame(frame)
	return status, outBuf
}

func (l *Library) pollAsync(ctx context.Context, handle, wakeCBID uint64, wakeCh <-chan struct{}) (uintptr, Buf, error) {
	if err := ctx.Err(); err != nil {
		return 0, Buf{}, err
	}
	for {
		status, outBuf := l.pollOnce(handle, wakeCBID)
		if status != StatusPending {
			return status, outBuf, nil
		}
		select {
		case <-wakeCh:
		case <-ctx.Done():
			return 0, Buf{}, ctx.Err()
		}
	}
}

// PollSyncStream polls a synchronous Rust iterator handle for the next item.
func (l *Library) PollSyncStream(handle uint64) (uintptr, Buf) {
	return l.pollOnce(handle, 0)
}

// AsyncStream drives an asynchronous Rust Stream handle across multiple polls
// using a single registered wake channel.
type AsyncStream struct {
	lib      *Library
	handle   uint64
	wakeCh   chan struct{}
	wakeCBID uint64
	closed   bool
}

// NewAsyncStream wraps a Rust Stream handle returned by an exported start function.
// Callers must call Close when iteration finishes or stops early.
func (l *Library) NewAsyncStream(handle uint64) *AsyncStream {
	wakeCh := make(chan struct{}, 1)
	wakeCBID := registerWakeChan(wakeCh)
	return &AsyncStream{
		lib:      l,
		handle:   handle,
		wakeCh:   wakeCh,
		wakeCBID: wakeCBID,
	}
}

// Next polls the Rust Stream until the next item, completion (StatusDone),
// panic (StatusPanic), or ctx cancellation.
func (s *AsyncStream) Next(ctx context.Context) (uintptr, Buf, error) {
	return s.lib.pollAsync(ctx, s.handle, s.wakeCBID, s.wakeCh)
}

// Close drops the Rust Stream handle (cancelling any pending work) and
// unregisters the wake channel. Calling Close more than once is a no-op.
func (s *AsyncStream) Close() {
	if s.closed {
		return
	}
	s.closed = true
	// Drop the Rust stream first so GoWaker stops firing before unregistering.
	s.lib.DropFuture(s.handle)
	s.handle = 0
	unregisterWakeChan(s.wakeCBID)
	s.wakeCBID = 0
}

// AwaitFuture drives a Rust Future handle to completion or context cancellation.
// The Rust Future is always dropped before AwaitFuture returns (canceling any
// pending Rust work when ctx is canceled). When ctxErr is non-nil, outBuf is
// empty and does not need to be freed.
func (l *Library) AwaitFuture(ctx context.Context, futHandle uint64) (uintptr, Buf, error) {
	wakeCh := make(chan struct{}, 1)
	wakeCBID := registerWakeChan(wakeCh)
	defer unregisterWakeChan(wakeCBID)
	defer l.DropFuture(futHandle)

	return l.pollAsync(ctx, futHandle, wakeCBID, wakeCh)
}

// Close marks the Library handle as closed so further Sym lookups fail with
// ErrClosedLibrary. The underlying native cdylib stays mapped for the lifetime
// of the process so live handles, OwnedBytes, and background Rust threads
// remain safe.
func (l *Library) Close() error {
	l.closed.Store(true)
	return nil
}

func resolveLibraryPath(opts LoadOptions) (string, error) {
	if opts.Path != "" {
		return opts.Path, nil
	}
	if opts.EnvVar != "" {
		if v := os.Getenv(opts.EnvVar); v != "" {
			return v, nil
		}
	}
	if opts.Name == "" {
		return "", fmt.Errorf("scarf: either LoadOptions.Path or LoadOptions.Name must be set")
	}
	filename := PlatformLibFilename(opts.Name)
	var tried []string

	check := func(candidate string) (string, bool) {
		tried = append(tried, candidate)
		info, err := os.Stat(candidate)
		if err != nil || info.IsDir() {
			return candidate, false
		}
		// Always return an absolute path for filesystem matches so dlopen never
		// treats a relative match (such as WithSearchDirs(".")) as a bare soname.
		if abs, absErr := filepath.Abs(candidate); absErr == nil {
			return abs, true
		}
		return candidate, true
	}

	for _, dir := range opts.SearchDirs {
		if p, ok := check(filepath.Join(dir, filename)); ok {
			return p, nil
		}
	}

	if exe, err := os.Executable(); err == nil {
		exeDir := filepath.Dir(exe)
		if p, ok := check(filepath.Join(exeDir, filename)); ok {
			return p, nil
		}
		switch runtime.GOOS {
		case "darwin":
			if p, ok := check(filepath.Join(exeDir, "..", "Frameworks", filename)); ok {
				return p, nil
			}
		case "ios":
			if p, ok := check(filepath.Join(exeDir, "Frameworks", filename)); ok {
				return p, nil
			}
		}
	}

	if len(opts.Embedded) > 0 {
		return extractEmbeddedLib(opts.Embedded, opts.CacheDir)
	}

	return "", fmt.Errorf("scarf: library %q not found (tried: %s)", filename, strings.Join(tried, ", "))
}

func missingLibraryHint(opts LoadOptions) string {
	platform := runtime.GOOS + "/" + runtime.GOARCH
	if opts.EnvVar != "" {
		return fmt.Sprintf(
			"no embedded binary for %s: use a release tag (vX.Y.Z), set %s or scarf.WithPath, or build one with `scarf bundle`",
			platform, opts.EnvVar,
		)
	}
	return fmt.Sprintf(
		"no embedded binary for %s: use a release tag (vX.Y.Z), pass scarf.WithPath, or build one with `scarf bundle`",
		platform,
	)
}

func isGzipData(data []byte) bool {
	return len(data) >= 2 && data[0] == 0x1f && data[1] == 0x8b
}

func extractEmbeddedLib(data []byte, cacheDir string) (string, error) {
	p, err := extractEmbeddedToDisk(data, cacheDir)
	if err == nil {
		return p, nil
	}
	// On read-only Linux containers where cacheDir/temp is unwritable, fall
	// back to an in-memory memfd_create descriptor loaded via /proc/self/fd.
	if memPath, memErr := extractEmbeddedMemfd(data); memErr == nil {
		return memPath, nil
	}
	return "", err
}

func extractEmbeddedToDisk(data []byte, cacheDir string) (string, error) {
	sum := sha256.Sum256(data)
	hexSum := hex.EncodeToString(sum[:])
	gzipped := isGzipData(data)

	baseDir := cacheDir
	if baseDir == "" {
		var err error
		baseDir, err = os.UserCacheDir()
		if err != nil {
			baseDir = os.TempDir()
		}
		baseDir = filepath.Join(baseDir, "scarf")
	}
	targetDir := filepath.Join(baseDir, hexSum[:16])
	if err := os.MkdirAll(targetDir, 0o755); err != nil {
		return "", fmt.Errorf("scarf: create cache dir %q: %w", targetDir, err)
	}
	// Content-addressed filename ensures multiple packages sharing one bundled
	// embedded library extract once and reuse the same dlopen handle.
	filename := PlatformLibFilename("scarf")
	targetPath := filepath.Join(targetDir, filename)
	digestPath := targetPath + ".sha256"

	if gzipped {
		if rawDigest, err := os.ReadFile(digestPath); err == nil {
			if verifyFileSHA256(targetPath, strings.TrimSpace(string(rawDigest))) == nil {
				return targetPath, nil
			}
		}
	} else if err := verifyFileSHA256(targetPath, hexSum); err == nil {
		return targetPath, nil
	}

	tmp, err := os.CreateTemp(targetDir, filename+".tmp-*")
	if err != nil {
		return "", fmt.Errorf("scarf: create temp lib: %w", err)
	}
	tmpPath := tmp.Name()
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			_ = os.Remove(tmpPath)
		}
	}()

	rawHex := hexSum
	if gzipped {
		gz, err := gzip.NewReader(bytes.NewReader(data))
		if err != nil {
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib: %w", err)
		}
		h := sha256.New()
		if _, err := io.Copy(io.MultiWriter(tmp, h), gz); err != nil {
			_ = gz.Close()
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib: %w", err)
		}
		if err := gz.Close(); err != nil {
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib: %w", err)
		}
		rawHex = hex.EncodeToString(h.Sum(nil))
	} else {
		if _, err := tmp.Write(data); err != nil {
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: write temp lib: %w", err)
		}
	}
	if err := tmp.Chmod(0o755); err != nil {
		_ = tmp.Close()
		return "", fmt.Errorf("scarf: chmod temp lib: %w", err)
	}
	if err := tmp.Close(); err != nil {
		return "", fmt.Errorf("scarf: close temp lib: %w", err)
	}
	if err := os.Rename(tmpPath, targetPath); err != nil {
		// Another process may have extracted (or loaded on Windows) the exact
		// same content concurrently. Reuse it only if its digest matches.
		if verifyFileSHA256(targetPath, rawHex) == nil {
			return targetPath, nil
		}
		return "", fmt.Errorf("scarf: install cached lib: %w", err)
	}
	cleanupTmp = false
	if gzipped {
		// Persist uncompressed SHA-256 atomically so subsequent cache hits
		// detect truncated or corrupted cached libraries.
		if dTmp, err := os.CreateTemp(targetDir, filename+".sha256.tmp-*"); err == nil {
			dPath := dTmp.Name()
			if _, wErr := dTmp.WriteString(rawHex + "\n"); wErr == nil && dTmp.Close() == nil {
				if os.Rename(dPath, digestPath) != nil {
					_ = os.Remove(dPath)
				}
			} else {
				_ = dTmp.Close()
				_ = os.Remove(dPath)
			}
		}
	}
	return targetPath, nil
}

func verifyFileSHA256(path, wantHex string) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return err
	}
	got := hex.EncodeToString(h.Sum(nil))
	if !strings.EqualFold(got, strings.TrimSpace(wantHex)) {
		return fmt.Errorf("scarf: sha256 mismatch for %q: got %s, want %s", path, got, wantHex)
	}
	return nil
}
