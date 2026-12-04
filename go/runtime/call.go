package runtime

import (
	"sync"

	"github.com/ebitengine/purego"
)

const maxSyscallArgs = 32

// CallFrame is a pooled per-call scratch structure that avoids variadic slice
// heap allocations under purego.SyscallN's //go:uintptrescapes semantics.
type CallFrame struct {
	Args   [maxSyscallArgs]uintptr
	Ret    uintptr
	OutBuf RbBuf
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
	f.OutBuf = RbBuf{}
	f.Wire.Reset()
	return f
}

func ReleaseFrame(f *CallFrame) {
	// Avoid retaining excessively large wire scratch buffers in the pool.
	if cap(f.Wire.buf) > 64*1024 {
		f.Wire.buf = nil
	}
	framePool.Put(f)
}

func Call(fn uintptr, args []uintptr) uintptr {
	r1, _, _ := purego.SyscallN(fn, args...)
	return r1
}

func BoolToUintptr(b bool) uintptr {
	if b {
		return 1
	}
	return 0
}
