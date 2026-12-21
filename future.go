package scarf

import (
	"context"
	"unsafe"

	"ekesti.dev/c0/rt"
)

// DropFuture drops a boxed Rust Future, iterator, or Stream handle.
func (l *Library) DropFuture(handle uint64) {
	if handle != 0 {
		rt.ReenterGP1(l.symFutureDrop, uintptr(handle))
	}
}

func (l *Library) pollOnce(handle, wakeCBID uint64) (uintptr, Buf) {
	frame := AcquireFrame()
	status := rt.ReenterGP3(
		l.symFuturePoll,
		uintptr(handle),
		uintptr(wakeCBID),
		uintptr(unsafe.Pointer(&frame.OutBuf)),
	)
	outBuf := frame.OutBuf
	ReleaseFrame(frame)
	return status, outBuf
}

func (l *Library) pollAsync(ctx context.Context, handle, wakeCBID uint64, wakeCh <-chan struct{}) (uintptr, Buf, error) {
	if err := ctx.Err(); err != nil {
		return 0, Buf{}, err
	}
	for {
		status, outBuf := l.pollOnce(handle, wakeCBID)
		if status != StatusPending {
			return status, outBuf, nil
		}
		select {
		case <-wakeCh:
		case <-ctx.Done():
			return 0, Buf{}, ctx.Err()
		}
	}
}

// PollSyncStream polls a synchronous Rust iterator handle for the next item.
func (l *Library) PollSyncStream(handle uint64) (uintptr, Buf) {
	return l.pollOnce(handle, 0)
}

// AsyncStream drives an asynchronous Rust Stream handle across multiple polls
// using a single registered wake channel.
type AsyncStream struct {
	lib      *Library
	handle   uint64
	wakeCh   chan struct{}
	wakeCBID uint64
	closed   bool
}

// NewAsyncStream wraps a Rust Stream handle returned by an exported start function.
// Callers must call Close when iteration finishes or stops early.
func (l *Library) NewAsyncStream(handle uint64) *AsyncStream {
	wakeCh := make(chan struct{}, 1)
	wakeCBID := registerWakeChan(wakeCh)
	return &AsyncStream{
		lib:      l,
		handle:   handle,
		wakeCh:   wakeCh,
		wakeCBID: wakeCBID,
	}
}

// Next polls the Rust Stream until the next item, completion (StatusDone),
// panic (StatusPanic), or ctx cancellation.
func (s *AsyncStream) Next(ctx context.Context) (uintptr, Buf, error) {
	return s.lib.pollAsync(ctx, s.handle, s.wakeCBID, s.wakeCh)
}

// Close drops the Rust Stream handle (cancelling any pending work) and
// unregisters the wake channel. Calling Close more than once is a no-op.
func (s *AsyncStream) Close() {
	if s.closed {
		return
	}
	s.closed = true
	// Drop the Rust stream first so GoWaker stops firing before unregistering.
	s.lib.DropFuture(s.handle)
	s.handle = 0
	unregisterWakeChan(s.wakeCBID)
	s.wakeCBID = 0
}

// AwaitFuture drives a Rust Future handle to completion or context cancellation.
// The Rust Future is always dropped before AwaitFuture returns (canceling any
// pending Rust work when ctx is canceled). When ctxErr is non-nil, outBuf is
// empty and does not need to be freed.
func (l *Library) AwaitFuture(ctx context.Context, futHandle uint64) (uintptr, Buf, error) {
	wakeCh := make(chan struct{}, 1)
	wakeCBID := registerWakeChan(wakeCh)
	defer unregisterWakeChan(wakeCBID)
	defer l.DropFuture(futHandle)

	return l.pollAsync(ctx, futHandle, wakeCBID, wakeCh)
}
