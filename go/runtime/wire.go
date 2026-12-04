package runtime

import (
	"encoding/binary"
	"fmt"
	"math"
	"unicode/utf8"
)

type WireWriter struct {
	buf []byte
}

func NewWireWriter() *WireWriter { return &WireWriter{} }

func (w *WireWriter) Reset() { w.buf = w.buf[:0] }

func (w *WireWriter) Bytes() []byte { return w.buf }

func (w *WireWriter) WriteBool(v bool) {
	if v {
		w.buf = append(w.buf, 1)
	} else {
		w.buf = append(w.buf, 0)
	}
}

func (w *WireWriter) WriteU8(v uint8)   { w.buf = append(w.buf, v) }
func (w *WireWriter) WriteI8(v int8)    { w.buf = append(w.buf, byte(v)) }
func (w *WireWriter) WriteU16(v uint16) { w.buf = binary.LittleEndian.AppendUint16(w.buf, v) }
func (w *WireWriter) WriteI16(v int16)  { w.buf = binary.LittleEndian.AppendUint16(w.buf, uint16(v)) }
func (w *WireWriter) WriteU32(v uint32) { w.buf = binary.LittleEndian.AppendUint32(w.buf, v) }
func (w *WireWriter) WriteI32(v int32)  { w.buf = binary.LittleEndian.AppendUint32(w.buf, uint32(v)) }
func (w *WireWriter) WriteU64(v uint64) { w.buf = binary.LittleEndian.AppendUint64(w.buf, v) }
func (w *WireWriter) WriteI64(v int64)  { w.buf = binary.LittleEndian.AppendUint64(w.buf, uint64(v)) }
func (w *WireWriter) WriteUsize(v uint) { w.WriteU64(uint64(v)) }
func (w *WireWriter) WriteIsize(v int)  { w.WriteI64(int64(v)) }
func (w *WireWriter) WriteF32(v float32) {
	w.WriteU32(math.Float32bits(v))
}
func (w *WireWriter) WriteF64(v float64) {
	w.WriteU64(math.Float64bits(v))
}

func (w *WireWriter) WriteBytes(b []byte) {
	w.WriteU32(uint32(len(b)))
	w.buf = append(w.buf, b...)
}

func (w *WireWriter) WriteString(s string) {
	w.WriteU32(uint32(len(s)))
	w.buf = append(w.buf, s...)
}

type WireReader struct {
	buf []byte
	pos int
}

func NewWireReader(buf []byte) *WireReader {
	return &WireReader{buf: buf}
}

func (r *WireReader) EOF() bool { return r.pos == len(r.buf) }

func (r *WireReader) take(n int) ([]byte, error) {
	if n < 0 || r.pos+n > len(r.buf) {
		return nil, ErrUnexpectedEOF
	}
	s := r.buf[r.pos : r.pos+n]
	r.pos += n
	return s, nil
}

func (r *WireReader) ReadBool() (bool, error) {
	v, err := r.ReadU8()
	if err != nil {
		return false, err
	}
	switch v {
	case 0:
		return false, nil
	case 1:
		return true, nil
	default:
		return false, fmt.Errorf("rustbridge: invalid bool byte %d", v)
	}
}

func (r *WireReader) ReadU8() (uint8, error) {
	s, err := r.take(1)
	if err != nil {
		return 0, err
	}
	return s[0], nil
}

func (r *WireReader) ReadI8() (int8, error) {
	v, err := r.ReadU8()
	return int8(v), err
}

func (r *WireReader) ReadU16() (uint16, error) {
	s, err := r.take(2)
	if err != nil {
		return 0, err
	}
	return binary.LittleEndian.Uint16(s), nil
}

func (r *WireReader) ReadI16() (int16, error) {
	v, err := r.ReadU16()
	return int16(v), err
}

func (r *WireReader) ReadU32() (uint32, error) {
	s, err := r.take(4)
	if err != nil {
		return 0, err
	}
	return binary.LittleEndian.Uint32(s), nil
}

func (r *WireReader) ReadI32() (int32, error) {
	v, err := r.ReadU32()
	return int32(v), err
}

func (r *WireReader) ReadU64() (uint64, error) {
	s, err := r.take(8)
	if err != nil {
		return 0, err
	}
	return binary.LittleEndian.Uint64(s), nil
}

func (r *WireReader) ReadI64() (int64, error) {
	v, err := r.ReadU64()
	return int64(v), err
}

func (r *WireReader) ReadUsize() (uint, error) {
	v, err := r.ReadU64()
	return uint(v), err
}

func (r *WireReader) ReadIsize() (int, error) {
	v, err := r.ReadI64()
	return int(v), err
}

func (r *WireReader) ReadF32() (float32, error) {
	v, err := r.ReadU32()
	return math.Float32frombits(v), err
}

func (r *WireReader) ReadF64() (float64, error) {
	v, err := r.ReadU64()
	return math.Float64frombits(v), err
}

func (r *WireReader) ReadBytes() ([]byte, error) {
	n, err := r.ReadU32()
	if err != nil {
		return nil, err
	}
	return r.take(int(n))
}

func (r *WireReader) ReadBytesCopy() ([]byte, error) {
	b, err := r.ReadBytes()
	if err != nil {
		return nil, err
	}
	out := make([]byte, len(b))
	copy(out, b)
	return out, nil
}

func (r *WireReader) ReadString() (string, error) {
	b, err := r.ReadBytes()
	if err != nil {
		return "", err
	}
	if !utf8.Valid(b) {
		return "", fmt.Errorf("rustbridge: invalid UTF-8 string in wire buffer")
	}
	return string(b), nil
}
