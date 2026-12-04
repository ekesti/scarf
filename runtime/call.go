package runtime

import (
	"sync"
	"unsafe"

	"github.com/ebitengine/purego"
)

var (
	neverEscape bool
	escapeSink  unsafe.Pointer //nolint:unused // forces escape analysis in Ptr
)

// Ptr converts a Go pointer to uintptr while telling Go's escape analysis that
// the pointee escapes, preventing goroutine stack growth from relocating it
// before purego.SyscallN reads the uintptr from CallFrame.Args.
func Ptr(p unsafe.Pointer) uintptr {
	if neverEscape {
		escapeSink = p
	}
	return uintptr(p)
}

const maxSyscallArgs = 32

// CallFrame is a pooled per-call scratch structure that avoids variadic slice
// heap allocations under purego.SyscallN's //go:uintptrescapes semantics.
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

func Call(fn uintptr, args []uintptr) uintptr {
	r1, _, _ := purego.SyscallN(fn, args...)
	return r1
}

func call1(fn, a0 uintptr) uintptr {
	f := AcquireFrame()
	f.Args[0] = a0
	r := Call(fn, f.Args[:1])
	ReleaseFrame(f)
	return r
}

func call3(fn, a0, a1, a2 uintptr) uintptr {
	f := AcquireFrame()
	f.Args[0] = a0
	f.Args[1] = a1
	f.Args[2] = a2
	r := Call(fn, f.Args[:3])
	ReleaseFrame(f)
	return r
}

func BoolToUintptr(b bool) uintptr {
	if b {
		return 1
	}
	return 0
}
