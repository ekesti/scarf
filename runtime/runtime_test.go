package runtime

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"math"
	"os"
	"path/filepath"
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

func TestScratchWriteWithRetry(t *testing.T) {
	var s Scratch
	want := bytes.Repeat([]byte{0xab}, 1024)
	calls := 0
	got, err := s.WriteWithRetry(64, func(dst []byte) (int, int, error) {
		calls++
		if len(dst) < len(want) {
			return 0, len(want), nil
		}
		copy(dst, want)
		return len(want), len(want), nil
	})
	if err != nil {
		t.Fatalf("WriteWithRetry: %v", err)
	}
	if calls != 2 {
		t.Fatalf("calls = %d, want 2", calls)
	}
	if !bytes.Equal(got, want) {
		t.Fatal("payload mismatch")
	}
	// Second call fits without retry or reallocation.
	calls = 0
	got2, err := s.WriteWithRetry(64, func(dst []byte) (int, int, error) {
		calls++
		if len(dst) < len(want) {
			return 0, len(want), nil
		}
		copy(dst, want)
		return len(want), len(want), nil
	})
	if err != nil || !bytes.Equal(got2, want) {
		t.Fatalf("second WriteWithRetry failed: %v", err)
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

	p1, err := extractEmbeddedLib(payload, "libtest.so", cacheDir)
	if err != nil {
		t.Fatalf("extractEmbeddedLib: %v", err)
	}
	if err := verifyFileSHA256(p1, hexSum); err != nil {
		t.Fatalf("verifyFileSHA256: %v", err)
	}
	// Second call hits cache idempotently.
	p2, err := extractEmbeddedLib(payload, "libtest.so", cacheDir)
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
