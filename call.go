package scarf

import (
	"sync"
	"unsafe"
)

const maxSyscallArgs = 32

var (
	neverEscape bool
	escapeSink  unsafe.Pointer //nolint:unused // forces escape analysis in Ptr
)

// Ptr converts a Go pointer to uintptr while telling Go's escape analysis that
// the pointee escapes, preventing goroutine stack growth from relocating it
// before an FFI call reads the uintptr from CallFrame.Args.
func Ptr(p unsafe.Pointer) uintptr {
	if neverEscape {
		escapeSink = p
	}
	return uintptr(p)
}

// CallFrame is a pooled per-call scratch structure holding FFI arguments,
// scalar return slot, output buffer descriptor, and wire encoder buffer.
type CallFrame struct {
	Args   [maxSyscallArgs]uintptr
	Ret    uintptr
	OutBuf Buf
	Wire   WireWriter
}

var framePool = sync.Pool{
	New: func() any {
		return &CallFrame{}
	},
}

func AcquireFrame() *CallFrame {
	f := framePool.Get().(*CallFrame)
	f.Ret = 0
	f.OutBuf = Buf{}
	f.Wire.Reset()
	return f
}

func ReleaseFrame(f *CallFrame) {
	if cap(f.Wire.buf) > 64*1024 {
		f.Wire.buf = nil
	}
	framePool.Put(f)
}

func BoolToUintptr(b bool) uintptr {
	if b {
		return 1
	}
	return 0
}
