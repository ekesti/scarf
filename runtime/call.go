package runtime

import (
	"sync"
	"unsafe"

	"github.com/ebitengine/purego"
	"github.com/ekesti/c0/rt"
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

// Call invokes fn with args on a stack-allocated c0/rt frame (fast path for
// non-reentrant calls that cannot synchronously call back into Go).
func Call(fn uintptr, args []uintptr) uintptr {
	switch len(args) {
	case 0:
		return rt.GP0(fn)
	case 1:
		return rt.GP1(fn, args[0])
	case 2:
		return rt.GP2(fn, args[0], args[1])
	case 3:
		return rt.GP3(fn, args[0], args[1], args[2])
	case 4:
		return rt.GP4(fn, args[0], args[1], args[2], args[3])
	case 5:
		return rt.GP5(fn, args[0], args[1], args[2], args[3], args[4])
	case 6:
		return rt.GP6(fn, args[0], args[1], args[2], args[3], args[4], args[5])
	case 7:
		return rt.GP7(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6])
	case 8:
		return rt.GP8(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7])
	case 9:
		return rt.GP9(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7], args[8])
	case 10:
		return rt.GP10(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7], args[8], args[9])
	default:
		r1, _, _ := purego.SyscallN(fn, args...)
		return r1
	}
}

// CallReenter invokes fn with args on a pooled heap c0/rt frame, safe when Rust
// synchronously invokes a Go callback and grows the goroutine stack.
func CallReenter(fn uintptr, args []uintptr) uintptr {
	switch len(args) {
	case 0:
		return rt.ReenterGP0(fn)
	case 1:
		return rt.ReenterGP1(fn, args[0])
	case 2:
		return rt.ReenterGP2(fn, args[0], args[1])
	case 3:
		return rt.ReenterGP3(fn, args[0], args[1], args[2])
	case 4:
		return rt.ReenterGP4(fn, args[0], args[1], args[2], args[3])
	case 5:
		return rt.ReenterGP5(fn, args[0], args[1], args[2], args[3], args[4])
	case 6:
		return rt.ReenterGP6(fn, args[0], args[1], args[2], args[3], args[4], args[5])
	case 7:
		return rt.ReenterGP7(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6])
	case 8:
		return rt.ReenterGP8(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7])
	case 9:
		return rt.ReenterGP9(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7], args[8])
	case 10:
		return rt.ReenterGP10(fn, args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7], args[8], args[9])
	default:
		r1, _, _ := purego.SyscallN(fn, args...)
		return r1
	}
}

func BoolToUintptr(b bool) uintptr {
	if b {
		return 1
	}
	return 0
}
