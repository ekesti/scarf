package runtime

// Scratch is a caller-owned reusable byte buffer for zero-copy FFI calls that
// write directly into Go slices (`&mut [u8]`).
type Scratch struct {
	buf []byte
}

// Slice returns a slice of exact length `n`, reusing existing capacity when large enough.
func (s *Scratch) Slice(n int) []byte {
	if n <= 0 {
		return nil
	}
	if cap(s.buf) < n {
		s.buf = make([]byte, n)
	} else {
		s.buf = s.buf[:n]
	}
	return s.buf
}

// Reset clears length while retaining underlying capacity.
func (s *Scratch) Reset() {
	s.buf = s.buf[:0]
}

// WriteWithRetry calls `fn` with a scratch slice of at least `initialCap` bytes.
// If `fn` reports `need > len(dst)` with `err == nil`, Scratch grows to `need`
// and invokes `fn` once more. Returns a subslice of Scratch holding `written` bytes.
func (s *Scratch) WriteWithRetry(
	initialCap int,
	fn func(dst []byte) (written int, need int, err error),
) ([]byte, error) {
	if initialCap <= 0 {
		initialCap = 256
	}
	dst := s.Slice(initialCap)
	written, need, err := fn(dst)
	if err != nil {
		return nil, err
	}
	if need > len(dst) {
		dst = s.Slice(need)
		written, need, err = fn(dst)
		if err != nil {
			return nil, err
		}
		if need > len(dst) {
			return nil, ErrUnexpectedEOF
		}
	}
	return dst[:written], nil
}
