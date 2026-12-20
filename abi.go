package scarf

import (
	"errors"
	"fmt"
	"structs"
	"unsafe"
)

const (
	StatusOK      uintptr = 0
	StatusErr     uintptr = 1
	StatusPanic   uintptr = 2
	StatusPending uintptr = 3
	StatusDone    uintptr = 4
)

var (
	ErrClosedHandle  = errors.New("scarf: object handle is closed")
	ErrClosedLibrary = errors.New("scarf: library is closed")
	ErrUnexpectedEOF = errors.New("scarf: unexpected end of wire buffer")
)

type RustError struct {
	Message string
}

func (e *RustError) Error() string { return e.Message }

type PanicError struct {
	Message string
}

func (e *PanicError) Error() string { return "scarf panic: " + e.Message }

func UnexpectedStatusError(status uintptr) error {
	return fmt.Errorf("scarf: unexpected FFI status %d", status)
}

// foreignPtr converts a non-Go address (Rust heap or static rodata) to unsafe.Pointer.
// Callers must never pass a Go-managed heap/stack address to this helper.
func foreignPtr(addr uintptr) unsafe.Pointer {
	return *(*unsafe.Pointer)(unsafe.Pointer(&addr))
}

// Buf matches Rust's `#[repr(C)] pub struct ScarfBuf`.
type Buf struct {
	_   structs.HostLayout
	Ptr uintptr
	Len uintptr
	Cap uintptr
}

func (b Buf) Bytes() []byte {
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

// VerifyPodLayout verifies a Go struct's compile-time size, alignment, and
// field offsets against the Rust compiler's layout reported by __scarf_pod_layout.
func VerifyPodLayout(
	got PodLayout,
	wantName string,
	goSize, goAlign uintptr,
	fields []ExpectedFieldOffset,
) error {
	if got.Name != wantName {
		return fmt.Errorf("pod layout name = %q, want %q", got.Name, wantName)
	}
	if got.Size != goSize {
		return fmt.Errorf("pod %s size mismatch: rust=%d go=%d", wantName, got.Size, goSize)
	}
	if got.Align != goAlign {
		return fmt.Errorf("pod %s align mismatch: rust=%d go=%d", wantName, got.Align, goAlign)
	}
	if len(got.Fields) != len(fields) {
		return fmt.Errorf("pod %s field count mismatch: rust=%d go=%d", wantName, len(got.Fields), len(fields))
	}
	for i, want := range fields {
		f := got.Fields[i]
		if f.Name != want.Name {
			return fmt.Errorf("pod %s field[%d] name mismatch: rust=%q go=%q", wantName, i, f.Name, want.Name)
		}
		if f.Offset != want.Offset {
			return fmt.Errorf("pod %s.%s offset mismatch: rust=%d go=%d", wantName, want.Name, f.Offset, want.Offset)
		}
	}
	return nil
}
