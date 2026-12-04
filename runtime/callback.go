package runtime

import (
	"fmt"
	"math"
	"structs"
	"sync"
	"sync/atomic"
	"unsafe"
)

//go:generate go run github.com/ekesti/c0/cmd/c0

//c0:callback conv=c target=dispatchTrampoline
type scarfTrampolineCB func(cbID, methodID, reqPtr, reqLen, outPtr, outCap, outMetaPtr uintptr) uintptr //nolint:unused // read by c0 codegen

const (
	cbStatusOK      uintptr = 0
	cbStatusErr     uintptr = 1
	cbStatusPanic   uintptr = 2
	cbStatusNeedBuf uintptr = 3

	cbMethodDrop  uintptr = math.MaxUint
	cbMethodDrain uintptr = math.MaxUint - 1
	cbMethodWake  uintptr = math.MaxUint - 2
)

type cbOutMeta struct {
	_          structs.HostLayout
	len        uintptr
	drainToken uintptr
}

type drainEntry struct {
	status uintptr
	data   []byte
}

// CallbackHandler handles synchronous or multi-threaded method invocations from Rust.
type CallbackHandler func(methodID uintptr, req []byte, resp *WireWriter) error

var (
	cbIDGen    atomic.Uint64
	drainIDGen atomic.Uintptr
	cbHandlers sync.Map // uint64 -> CallbackHandler
	wakeChans  sync.Map // uint64 -> chan struct{}
	drainBufs  sync.Map // uintptr -> drainEntry
)

// GlobalTrampolineAddr returns the single process-wide C callback address
// shared across all scarf libraries, callbacks, and Rust Future wakers.
func GlobalTrampolineAddr() uintptr {
	return scarfTrampolineCBAddr()
}

func RegisterCallback(handler CallbackHandler) uint64 {
	id := cbIDGen.Add(1)
	cbHandlers.Store(id, handler)
	return id
}

func UnregisterCallback(id uint64) {
	if id != 0 {
		cbHandlers.Delete(id)
	}
}

func registerWakeChan(ch chan struct{}) uint64 {
	id := cbIDGen.Add(1)
	wakeChans.Store(id, ch)
	return id
}

func unregisterWakeChan(id uint64) {
	if id != 0 {
		wakeChans.Delete(id)
	}
}

// ActiveCallbackCount returns the current number of live registered callbacks
// and future wake handles.
func ActiveCallbackCount() int {
	n := 0
	count := func(_, _ any) bool {
		n++
		return true
	}
	cbHandlers.Range(count)
	wakeChans.Range(count)
	return n
}

func dispatchTrampoline(cbID, methodID, reqPtr, reqLen, outPtr, outCap, outMetaPtr uintptr) (retStatus uintptr) {
	switch methodID {
	case cbMethodDrop:
		cbHandlers.Delete(uint64(cbID))
		return cbStatusOK

	case cbMethodDrain:
		v, ok := drainBufs.LoadAndDelete(cbID)
		if !ok {
			return cbStatusErr
		}
		entry := v.(drainEntry)
		n := min(len(entry.data), int(outCap))
		if n > 0 && outPtr != 0 {
			copy(unsafe.Slice((*byte)(foreignPtr(outPtr)), n), entry.data[:n])
		}
		if outMetaPtr != 0 {
			(*cbOutMeta)(foreignPtr(outMetaPtr)).len = uintptr(n)
		}
		return entry.status

	case cbMethodWake:
		if v, ok := wakeChans.Load(uint64(cbID)); ok {
			select {
			case v.(chan struct{}) <- struct{}{}:
			default:
			}
		}
		return cbStatusOK
	}

	writeOut := func(status uintptr, data []byte) uintptr {
		if outMetaPtr == 0 {
			return status
		}
		meta := (*cbOutMeta)(foreignPtr(outMetaPtr))
		if len(data) <= int(outCap) {
			if len(data) > 0 && outPtr != 0 {
				copy(unsafe.Slice((*byte)(foreignPtr(outPtr)), len(data)), data)
			}
			meta.len = uintptr(len(data))
			return status
		}
		stashed := make([]byte, len(data))
		copy(stashed, data)
		tok := drainIDGen.Add(1)
		drainBufs.Store(tok, drainEntry{status: status, data: stashed})
		meta.len = uintptr(len(stashed))
		meta.drainToken = tok
		return cbStatusNeedBuf
	}

	defer func() {
		if rec := recover(); rec != nil {
			retStatus = writeOut(cbStatusPanic, []byte(fmt.Sprint(rec)))
		}
	}()

	v, ok := cbHandlers.Load(uint64(cbID))
	if !ok {
		return writeOut(cbStatusErr, []byte("scarf: callback handle not found"))
	}

	var req []byte
	if reqPtr != 0 && reqLen > 0 {
		req = unsafe.Slice((*byte)(foreignPtr(reqPtr)), reqLen)
	}

	var resp WireWriter
	if err := v.(CallbackHandler)(methodID, req, &resp); err != nil {
		return writeOut(cbStatusErr, []byte(err.Error()))
	}
	return writeOut(cbStatusOK, resp.Bytes())
}
