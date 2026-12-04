package runtime

import (
	"errors"
	"fmt"
	"structs"
	"testing"
	"unsafe"
)

const (
	StatusOK    uintptr = 0
	StatusErr   uintptr = 1
	StatusPanic uintptr = 2
)

var (
	ErrClosedHandle  = errors.New("rustbridge: object handle is closed")
	ErrUnexpectedEOF = errors.New("rustbridge: unexpected end of wire buffer")
)

type RustError struct {
	Message string
}

func (e *RustError) Error() string { return e.Message }

type PanicError struct {
	Message string
}

func (e *PanicError) Error() string { return "rustbridge panic: " + e.Message }

func UnexpectedStatusError(status uintptr) error {
	return fmt.Errorf("rustbridge: unexpected FFI status %d", status)
}

// foreignPtr converts a non-Go address (Rust heap or static rodata) to unsafe.Pointer.
// Callers must never pass a Go-managed heap/stack address to this helper.
func foreignPtr(addr uintptr) unsafe.Pointer {
	return *(*unsafe.Pointer)(unsafe.Pointer(&addr))
}

// RbBuf matches Rust's `#[repr(C)] pub struct RbBuf`.
type RbBuf struct {
	_   structs.HostLayout
	Ptr uintptr
	Len uintptr
	Cap uintptr
}

func (b RbBuf) Bytes() []byte {
	if b.Ptr == 0 || b.Len == 0 {
		return nil
	}
	return unsafe.Slice((*byte)(foreignPtr(b.Ptr)), b.Len)
}

// ABIInfo matches Rust's `#[repr(C)] pub struct AbiInfo`.
type ABIInfo struct {
	_               structs.HostLayout
	ProtocolVersion uint32
	PodCount        uint32
	SchemaHash      uint64
}

type rawPodFieldLayout struct {
	_       structs.HostLayout
	namePtr uintptr
	nameLen uintptr
	offset  uintptr
}

type rawPodLayout struct {
	_         structs.HostLayout
	namePtr   uintptr
	nameLen   uintptr
	size      uintptr
	align     uintptr
	fieldsPtr uintptr
	fieldsLen uintptr
}

type PodFieldLayout struct {
	Name   string
	Offset uintptr
}

type PodLayout struct {
	Name   string
	Size   uintptr
	Align  uintptr
	Fields []PodFieldLayout
}

type ExpectedFieldOffset struct {
	Name   string
	Offset uintptr
}

// AssertPodLayout verifies a Go struct's compile-time size, alignment, and field offsets
// against the Rust compiler's actual layout reported by __rb_pod_layout.
func AssertPodLayout(
	t testing.TB,
	got PodLayout,
	wantName string,
	goSize, goAlign uintptr,
	fields []ExpectedFieldOffset,
) {
	t.Helper()
	if got.Name != wantName {
		t.Fatalf("pod layout name = %q, want %q", got.Name, wantName)
	}
	if got.Size != goSize {
		t.Fatalf("pod %s size mismatch: rust=%d go=%d", wantName, got.Size, goSize)
	}
	if got.Align != goAlign {
		t.Fatalf("pod %s align mismatch: rust=%d go=%d", wantName, got.Align, goAlign)
	}
	if len(got.Fields) != len(fields) {
		t.Fatalf("pod %s field count mismatch: rust=%d go=%d", wantName, len(got.Fields), len(fields))
	}
	for i, want := range fields {
		f := got.Fields[i]
		if f.Name != want.Name {
			t.Fatalf("pod %s field[%d] name mismatch: rust=%q go=%q", wantName, i, f.Name, want.Name)
		}
		if f.Offset != want.Offset {
			t.Fatalf("pod %s.%s offset mismatch: rust=%d go=%d", wantName, want.Name, f.Offset, want.Offset)
		}
	}
}
