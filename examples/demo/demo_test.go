package demo

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	scarf "github.com/ekesti/scarf/runtime"
)

func demoLibPath(t testing.TB) string {
	t.Helper()
	if p := os.Getenv("SCARF_TEST_LIB"); p != "" {
		return p
	}
	return filepath.Join("..", "..", "target", "release", scarf.PlatformLibFilename(DefaultLibName))
}

func openDemo(t testing.TB) *Library {
	t.Helper()
	lib, err := Open(scarf.WithPath(demoLibPath(t)))
	if err != nil {
		t.Fatalf("Open demo: %v", err)
	}
	t.Cleanup(func() { _ = lib.Close() })
	return lib
}

type recordingListener struct {
	mu           sync.Mutex
	steps        []uint32
	labels       []string
	stopAfter    uint32
	blobCalls    atomic.Int32
	expandFactor int
}

func (l *recordingListener) OnStep(step uint32, label string) bool {
	l.mu.Lock()
	l.steps = append(l.steps, step)
	l.labels = append(l.labels, label)
	stopAfter := l.stopAfter
	l.mu.Unlock()
	if stopAfter > 0 && step >= stopAfter {
		return false
	}
	return true
}

func (l *recordingListener) TransformBlob(data []byte) []byte {
	l.blobCalls.Add(1)
	factor := max(l.expandFactor, 1)
	out := make([]byte, 0, len(data)*factor)
	for range factor {
		for _, b := range data {
			out = append(out, b^0xff)
		}
	}
	return out
}

func TestScalarsAndPodSlices(t *testing.T) {
	lib := openDemo(t)

	if got := lib.AddF64(1.25, 40.75); got != 42.0 {
		t.Fatalf("AddF64 = %v, want 42", got)
	}

	pts := []Vec2{{X: 3, Y: 4}, {X: 1, Y: 2}}
	if got := lib.SumPod(pts); got != 30.0 {
		t.Fatalf("SumPod = %v, want 30", got)
	}

	lib.ScalePodInPlace(pts, 2.0)
	want := []Vec2{{X: 6, Y: 8}, {X: 2, Y: 4}}
	if !reflect.DeepEqual(pts, want) {
		t.Fatalf("ScalePodInPlace got %+v, want %+v", pts, want)
	}
}

func TestZeroCopyCallerProvidedBufferAndOwnedBytes(t *testing.T) {
	lib := openDemo(t)

	src := []byte("hello zero copy")
	dst := make([]byte, len(src))
	n, err := lib.XorInto(src, 0x5a, dst)
	if err != nil {
		t.Fatalf("XorInto: %v", err)
	}
	if int(n) != len(src) {
		t.Fatalf("XorInto n=%d, want %d", n, len(src))
	}
	roundtrip := make([]byte, len(src))
	if _, err := lib.XorInto(dst, 0x5a, roundtrip); err != nil {
		t.Fatalf("XorInto roundtrip: %v", err)
	}
	if !bytes.Equal(roundtrip, src) {
		t.Fatalf("roundtrip = %q, want %q", roundtrip, src)
	}

	if _, err := lib.XorInto(src, 0x5a, make([]byte, 2)); err == nil {
		t.Fatal("expected error for small dst")
	}

	// Caller-provided mutable slice with size probe + retry.
	buf := make([]byte, 32)
	if need := int(lib.FillPatternInto(2048, buf)); need != 2048 {
		t.Fatalf("FillPatternInto probe = %d, want 2048", need)
	}
	pattern := make([]byte, 2048)
	if wrote := int(lib.FillPatternInto(2048, pattern)); wrote != 2048 {
		t.Fatalf("FillPatternInto wrote = %d, want 2048", wrote)
	}
	if len(pattern) != 2048 || pattern[250] != 250 || pattern[251] != 0 {
		t.Fatalf("unexpected pattern len=%d [250]=%d [251]=%d", len(pattern), pattern[250], pattern[251])
	}

	// Zero-copy OwnedBytes from Rust.
	ob := lib.MakeOwnedGradient(1024)
	defer ob.Close()
	raw := ob.Bytes()
	if len(raw) != 1024 {
		t.Fatalf("OwnedBytes len = %d, want 1024", len(raw))
	}
	for i, b := range raw {
		if b != byte(i%251) {
			t.Fatalf("OwnedBytes[%d] = %d, want %d", i, b, byte(i%251))
		}
	}
	ob.Close()
	if ob.Bytes() != nil {
		t.Fatal("expected nil slice after OwnedBytes.Close()")
	}
}

func TestRecordsEnumsStringsAndTypedErrors(t *testing.T) {
	lib := openDemo(t)

	if got := lib.Greet("etch"); got != "hello, etch!" {
		t.Fatalf("Greet = %q", got)
	}

	note := "retained-gpu"
	in := Profile{
		Name:   "ray",
		Scores: []float64{10.5, 20.25, 30.75},
		Note:   &note,
		Bounds: Rect{
			Origin: Vec2{X: 1, Y: 2},
			Size:   Vec2{X: 300, Y: 400},
			Flags:  7,
		},
	}
	out := lib.EchoProfile(in)
	if !reflect.DeepEqual(out, in) {
		t.Fatalf("EchoProfile = %+v, want %+v", out, in)
	}

	inNoNote := in
	inNoNote.Note = nil
	outNoNote := lib.EchoProfile(inNoNote)
	if outNoNote.Note != nil {
		t.Fatalf("expected nil Note, got %v", *outNoNote.Note)
	}

	if got := lib.ShapeArea(ShapeEmpty{}); got != 0 {
		t.Fatalf("Empty area = %v", got)
	}
	if got := lib.ShapeArea(ShapeCircle{Value: 2}); math.Abs(got-4*math.Pi) > 1e-9 {
		t.Fatalf("Circle area = %v", got)
	}
	if got := lib.ShapeArea(ShapeBox{Width: 3, Height: 4}); got != 12 {
		t.Fatalf("Box area = %v", got)
	}

	if s := lib.MakeShape(1, 5, 0); !reflect.DeepEqual(s, ShapeCircle{Value: 5}) {
		t.Fatalf("MakeShape(1) = %#v", s)
	}
	if s := lib.MakeShape(2, 6, 7); !reflect.DeepEqual(s, ShapeBox{Width: 6, Height: 7}) {
		t.Fatalf("MakeShape(2) = %#v", s)
	}

	v, err := lib.SafeDiv(10, 4)
	if err != nil || v != 2.5 {
		t.Fatalf("SafeDiv(10,4) = (%v, %v)", v, err)
	}
	_, err = lib.SafeDiv(10, 0)
	var divZero MathErrorDivisionByZero
	if !errors.As(err, &divZero) {
		t.Fatalf("expected MathErrorDivisionByZero, got %T (%v)", err, err)
	}
	_, err = lib.SafeDiv(-3.5, 2)
	var neg MathErrorNegativeInput
	if !errors.As(err, &neg) || neg.Value != -3.5 {
		t.Fatalf("expected MathErrorNegativeInput{-3.5}, got %T (%v)", err, err)
	}
}

func TestOpaqueObjectConcurrencyAndClose(t *testing.T) {
	lib := openDemo(t)

	c1 := lib.NewCounter(10)
	defer c1.Close()
	c2 := lib.NewCounter(100)
	defer c2.Close()

	var wg sync.WaitGroup
	for range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for range 100 {
				c1.Add(1)
			}
		}()
	}
	wg.Wait()

	if got := c1.Get(); got != 810 {
		t.Fatalf("c1.Get() = %d, want 810", got)
	}
	if got := c1.MergeFrom(c2); got != 910 {
		t.Fatalf("c1.MergeFrom(c2) = %d, want 910", got)
	}

	// Async method on #[scarf(object)] clones Arc<Counter> safely.
	gotAsync, err := c1.AddAsync(context.Background(), 90, 5)
	if err != nil || gotAsync != 1000 {
		t.Fatalf("c1.AddAsync = (%d, %v), want (1000, nil)", gotAsync, err)
	}

	c2.Close()
	c2.Close() // idempotent

	// Recursive borrow on the same handle (c.MergeFrom(c)) must never deadlock.
	c3 := lib.NewCounter(5)
	if got := c3.MergeFrom(c3); got != 10 {
		t.Fatalf("c3.MergeFrom(c3) = %d, want 10", got)
	}
	c3.Close()

	// Closing a handle while an async method is awaiting must return immediately
	// and let the in-flight Rust Future finish on its cloned Arc<Counter>.
	c4 := lib.NewCounter(10)
	doneCh := make(chan int64, 1)
	go func() {
		v, err := c4.AddAsync(context.Background(), 32, 30)
		if err != nil {
			t.Errorf("c4.AddAsync: %v", err)
			return
		}
		doneCh <- v
	}()
	time.Sleep(5 * time.Millisecond)
	closeStart := time.Now()
	c4.Close()
	if elapsed := time.Since(closeStart); elapsed > 15*time.Millisecond {
		t.Fatalf("c4.Close() blocked during async await: %v", elapsed)
	}
	if got := <-doneCh; got != 42 {
		t.Fatalf("c4.AddAsync = %d, want 42", got)
	}
}

func TestSingleSlotCallbacksBorrowedOwnedAndLargeDrain(t *testing.T) {
	lib := openDemo(t)
	before := scarf.ActiveCallbackCount()

	// 1. Synchronous borrowed callback with early stop.
	l1 := &recordingListener{stopAfter: 3}
	done := lib.RunWithBorrowedCallback(10, l1)
	if done != 2 {
		t.Fatalf("RunWithBorrowedCallback done = %d, want 2", done)
	}
	if !reflect.DeepEqual(l1.steps, []uint32{1, 2, 3}) {
		t.Fatalf("steps = %v, want [1 2 3]", l1.steps)
	}

	// 2. Large callback response (> 256B stack buffer) exercises drain path ONCE without re-invoking.
	l2 := &recordingListener{expandFactor: 16}
	in := bytes.Repeat([]byte{0x12, 0x34, 0x56, 0x78}, 32) // 128B -> 2048B output
	got := lib.TransformViaCallback(in, l2)
	if len(got) != len(in)*16 {
		t.Fatalf("TransformViaCallback len = %d, want %d", len(got), len(in)*16)
	}
	if l2.blobCalls.Load() != 1 {
		t.Fatalf("TransformBlob called %d times, want exactly 1", l2.blobCalls.Load())
	}
	if got[0] != (0x12 ^ 0xff) {
		t.Fatalf("got[0] = 0x%x", got[0])
	}

	// 3. Owned Box<dyn ProgressListener> moved onto a Rust OS worker thread + auto-drop cleanup.
	l3 := &recordingListener{}
	workerDone := lib.RunOnWorkerThread(25, l3)
	if workerDone != 25 || len(l3.steps) != 25 {
		t.Fatalf("RunOnWorkerThread done=%d len=%d, want 25", workerDone, len(l3.steps))
	}

	if after := scarf.ActiveCallbackCount(); after != before {
		t.Fatalf("callback table leaked: before=%d after=%d", before, after)
	}
}

type mapResolver struct {
	vals map[string]string
}

func (r mapResolver) Resolve(key string) (string, error) {
	if key == "zero" {
		return "", MathErrorDivisionByZero{}
	}
	if key == "neg" {
		return "", MathErrorNegativeInput{Value: -9}
	}
	v, ok := r.vals[key]
	if !ok {
		return "", errors.New("unexpected untyped error")
	}
	return v, nil
}

func (r mapResolver) Validate(key string) error {
	if key == "" {
		return errors.New("empty key")
	}
	return nil
}

func TestCallbackResultReturns(t *testing.T) {
	lib := openDemo(t)
	r := mapResolver{vals: map[string]string{"ok": "value-1"}}

	got, err := lib.ResolveKey("ok", r)
	if err != nil || got != "value-1" {
		t.Fatalf("ResolveKey(ok) = (%q, %v)", got, err)
	}

	_, err = lib.ResolveKey("zero", r)
	var divZero MathErrorDivisionByZero
	if !errors.As(err, &divZero) {
		t.Fatalf("expected MathErrorDivisionByZero, got %T (%v)", err, err)
	}

	_, err = lib.ResolveKey("neg", r)
	var neg MathErrorNegativeInput
	if !errors.As(err, &neg) || neg.Value != -9 {
		t.Fatalf("expected MathErrorNegativeInput{-9}, got %T (%v)", err, err)
	}

	if err := lib.ValidateKey("non-empty", r); err != nil {
		t.Fatalf("ValidateKey(non-empty): %v", err)
	}
	if err := lib.ValidateKey("", r); err == nil || err.Error() != "empty key" {
		t.Fatalf("ValidateKey(\"\") = %v, want \"empty key\"", err)
	}
}

func TestAsyncCompletionCancellationOwnedBytesAndPanic(t *testing.T) {
	lib := openDemo(t)
	before := scarf.ActiveCallbackCount()

	// 1. Normal async completion.
	sum, err := lib.ComputeAsync(context.Background(), 10, 1)
	if err != nil || sum != 55 {
		t.Fatalf("ComputeAsync = (%d, %v), want (55, nil)", sum, err)
	}

	// 2. Native Future drop cancellation via context.Context timeout.
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()
	_, err = lib.ComputeAsync(ctx, 500, 10)
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected DeadlineExceeded, got %v", err)
	}
	if active := lib.ActiveAsyncFutures(); active != 0 {
		t.Fatalf("expected Rust Future to drop on cancel, active=%d", active)
	}

	// 3. Async returning zero-copy OwnedBytes.
	ob, err := lib.ComputeAsyncOwnedBytes(context.Background(), 512, 2)
	if err != nil {
		t.Fatalf("ComputeAsyncOwnedBytes: %v", err)
	}
	if ob.Len() != 512 || ob.Bytes()[10] != 10 {
		t.Fatalf("unexpected async OwnedBytes len=%d", ob.Len())
	}
	ob.Close()

	// 4. Mid-flight cancel drops Future before OwnedBytes allocation.
	ctx2, cancel2 := context.WithTimeout(context.Background(), 5*time.Millisecond)
	defer cancel2()
	_, err = lib.ComputeAsyncOwnedBytes(ctx2, 4096, 30)
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected DeadlineExceeded on OwnedBytes cancel, got %v", err)
	}
	if active := lib.ActiveAsyncFutures(); active != 0 {
		t.Fatalf("expected OwnedBytes Future to drop on cancel, active=%d", active)
	}

	// 5. Async combined with owned Box<dyn ProgressListener>, including mid-flight cancel drop.
	l := &recordingListener{}
	done, err := lib.AsyncWithListener(context.Background(), 12, 0, l)
	if err != nil || done != 12 || len(l.steps) != 12 {
		t.Fatalf("AsyncWithListener = (%d, %v, steps=%d)", done, err, len(l.steps))
	}
	ctx3, cancel3 := context.WithTimeout(context.Background(), 15*time.Millisecond)
	defer cancel3()
	_, err = lib.AsyncWithListener(ctx3, 500, 10, &recordingListener{})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected DeadlineExceeded on AsyncWithListener cancel, got %v", err)
	}

	// 6. Panic inside Rust async fn returns *scarf.PanicError cleanly.
	_, err = lib.AsyncPanic(context.Background(), "worker-crash")
	var pe *scarf.PanicError
	if !errors.As(err, &pe) || pe.Message != "async boom: worker-crash" {
		t.Fatalf("expected PanicError(\"async boom: worker-crash\"), got %T (%v)", err, err)
	}

	// Dropping Futures cleans up wake handles and captured callbacks synchronously.
	if after := scarf.ActiveCallbackCount(); after != before {
		t.Fatalf("async/callback table leaked: before=%d after=%d", before, after)
	}
	if active := lib.ActiveAsyncFutures(); active != 0 {
		t.Fatalf("active async futures leaked: %d", active)
	}
}

func TestPanicCaughtCleanly(t *testing.T) {
	lib := openDemo(t)

	_, err := lib.TriggerPanic("safe-boundary")
	var pe *scarf.PanicError
	if !errors.As(err, &pe) {
		t.Fatalf("expected *scarf.PanicError, got %T (%v)", err, err)
	}
	if pe.Message != "intentional panic: safe-boundary" {
		t.Fatalf("panic message = %q", pe.Message)
	}
}

type panickingListener struct {
	msg string
}

func (p panickingListener) OnStep(uint32, string) bool {
	if p.msg != "" {
		panic(p.msg)
	}
	panic("go callback exploded")
}
func (panickingListener) TransformBlob([]byte) []byte { panic("blob exploded") }

func TestGoCallbackPanicRoundTripAndConcurrencyStress(t *testing.T) {
	lib := openDemo(t)
	before := scarf.ActiveCallbackCount()

	// Both short (stack buffer) and long (>256B drain path) Go callback panics
	// propagate back cleanly as *scarf.PanicError with preserved status and message.
	for _, msg := range []string{"go callback exploded", string(bytes.Repeat([]byte("X"), 512))} {
		var caught *scarf.PanicError
		func() {
			defer func() {
				if rec := recover(); rec != nil {
					caught, _ = rec.(*scarf.PanicError)
				}
			}()
			_ = lib.RunWithBorrowedCallback(3, panickingListener{msg: msg})
		}()
		if caught == nil {
			t.Fatalf("expected *scarf.PanicError for msg len %d", len(msg))
		}
		if !bytes.Contains([]byte(caught.Message), []byte(msg)) {
			t.Fatalf("panic message did not preserve payload (len %d): %q", len(msg), caught.Message)
		}
	}

	// Concurrent mixed workload across goroutines & Rust worker threads.
	c := lib.NewCounter(0)
	defer c.Close()
	var wg sync.WaitGroup
	for g := range 12 {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			l := &recordingListener{expandFactor: 8}
			if done := lib.RunOnWorkerThread(5, l); done != 5 {
				t.Errorf("goroutine %d worker done=%d", id, done)
			}
			sum, err := lib.ComputeAsync(context.Background(), 20, 0)
			if err != nil || sum != 210 {
				t.Errorf("goroutine %d ComputeAsync=(%d, %v)", id, sum, err)
			}
			blob := lib.TransformViaCallback(bytes.Repeat([]byte{byte(id)}, 64), l)
			if len(blob) != 512 {
				t.Errorf("goroutine %d blob len=%d", id, len(blob))
			}
			c.Add(1)
		}(g)
	}
	wg.Wait()
	if got := c.Get(); got != 12 {
		t.Fatalf("counter = %d, want 12", got)
	}
	if after := scarf.ActiveCallbackCount(); after != before {
		t.Fatalf("callback leak after stress: before=%d after=%d", before, after)
	}
}

func TestSchemaHashMismatchRejected(t *testing.T) {
	_, err := scarf.Open(
		scarf.LoadOptions{Path: demoLibPath(t)},
		DefaultModuleName,
		ExpectedProtocolVersion,
		ExpectedSchemaHash^1,
	)
	if err == nil {
		t.Fatal("expected schema hash mismatch error")
	}
}

func TestLoadFromEmbeddedCacheAndSHA256(t *testing.T) {
	raw, err := os.ReadFile(demoLibPath(t))
	if err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256(raw)
	hexSum := hex.EncodeToString(sum[:])

	// Use a best-effort cleanup temp dir instead of t.TempDir() because loaded
	// native libraries stay resident for process lifetime, so Windows keeps the
	// extracted DLL file locked until the test binary exits.
	cacheDir, err := os.MkdirTemp("", "scarf-embedded-test-*")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(cacheDir) })

	lib, err := Open(
		scarf.WithEmbedded(raw),
		scarf.WithCacheDir(cacheDir),
		scarf.WithSHA256(hexSum),
	)
	if err != nil {
		t.Fatalf("Open(Embedded+SHA256): %v", err)
	}
	defer func() { _ = lib.Close() }()
	if got := lib.AddF64(2, 3); got != 5 {
		t.Fatalf("AddF64 = %v, want 5", got)
	}

	// Wrong SHA256 must fail before dlopen.
	_, err = Open(
		scarf.WithPath(demoLibPath(t)),
		scarf.WithSHA256("0000000000000000000000000000000000000000000000000000000000000000"),
	)
	if err == nil {
		t.Fatal("expected SHA256 mismatch error")
	}
}

func TestPackageLevelDefaultAPI(t *testing.T) {
	SetDefaultOptions(scarf.WithPath(demoLibPath(t)))

	if got := AddF64(19.5, 22.5); got != 42 {
		t.Fatalf("AddF64 = %v, want 42", got)
	}
	c := NewCounter(10)
	defer c.Close()
	if got := c.Add(5); got != 15 {
		t.Fatalf("Counter.Add = %d, want 15", got)
	}
	v, err := SafeDiv(9, 2)
	if err != nil || v != 4.5 {
		t.Fatalf("SafeDiv = (%v, %v), want (4.5, nil)", v, err)
	}
	sum, err := ComputeAsync(context.Background(), 5, 0)
	if err != nil || sum != 15 {
		t.Fatalf("ComputeAsync = (%d, %v), want (15, nil)", sum, err)
	}
}

func TestLibraryCloseDefersUnloadUntilHandlesReleased(t *testing.T) {
	lib, err := Open(scarf.WithPath(demoLibPath(t)))
	if err != nil {
		t.Fatalf("Open: %v", err)
	}
	c := lib.NewCounter(7)
	ob := lib.MakeOwnedGradient(128)

	// Closing the library before objects/OwnedBytes must not unmap the shared
	// library prematurely or crash when those resources are later used/closed.
	if err := lib.Close(); err != nil {
		t.Fatalf("lib.Close(): %v", err)
	}
	if err := lib.Close(); err != nil {
		t.Fatalf("second lib.Close(): %v", err)
	}
	if got := c.Add(5); got != 12 {
		t.Fatalf("c.Add after lib.Close = %d, want 12", got)
	}
	if len(ob.Bytes()) != 128 || ob.Bytes()[10] != 10 {
		t.Fatalf("OwnedBytes corrupted after lib.Close")
	}
	c.Close()
	ob.Close()
}

func BenchmarkDemoAddF64ZeroAlloc(b *testing.B) {
	lib := openDemo(b)
	b.ReportAllocs()
	b.ResetTimer()
	var sink float64
	for range b.N {
		sink += lib.AddF64(1.25, 2.75)
	}
	_ = sink
}

func BenchmarkDemoSumPodZeroAlloc(b *testing.B) {
	lib := openDemo(b)
	pts := make([]Vec2, 256)
	for i := range pts {
		pts[i] = Vec2{X: float32(i), Y: float32(i + 1)}
	}
	b.ReportAllocs()
	b.ResetTimer()
	var sink float64
	for range b.N {
		sink += lib.SumPod(pts)
	}
	_ = sink
}

func BenchmarkDemoBorrowedCallback(b *testing.B) {
	lib := openDemo(b)
	l := &recordingListener{}
	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		l.steps = l.steps[:0]
		l.labels = l.labels[:0]
		_ = lib.RunWithBorrowedCallback(1, l)
	}
}
