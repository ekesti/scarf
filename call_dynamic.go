//go:build !linux || !scarf_static

package scarf

import (
	"github.com/ebitengine/purego"
	"github.com/ekesti/c0/rt"
)

// GlobalTrampolineAddr returns the single process-wide C callback address
// shared across all scarf libraries, callbacks, and Rust Future wakers.
func GlobalTrampolineAddr() uintptr {
	return scarfTrampolineCBAddr()
}

func trampolineAddrForLib(_ uintptr) uintptr {
	return GlobalTrampolineAddr()
}

func tryOpenEmbeddedInMemory(_ []byte, _ string) (uintptr, string, bool, error) {
	return 0, "", false, nil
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

func call1(fn, a0 uintptr) uintptr                { return rt.GP1(fn, a0) }
func call2(fn, a0, a1 uintptr) uintptr            { return rt.GP2(fn, a0, a1) }
func call3(fn, a0, a1, a2 uintptr) uintptr        { return rt.GP3(fn, a0, a1, a2) }
func callReenter1(fn, a0 uintptr) uintptr         { return rt.ReenterGP1(fn, a0) }
func callReenter3(fn, a0, a1, a2 uintptr) uintptr { return rt.ReenterGP3(fn, a0, a1, a2) }
