package runtime

import (
	"runtime"
	"sync"
	"sync/atomic"
	"unsafe"

	"github.com/ekesti/c0/rt"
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
			rt.GP3(lib.symFree, buf.Ptr, buf.Len, buf.Cap)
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

const handleClosedBit int64 = 1 << 62

type handleState struct {
	// Low 62 bits count active references (1 for the open handle + 1 per Borrow).
	// handleClosedBit is set once Close/cleanup begins. The last releaser that
	// transitions refs to handleClosedBit drops the Rust Arc and releases lib.
	refs    atomic.Int64
	lib     *Library
	raw     uint64
	symDrop uintptr
}

func (s *handleState) finalize() {
	lib := s.lib
	raw := s.raw
	symDrop := s.symDrop
	s.lib = nil
	s.raw = 0
	if raw != 0 && symDrop != 0 {
		rt.ReenterGP1(symDrop, uintptr(raw))
	}
	if lib != nil {
		_ = lib.release()
	}
}

func (s *handleState) drop() {
	for {
		cur := s.refs.Load()
		if cur&handleClosedBit != 0 || cur == 0 {
			return
		}
		next := (cur - 1) | handleClosedBit
		if s.refs.CompareAndSwap(cur, next) {
			if next == handleClosedBit {
				s.finalize()
			}
			return
		}
	}
}

// ObjectHandle wraps an opaque Rust Arc<T> handle with lock-free atomic
// borrow/close semantics and a GC cleanup safety net.
type ObjectHandle struct {
	state   *handleState
	cleanup runtime.Cleanup
}

func newObjectHandle(lib *Library, raw uint64, symDrop uintptr) *ObjectHandle {
	if raw == 0 || symDrop == 0 || lib == nil || !lib.retain() {
		st := &handleState{}
		st.refs.Store(handleClosedBit)
		return &ObjectHandle{state: st}
	}
	st := &handleState{lib: lib, raw: raw, symDrop: symDrop}
	st.refs.Store(1)
	h := &ObjectHandle{state: st}
	h.cleanup = runtime.AddCleanup(h, func(s *handleState) {
		s.drop()
	}, st)
	return h
}

// Borrow increments the active borrow count so Close defers dropping the Rust
// handle until all in-flight FFI calls return. Safe for recursive borrows on
// the same handle (e.g. a.MergeFrom(a)) alongside concurrent Close.
func (h *ObjectHandle) Borrow() (uint64, bool) {
	if h == nil || h.state == nil {
		return 0, false
	}
	for {
		cur := h.state.refs.Load()
		if cur&handleClosedBit != 0 || cur == 0 {
			return 0, false
		}
		if h.state.refs.CompareAndSwap(cur, cur+1) {
			return h.state.raw, true
		}
	}
}

func (h *ObjectHandle) Release() {
	if h.state.refs.Add(-1) == handleClosedBit {
		h.state.finalize()
	}
}

func (h *ObjectHandle) Close() {
	if h == nil || h.state == nil {
		return
	}
	h.cleanup.Stop()
	h.state.drop()
}
