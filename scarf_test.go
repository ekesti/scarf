package scarf

import (
	"bytes"
	"compress/gzip"
	"crypto/sha256"
	"encoding/hex"
	"math"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestWireRoundTrip(t *testing.T) {
	w := NewWireWriter()
	w.WriteBool(true)
	w.WriteBool(false)
	w.WriteI8(-7)
	w.WriteU8(200)
	w.WriteI16(-1234)
	w.WriteU16(54321)
	w.WriteI32(-99999)
	w.WriteU32(0xdeadbeef)
	w.WriteI64(-1 << 50)
	w.WriteU64(1 << 60)
	w.WriteIsize(-42)
	w.WriteUsize(42)
	w.WriteF32(1.5)
	w.WriteF64(math.Pi)
	w.WriteBytes([]byte{1, 2, 3, 4})
	w.WriteString("scarf-wire-test")

	r := NewWireReader(w.Bytes())
	b1, err := r.ReadBool()
	if err != nil || !b1 {
		t.Fatalf("b1=%v err=%v", b1, err)
	}
	b2, err := r.ReadBool()
	if err != nil || b2 {
		t.Fatalf("b2=%v err=%v", b2, err)
	}
	if v, err := r.ReadI8(); err != nil || v != -7 {
		t.Fatalf("i8=%v err=%v", v, err)
	}
	if v, err := r.ReadU8(); err != nil || v != 200 {
		t.Fatalf("u8=%v err=%v", v, err)
	}
	if v, err := r.ReadI16(); err != nil || v != -1234 {
		t.Fatalf("i16=%v err=%v", v, err)
	}
	if v, err := r.ReadU16(); err != nil || v != 54321 {
		t.Fatalf("u16=%v err=%v", v, err)
	}
	if v, err := r.ReadI32(); err != nil || v != -99999 {
		t.Fatalf("i32=%v err=%v", v, err)
	}
	if v, err := r.ReadU32(); err != nil || v != 0xdeadbeef {
		t.Fatalf("u32=%v err=%v", v, err)
	}
	if v, err := r.ReadI64(); err != nil || v != -1<<50 {
		t.Fatalf("i64=%v err=%v", v, err)
	}
	if v, err := r.ReadU64(); err != nil || v != 1<<60 {
		t.Fatalf("u64=%v err=%v", v, err)
	}
	if v, err := r.ReadIsize(); err != nil || v != -42 {
		t.Fatalf("isize=%v err=%v", v, err)
	}
	if v, err := r.ReadUsize(); err != nil || v != 42 {
		t.Fatalf("usize=%v err=%v", v, err)
	}
	if v, err := r.ReadF32(); err != nil || v != 1.5 {
		t.Fatalf("f32=%v err=%v", v, err)
	}
	if v, err := r.ReadF64(); err != nil || v != math.Pi {
		t.Fatalf("f64=%v err=%v", v, err)
	}
	if v, err := r.ReadBytesCopy(); err != nil || len(v) != 4 || v[3] != 4 {
		t.Fatalf("bytes=%v err=%v", v, err)
	}
	if v, err := r.ReadString(); err != nil || v != "scarf-wire-test" {
		t.Fatalf("str=%q err=%v", v, err)
	}
	if !r.EOF() {
		t.Fatal("expected EOF")
	}
}

func TestResolveLibraryPathPrecedence(t *testing.T) {
	dir1 := t.TempDir()
	dir2 := t.TempDir()
	fname := PlatformLibFilename("widget")
	f1 := filepath.Join(dir1, fname)
	f2 := filepath.Join(dir2, fname)
	if err := os.WriteFile(f1, []byte("one"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(f2, []byte("two"), 0o755); err != nil {
		t.Fatal(err)
	}

	// Explicit Path wins over EnvVar and SearchDirs.
	t.Setenv("TEST_SCARF_WIDGET_PATH", f2)
	got, err := resolveLibraryPath(LoadOptions{
		Path:       f1,
		Name:       "widget",
		EnvVar:     "TEST_SCARF_WIDGET_PATH",
		SearchDirs: []string{dir2},
	})
	if err != nil || got != f1 {
		t.Fatalf("explicit path got (%q, %v), want %q", got, err, f1)
	}

	// EnvVar wins over SearchDirs.
	got, err = resolveLibraryPath(LoadOptions{
		Name:       "widget",
		EnvVar:     "TEST_SCARF_WIDGET_PATH",
		SearchDirs: []string{dir1},
	})
	if err != nil || got != f2 {
		t.Fatalf("env var got (%q, %v), want %q", got, err, f2)
	}

	// SearchDirs order respected when EnvVar unset.
	t.Setenv("TEST_SCARF_WIDGET_PATH", "")
	got, err = resolveLibraryPath(LoadOptions{
		Name:       "widget",
		EnvVar:     "TEST_SCARF_WIDGET_PATH",
		SearchDirs: []string{dir1, dir2},
	})
	if err != nil || got != f1 {
		t.Fatalf("search dirs got (%q, %v), want %q", got, err, f1)
	}
}

func TestExtractEmbeddedAndVerifySHA256(t *testing.T) {
	cacheDir := t.TempDir()
	payload := []byte("fake-shared-lib-payload")
	sum := sha256.Sum256(payload)
	hexSum := hex.EncodeToString(sum[:])

	p1, err := extractEmbeddedLib(payload, cacheDir)
	if err != nil {
		t.Fatalf("extractEmbeddedLib: %v", err)
	}
	if err := verifyFileSHA256(p1, hexSum); err != nil {
		t.Fatalf("verifyFileSHA256: %v", err)
	}
	// Second call hits cache idempotently.
	p2, err := extractEmbeddedLib(payload, cacheDir)
	if err != nil || p2 != p1 {
		t.Fatalf("second extract = (%q, %v), want %q", p2, err, p1)
	}
	// Tampering is detected.
	if err := os.WriteFile(filepath.Join(cacheDir, "tampered"), []byte("bad"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := verifyFileSHA256(filepath.Join(cacheDir, "tampered"), hexSum); err == nil {
		t.Fatal("expected sha256 mismatch error")
	}
}

func TestExtractEmbeddedGzip(t *testing.T) {
	cacheDir := t.TempDir()
	raw := []byte("fake-gzip-shared-lib-payload-1234567890")
	rawSum := sha256.Sum256(raw)
	rawHex := hex.EncodeToString(rawSum[:])

	var gzBuf bytes.Buffer
	gw := gzip.NewWriter(&gzBuf)
	if _, err := gw.Write(raw); err != nil {
		t.Fatal(err)
	}
	if err := gw.Close(); err != nil {
		t.Fatal(err)
	}

	p1, err := extractEmbeddedLib(gzBuf.Bytes(), cacheDir)
	if err != nil {
		t.Fatalf("extractEmbeddedLib(gzip): %v", err)
	}
	if err := verifyFileSHA256(p1, rawHex); err != nil {
		t.Fatalf("decompressed sha256 mismatch: %v", err)
	}
	// Cache hit without re-decompressing.
	p2, err := extractEmbeddedLib(gzBuf.Bytes(), cacheDir)
	if err != nil || p2 != p1 {
		t.Fatalf("second extract = (%q, %v), want %q", p2, err, p1)
	}

	// Corrupted cached file must be detected via .sha256 and automatically re-extracted.
	if err := os.WriteFile(p1, []byte("truncated"), 0o755); err != nil {
		t.Fatal(err)
	}
	p3, err := extractEmbeddedLib(gzBuf.Bytes(), cacheDir)
	if err != nil || p3 != p1 {
		t.Fatalf("re-extract after corruption = (%q, %v), want %q", p3, err, p1)
	}
	if err := verifyFileSHA256(p3, rawHex); err != nil {
		t.Fatalf("re-extracted file sha256 mismatch: %v", err)
	}

	// Corrupt gzip payload returns an error.
	if _, err := extractEmbeddedLib([]byte{0x1f, 0x8b, 0x08, 0x00, 0xff}, cacheDir); err == nil {
		t.Fatal("expected error for corrupt gzip data")
	}
}

func TestWithSelfAndOpenSelfLib(t *testing.T) {
	opts := ApplyOptions(LoadOptions{Name: "demo", Embedded: []byte("old")}, WithSelf())
	if !opts.Self || opts.Embedded != nil {
		t.Fatalf("WithSelf did not set Self and clear Embedded: %+v", opts)
	}
	sysOpts := ApplyOptions(LoadOptions{Name: "demo", Embedded: []byte("old"), Self: true}, WithSystemLib("bundle"))
	if sysOpts.Name != "bundle" || sysOpts.Embedded != nil || sysOpts.Self || sysOpts.StaticLookup != 0 {
		t.Fatalf("WithSystemLib did not clear embedded/self state: %+v", sysOpts)
	}
	staticOpts := ApplyOptions(LoadOptions{Name: "demo", Embedded: []byte("old"), Self: true}, WithStaticLookup(0x1234))
	if staticOpts.StaticLookup != 0x1234 || staticOpts.Embedded != nil || staticOpts.Self {
		t.Fatalf("WithStaticLookup did not clear embedded/self state: %+v", staticOpts)
	}
	if _, err := openSelfLib(); err != nil {
		t.Fatalf("openSelfLib: %v", err)
	}
	// Missing module symbols in current process should report a lookup error on "<self>".
	if _, err := Open(opts, "nonexistent_self_module", 1, 0); err == nil {
		t.Fatal("expected Open with WithSelf() on nonexistent module to fail")
	}
}

func TestSearchDirDotReturnsAbsolutePath(t *testing.T) {
	tmp := t.TempDir()
	fname := PlatformLibFilename("dotlib")
	if err := os.WriteFile(filepath.Join(tmp, fname), []byte("ok"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Chdir(tmp)
	got, err := resolveLibraryPath(LoadOptions{
		Name:       "dotlib",
		SearchDirs: []string{"."},
	})
	if err != nil {
		t.Fatalf("resolveLibraryPath(.): %v", err)
	}
	if !filepath.IsAbs(got) {
		t.Fatalf("resolveLibraryPath(.) returned non-absolute path %q (would be misread as bare soname by dlopen)", got)
	}
}

func TestCallManyArgsViaRtExec(t *testing.T) {
	wakeCh := make(chan struct{}, 2)
	id := registerWakeChan(wakeCh)
	defer unregisterWakeChan(id)

	// 12 args (>10) exercises callMany and callManyReenter through c0/rt.Frame.Exec().
	args := []uintptr{uintptr(id), cbMethodWake, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11}
	if status := Call(GlobalTrampolineAddr(), args); status != cbStatusOK {
		t.Fatalf("Call(12 args) status = %d, want %d", status, cbStatusOK)
	}
	select {
	case <-wakeCh:
	default:
		t.Fatal("Call(12 args) did not trigger wake channel")
	}

	if status := CallReenter(GlobalTrampolineAddr(), args); status != cbStatusOK {
		t.Fatalf("CallReenter(12 args) status = %d, want %d", status, cbStatusOK)
	}
	select {
	case <-wakeCh:
	default:
		t.Fatal("CallReenter(12 args) did not trigger wake channel")
	}
}

func TestOpenMissingLibraryIncludesActionableHint(t *testing.T) {
	platform := runtime.GOOS + "/" + runtime.GOARCH

	_, err := Open(LoadOptions{
		Name:   "nonexistent_scarf_test_lib",
		EnvVar: "SCARF_NONEXISTENT_TEST_LIB",
	}, "nonexistent", 1, 0)
	if err == nil {
		t.Fatal("expected Open to fail for missing library")
	}
	msg := err.Error()
	for _, want := range []string{
		"no embedded binary for " + platform,
		"use a release tag (vX.Y.Z)",
		"SCARF_NONEXISTENT_TEST_LIB",
		"scarf.WithPath",
		"scarf bundle",
	} {
		if !strings.Contains(msg, want) {
			t.Fatalf("missing %q in error: %s", want, msg)
		}
	}

	// Explicit path failures should not claim an embedded binary is missing.
	_, err = Open(LoadOptions{
		Path: filepath.Join(t.TempDir(), PlatformLibFilename("nonexistent")),
	}, "nonexistent", 1, 0)
	if err == nil {
		t.Fatal("expected Open to fail for missing explicit path")
	}
	if strings.Contains(err.Error(), "no embedded binary") {
		t.Fatalf("unexpected embedded hint for explicit path error: %v", err)
	}
}
