package runtime

import (
	"fmt"
	"math"
	"structs"
	"sync"
	"sync/atomic"
	"unsafe"

	"github.com/ebitengine/purego"
)

const (
	cbStatusOK      uintptr = 0
	cbStatusErr     uintptr = 1
	cbStatusPanic   uintptr = 2
	cbStatusNeedBuf uintptr = 3

	cbMethodDrop       uintptr = math.MaxUint
	cbMethodDrain      uintptr = math.MaxUint - 1
	cbMethodAsyncOK    uintptr = math.MaxUint - 2
	cbMethodAsyncErr   uintptr = math.MaxUint - 3
	cbMethodAsyncPanic uintptr = math.MaxUint - 4
)

type cbOutMeta struct {
	_          structs.HostLayout
	len        uintptr
	drainToken uintptr
}

// CallbackHandler handles synchronous or multi-threaded method invocations from Rust.
type CallbackHandler func(methodID uintptr, req []byte, resp *WireWriter) error

// AsyncResult carries the outcome of an #[rb_export(async)] invocation back to Go.
type AsyncResult struct {
	Status  uintptr
	Payload []byte
}

// AsyncWaiter bridges a background Rust worker completion to a Go channel with
// leak-free cancellation support.
type AsyncWaiter struct {
	mu        sync.Mutex
	ch        chan AsyncResult
	abandoned bool
	done      bool
	onAbandon func(status uintptr, payload []byte)
}

func (w *AsyncWaiter) C() <-chan AsyncResult { return w.ch }

// Abandon marks the caller as no longer waiting (e.g. context canceled).
// If the Rust result already arrived in the channel, onAbandon runs immediately;
// otherwise it runs on the Rust completion callback when the worker finishes.
func (w *AsyncWaiter) Abandon() {
	w.mu.Lock()
	if w.abandoned {
		w.mu.Unlock()
		return
	}
	w.abandoned = true
	alreadyDone := w.done
	w.mu.Unlock()

	if alreadyDone {
		select {
		case res := <-w.ch:
			if w.onAbandon != nil {
				w.onAbandon(res.Status, res.Payload)
			}
		default:
		}
	}
}

func (w *AsyncWaiter) complete(status uintptr, payload []byte) {
	w.mu.Lock()
	if w.done {
		w.mu.Unlock()
		return
	}
	w.done = true
	abandoned := w.abandoned
	w.mu.Unlock()

	if abandoned {
		if w.onAbandon != nil {
			w.onAbandon(status, payload)
		}
		return
	}
	w.ch <- AsyncResult{Status: status, Payload: payload}
}

type cbEntry struct {
	handler CallbackHandler
	async   *AsyncWaiter
}

var (
	trampolineOnce sync.Once
	trampolineAddr uintptr

	cbIDGen    atomic.Uint64
	drainIDGen atomic.Uintptr
	cbEntries  sync.Map // uint64 -> *cbEntry
	drainBufs  sync.Map // uintptr -> []byte
)

// GlobalTrampolineAddr returns the single process-wide purego.NewCallback address
// shared across all rustbridge libraries, callbacks, and async tasks.
func GlobalTrampolineAddr() uintptr {
	trampolineOnce.Do(func() {
		trampolineAddr = purego.NewCallback(dispatchTrampoline)
	})
	return trampolineAddr
}

func RegisterCallback(handler CallbackHandler) uint64 {
	id := cbIDGen.Add(1)
	cbEntries.Store(id, &cbEntry{handler: handler})
	return id
}

func UnregisterCallback(id uint64) {
	if id != 0 {
		cbEntries.Delete(id)
	}
}

func RegisterAsyncWaiter(onAbandon func(status uintptr, payload []byte)) (uint64, *AsyncWaiter) {
	w := &AsyncWaiter{
		ch:        make(chan AsyncResult, 1),
		onAbandon: onAbandon,
	}
	id := cbIDGen.Add(1)
	cbEntries.Store(id, &cbEntry{async: w})
	return id, w
}

// ActiveCallbackCount returns the current number of live registered callbacks
// and async waiters (useful for leak verification in tests).
func ActiveCallbackCount() int {
	n := 0
	cbEntries.Range(func(_, _ any) bool {
		n++
		return true
	})
	return n
}

func dispatchTrampoline(cbID, methodID, reqPtr, reqLen, outPtr, outCap, outMetaPtr uintptr) (retStatus uintptr) {
	if methodID == cbMethodDrop {
		cbEntries.Delete(uint64(cbID))
		return cbStatusOK
	}

	if methodID == cbMethodDrain {
		v, ok := drainBufs.LoadAndDelete(cbID)
		if !ok {
			return cbStatusErr
		}
		data := v.([]byte)
		n := min(len(data), int(outCap))
		if n > 0 && outPtr != 0 {
			dst := unsafe.Slice((*byte)(foreignPtr(outPtr)), n)
			copy(dst, data[:n])
		}
		if outMetaPtr != 0 {
			meta := (*cbOutMeta)(foreignPtr(outMetaPtr))
			meta.len = uintptr(n)
		}
		return cbStatusOK
	}

	if methodID == cbMethodAsyncOK || methodID == cbMethodAsyncErr || methodID == cbMethodAsyncPanic {
		v, ok := cbEntries.LoadAndDelete(uint64(cbID))
		if !ok {
			return cbStatusOK
		}
		entry := v.(*cbEntry)
		if entry.async == nil {
			return cbStatusErr
		}
		var payload []byte
		if reqPtr != 0 && reqLen > 0 {
			src := unsafe.Slice((*byte)(foreignPtr(reqPtr)), reqLen)
			payload = make([]byte, len(src))
			copy(payload, src)
		}
		st := StatusOK
		switch methodID {
		case cbMethodAsyncErr:
			st = StatusErr
		case cbMethodAsyncPanic:
			st = StatusPanic
		}
		entry.async.complete(st, payload)
		return cbStatusOK
	}

	writeOut := func(status uintptr, data []byte) uintptr {
		if outMetaPtr == 0 {
			return status
		}
		meta := (*cbOutMeta)(foreignPtr(outMetaPtr))
		if len(data) <= int(outCap) {
			if len(data) > 0 && outPtr != 0 {
				dst := unsafe.Slice((*byte)(foreignPtr(outPtr)), len(data))
				copy(dst, data)
			}
			meta.len = uintptr(len(data))
			return status
		}
		// Copy response bytes to heap stash so Rust drains without re-invoking callback.
		stashed := make([]byte, len(data))
		copy(stashed, data)
		tok := drainIDGen.Add(1)
		drainBufs.Store(tok, stashed)
		meta.len = uintptr(len(stashed))
		meta.drainToken = tok
		return cbStatusNeedBuf
	}

	defer func() {
		if rec := recover(); rec != nil {
			retStatus = writeOut(cbStatusPanic, []byte(fmt.Sprint(rec)))
		}
	}()

	v, ok := cbEntries.Load(uint64(cbID))
	if !ok {
		return writeOut(cbStatusErr, []byte("rustbridge: callback handle not found"))
	}
	entry := v.(*cbEntry)
	if entry.handler == nil {
		return writeOut(cbStatusErr, []byte("rustbridge: callback entry has no handler"))
	}

	var req []byte
	if reqPtr != 0 && reqLen > 0 {
		req = unsafe.Slice((*byte)(foreignPtr(reqPtr)), reqLen)
	}

	var resp WireWriter
	if err := entry.handler(methodID, req, &resp); err != nil {
		return writeOut(cbStatusErr, []byte(err.Error()))
	}
	return writeOut(cbStatusOK, resp.Bytes())
}
