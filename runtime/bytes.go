package runtime

import (
	"runtime"
	"sync"
	"unsafe"
)

type ownedBytesState struct {
	mu     sync.Mutex
	lib    *Library
	buf    Buf
	closed bool
}

func (s *ownedBytesState) release() {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	buf := s.buf
	lib := s.lib
	s.buf = Buf{}
	s.lib = nil
	s.mu.Unlock()
	if lib != nil {
		if buf.Ptr != 0 && buf.Cap != 0 {
			call3(lib.symFree, buf.Ptr, buf.Len, buf.Cap)
		}
		_ = lib.release()
	}
}

// OwnedBytes is a zero-copy view over Rust-allocated heap memory.
// Call Close deterministically when finished; runtime.AddCleanup acts as a
// safety net if the value is garbage-collected without Close.
type OwnedBytes struct {
	state   *ownedBytesState
	cleanup runtime.Cleanup
}

func newOwnedBytes(lib *Library, buf Buf) *OwnedBytes {
	if buf.Ptr == 0 || buf.Cap == 0 {
		return &OwnedBytes{state: &ownedBytesState{buf: buf}}
	}
	if !lib.retain() {
		return &OwnedBytes{state: &ownedBytesState{closed: true}}
	}
	st := &ownedBytesState{lib: lib, buf: buf}
	ob := &OwnedBytes{state: st}
	ob.cleanup = runtime.AddCleanup(ob, func(s *ownedBytesState) {
		s.release()
	}, st)
	return ob
}

// Bytes returns a zero-copy slice backed by Rust memory. Must not be retained
// after Close is called.
func (o *OwnedBytes) Bytes() []byte {
	if o == nil || o.state == nil {
		return nil
	}
	o.state.mu.Lock()
	defer o.state.mu.Unlock()
	if o.state.closed || o.state.buf.Ptr == 0 || o.state.buf.Len == 0 {
		return nil
	}
	return unsafe.Slice((*byte)(foreignPtr(o.state.buf.Ptr)), o.state.buf.Len)
}

func (o *OwnedBytes) Len() int {
	if o == nil || o.state == nil {
		return 0
	}
	o.state.mu.Lock()
	defer o.state.mu.Unlock()
	if o.state.closed {
		return 0
	}
	return int(o.state.buf.Len)
}

func (o *OwnedBytes) Close() {
	if o == nil || o.state == nil {
		return
	}
	o.cleanup.Stop()
	o.state.release()
}

type handleState struct {
	mu      sync.RWMutex
	lib     *Library
	raw     uint64
	symDrop uintptr
	closed  bool
}

func (s *handleState) drop() {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	lib := s.lib
	raw := s.raw
	symDrop := s.symDrop
	s.lib = nil
	s.raw = 0
	s.mu.Unlock()
	if raw != 0 && symDrop != 0 {
		call1(symDrop, uintptr(raw))
	}
	if lib != nil {
		_ = lib.release()
	}
}

// ObjectHandle wraps an opaque Rust Arc<T> handle with concurrency-safe
// borrow/close semantics and a GC cleanup safety net.
type ObjectHandle struct {
	state   *handleState
	cleanup runtime.Cleanup
}

func newObjectHandle(lib *Library, raw uint64, symDrop uintptr) *ObjectHandle {
	if raw == 0 || symDrop == 0 || lib == nil || !lib.retain() {
		return &ObjectHandle{state: &handleState{closed: true}}
	}
	st := &handleState{lib: lib, raw: raw, symDrop: symDrop}
	h := &ObjectHandle{state: st}
	h.cleanup = runtime.AddCleanup(h, func(s *handleState) {
		s.drop()
	}, st)
	return h
}

// Borrow acquires a shared read lock so concurrent calls can use the handle
// while blocking Close until all in-flight calls return.
func (h *ObjectHandle) Borrow() (uint64, bool) {
	if h == nil || h.state == nil {
		return 0, false
	}
	h.state.mu.RLock()
	if h.state.closed || h.state.raw == 0 {
		h.state.mu.RUnlock()
		return 0, false
	}
	return h.state.raw, true
}

func (h *ObjectHandle) Release() {
	h.state.mu.RUnlock()
}

func (h *ObjectHandle) Close() {
	if h == nil || h.state == nil {
		return
	}
	h.cleanup.Stop()
	h.state.drop()
}
