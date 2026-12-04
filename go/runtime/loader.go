package runtime

import (
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"unsafe"
)

// LoadOptions configures how a Rust cdylib is located, verified, and loaded.
type LoadOptions struct {
	// Path, if non-empty, loads this exact library file directly.
	Path string
	// Name is the logical library stem (e.g. "demo" -> libdemo.so / libdemo.dylib / demo.dll).
	Name string
	// EnvVar optionally specifies an environment variable that overrides the library path.
	EnvVar string
	// SearchDirs are checked in order after Path and EnvVar.
	SearchDirs []string
	// ExpectedSHA256, if non-empty (hex), verifies the file SHA-256 before loading.
	ExpectedSHA256 string
	// Embedded optionally supplies raw library bytes to extract into CacheDir (or os.UserCacheDir)
	// keyed by SHA-256 when no on-disk file is found.
	Embedded []byte
	// CacheDir overrides the directory used when extracting Embedded bytes.
	CacheDir string
}

type Library struct {
	mu                 sync.Mutex
	handle             uintptr
	path               string
	abiInfo            ABIInfo
	podLayouts         []PodLayout
	symFree            uintptr
	symCancelToken     uintptr
	symDropCancelToken uintptr
	closed             bool
}

func PlatformLibFilename(stem string) string {
	switch runtime.GOOS {
	case "darwin":
		return "lib" + stem + ".dylib"
	case "windows":
		return stem + ".dll"
	default:
		return "lib" + stem + ".so"
	}
}

func Open(opts LoadOptions, wantProtocol uint32, wantSchemaHash uint64) (*Library, error) {
	path, err := resolveLibraryPath(opts)
	if err != nil {
		return nil, err
	}
	if opts.ExpectedSHA256 != "" {
		if err := verifyFileSHA256(path, opts.ExpectedSHA256); err != nil {
			return nil, err
		}
	}

	h, err := openSharedLib(path)
	if err != nil {
		return nil, fmt.Errorf("rustbridge: open %q: %w", path, err)
	}

	symInfo, err := lookupSymbol(h, "__rb_abi_info")
	if err != nil {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf("rustbridge: lookup __rb_abi_info in %q: %w", path, err)
	}
	symPod, err := lookupSymbol(h, "__rb_pod_layout")
	if err != nil {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf("rustbridge: lookup __rb_pod_layout in %q: %w", path, err)
	}
	symFree, err := lookupSymbol(h, "__rb_free")
	if err != nil {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf("rustbridge: lookup __rb_free in %q: %w", path, err)
	}
	symSetTramp, err := lookupSymbol(h, "__rb_set_trampoline")
	if err != nil {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf("rustbridge: lookup __rb_set_trampoline in %q: %w", path, err)
	}
	symCancelToken, err := lookupSymbol(h, "__rb_cancel_token")
	if err != nil {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf("rustbridge: lookup __rb_cancel_token in %q: %w", path, err)
	}
	symDropCancelToken, err := lookupSymbol(h, "__rb_drop_cancel_token")
	if err != nil {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf("rustbridge: lookup __rb_drop_cancel_token in %q: %w", path, err)
	}

	var info ABIInfo
	f := AcquireFrame()
	f.Args[0] = uintptr(unsafe.Pointer(&info))
	Call(symInfo, f.Args[:1])
	ReleaseFrame(f)
	runtime.KeepAlive(&info)

	if info.ProtocolVersion != wantProtocol {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf(
			"rustbridge: protocol version mismatch in %q: got %d, want %d",
			path, info.ProtocolVersion, wantProtocol,
		)
	}
	if info.SchemaHash != wantSchemaHash {
		_ = closeSharedLib(h)
		return nil, fmt.Errorf(
			"rustbridge: schema hash mismatch in %q: got 0x%016x, want 0x%016x (regenerate bindings or rebuild cdylib)",
			path, info.SchemaHash, wantSchemaHash,
		)
	}

	f = AcquireFrame()
	f.Args[0] = GlobalTrampolineAddr()
	Call(symSetTramp, f.Args[:1])
	ReleaseFrame(f)

	layouts := make([]PodLayout, 0, info.PodCount)
	for i := range info.PodCount {
		var raw rawPodLayout
		f := AcquireFrame()
		f.Args[0] = uintptr(i)
		f.Args[1] = uintptr(unsafe.Pointer(&raw))
		ok := Call(symPod, f.Args[:2])
		ReleaseFrame(f)
		runtime.KeepAlive(&raw)
		if ok == 0 {
			break
		}
		layouts = append(layouts, decodePodLayout(raw))
	}

	return &Library{
		handle:             h,
		path:               path,
		abiInfo:            info,
		podLayouts:         layouts,
		symFree:            symFree,
		symCancelToken:     symCancelToken,
		symDropCancelToken: symDropCancelToken,
	}, nil
}

func decodePodLayout(raw rawPodLayout) PodLayout {
	name := ""
	if raw.namePtr != 0 && raw.nameLen > 0 {
		name = string(unsafe.Slice((*byte)(foreignPtr(raw.namePtr)), raw.nameLen))
	}
	var fields []PodFieldLayout
	if raw.fieldsPtr != 0 && raw.fieldsLen > 0 {
		rawFields := unsafe.Slice((*rawPodFieldLayout)(foreignPtr(raw.fieldsPtr)), raw.fieldsLen)
		fields = make([]PodFieldLayout, len(rawFields))
		for i, rf := range rawFields {
			fname := ""
			if rf.namePtr != 0 && rf.nameLen > 0 {
				fname = string(unsafe.Slice((*byte)(foreignPtr(rf.namePtr)), rf.nameLen))
			}
			fields[i] = PodFieldLayout{Name: fname, Offset: rf.offset}
		}
	}
	return PodLayout{
		Name:   name,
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
	l.mu.Lock()
	h := l.handle
	closed := l.closed
	l.mu.Unlock()
	if closed || h == 0 {
		return 0, fmt.Errorf("rustbridge: library is closed")
	}
	sym, err := lookupSymbol(h, name)
	if err != nil {
		return 0, fmt.Errorf("rustbridge: lookup symbol %q in %q: %w", name, l.path, err)
	}
	return sym, nil
}

func (l *Library) FreeBuf(buf RbBuf) {
	if buf.Ptr == 0 || buf.Cap == 0 {
		return
	}
	f := AcquireFrame()
	f.Args[0] = buf.Ptr
	f.Args[1] = buf.Len
	f.Args[2] = buf.Cap
	Call(l.symFree, f.Args[:3])
	ReleaseFrame(f)
}

func (l *Library) TakePanic(buf RbBuf) *PanicError {
	msg := string(buf.Bytes())
	l.FreeBuf(buf)
	if msg == "" {
		msg = "rust panic"
	}
	return &PanicError{Message: msg}
}

func (l *Library) TakeOwnedBytes(buf RbBuf) *OwnedBytes {
	return newOwnedBytes(l, buf)
}

func (l *Library) CancelToken(handle uint64) {
	if handle == 0 || l.symCancelToken == 0 {
		return
	}
	f := AcquireFrame()
	f.Args[0] = uintptr(handle)
	Call(l.symCancelToken, f.Args[:1])
	ReleaseFrame(f)
}

func (l *Library) DropCancelToken(handle uint64) {
	if handle == 0 || l.symDropCancelToken == 0 {
		return
	}
	f := AcquireFrame()
	f.Args[0] = uintptr(handle)
	Call(l.symDropCancelToken, f.Args[:1])
	ReleaseFrame(f)
}

func (l *Library) Close() error {
	l.mu.Lock()
	if l.closed {
		l.mu.Unlock()
		return nil
	}
	l.closed = true
	h := l.handle
	l.handle = 0
	l.mu.Unlock()
	return closeSharedLib(h)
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
		return "", fmt.Errorf("rustbridge: either LoadOptions.Path or LoadOptions.Name must be set")
	}
	filename := PlatformLibFilename(opts.Name)
	var tried []string

	check := func(candidate string) (string, bool) {
		tried = append(tried, candidate)
		info, err := os.Stat(candidate)
		return candidate, err == nil && !info.IsDir()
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
		if runtime.GOOS == "darwin" {
			// Standard macOS .app bundle layout: Contents/MacOS/<exe> -> Contents/Frameworks/<lib>.dylib
			if p, ok := check(filepath.Join(exeDir, "..", "Frameworks", filename)); ok {
				return p, nil
			}
		}
	}

	if len(opts.Embedded) > 0 {
		return extractEmbeddedLib(opts.Embedded, filename, opts.CacheDir)
	}

	return "", fmt.Errorf("rustbridge: library %q not found (tried: %s)", filename, strings.Join(tried, ", "))
}

func extractEmbeddedLib(data []byte, filename, cacheDir string) (string, error) {
	sum := sha256.Sum256(data)
	hexSum := hex.EncodeToString(sum[:])

	baseDir := cacheDir
	if baseDir == "" {
		var err error
		baseDir, err = os.UserCacheDir()
		if err != nil {
			baseDir = os.TempDir()
		}
		baseDir = filepath.Join(baseDir, "rustbridge")
	}
	targetDir := filepath.Join(baseDir, hexSum[:16])
	if err := os.MkdirAll(targetDir, 0o755); err != nil {
		return "", fmt.Errorf("rustbridge: create cache dir %q: %w", targetDir, err)
	}
	targetPath := filepath.Join(targetDir, filename)
	if err := verifyFileSHA256(targetPath, hexSum); err == nil {
		return targetPath, nil
	}

	tmp, err := os.CreateTemp(targetDir, filename+".tmp-*")
	if err != nil {
		return "", fmt.Errorf("rustbridge: create temp lib: %w", err)
	}
	tmpPath := tmp.Name()
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return "", fmt.Errorf("rustbridge: write temp lib: %w", err)
	}
	if err := tmp.Chmod(0o755); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return "", fmt.Errorf("rustbridge: chmod temp lib: %w", err)
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return "", fmt.Errorf("rustbridge: close temp lib: %w", err)
	}
	if err := os.Rename(tmpPath, targetPath); err != nil {
		_ = os.Remove(tmpPath)
		return "", fmt.Errorf("rustbridge: install cached lib: %w", err)
	}
	return targetPath, nil
}

func verifyFileSHA256(path, wantHex string) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return err
	}
	got := hex.EncodeToString(h.Sum(nil))
	if !strings.EqualFold(got, strings.TrimSpace(wantHex)) {
		return fmt.Errorf("rustbridge: sha256 mismatch for %q: got %s, want %s", path, got, wantHex)
	}
	return nil
}
