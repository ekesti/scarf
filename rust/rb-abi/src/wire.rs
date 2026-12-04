use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    UnexpectedEof,
    InvalidBool(u8),
    InvalidOptionTag(u8),
    InvalidEnumTag(u32),
    InvalidUtf8,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of wire buffer"),
            Self::InvalidBool(v) => write!(f, "invalid bool byte: {v}"),
            Self::InvalidOptionTag(v) => write!(f, "invalid option tag: {v}"),
            Self::InvalidEnumTag(v) => write!(f, "invalid enum discriminant: {v}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string in wire buffer"),
        }
    }
}

impl std::error::Error for WireError {}

pub struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }

    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn write_i8(&mut self, v: i8) {
        self.buf.push(v as u8);
    }

    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    pub fn write_isize(&mut self, v: isize) {
        self.write_i64(v as i64);
    }

    pub fn write_f32(&mut self, v: f32) {
        self.write_u32(v.to_bits());
    }

    pub fn write_f64(&mut self, v: f64) {
        self.write_u64(v.to_bits());
    }

    pub fn write_bytes(&mut self, b: &[u8]) {
        let len = u32::try_from(b.len()).expect("rustbridge: wire byte slice exceeds u32::MAX");
        self.write_u32(len);
        self.buf.extend_from_slice(b);
    }

    pub fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }
}

impl Default for WireWriter {
    fn default() -> Self {
        Self::new()
    }
}

pub struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn is_eof(&self) -> bool {
        self.pos == self.buf.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(n).ok_or(WireError::UnexpectedEof)?;
        if end > self.buf.len() {
            return Err(WireError::UnexpectedEof);
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn read_bool(&mut self) -> Result<bool, WireError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(WireError::InvalidBool(v)),
        }
    }

    pub fn read_u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    pub fn read_i8(&mut self) -> Result<i8, WireError> {
        Ok(self.read_u8()? as i8)
    }

    pub fn read_u16(&mut self) -> Result<u16, WireError> {
        let b: [u8; 2] = self.take(2)?.try_into().unwrap();
        Ok(u16::from_le_bytes(b))
    }

    pub fn read_i16(&mut self) -> Result<i16, WireError> {
        let b: [u8; 2] = self.take(2)?.try_into().unwrap();
        Ok(i16::from_le_bytes(b))
    }

    pub fn read_u32(&mut self) -> Result<u32, WireError> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(u32::from_le_bytes(b))
    }

    pub fn read_i32(&mut self) -> Result<i32, WireError> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(i32::from_le_bytes(b))
    }

    pub fn read_u64(&mut self) -> Result<u64, WireError> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(u64::from_le_bytes(b))
    }

    pub fn read_i64(&mut self) -> Result<i64, WireError> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(i64::from_le_bytes(b))
    }

    pub fn read_usize(&mut self) -> Result<usize, WireError> {
        Ok(self.read_u64()? as usize)
    }

    pub fn read_isize(&mut self) -> Result<isize, WireError> {
        Ok(self.read_i64()? as isize)
    }

    pub fn read_f32(&mut self) -> Result<f32, WireError> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    pub fn read_f64(&mut self) -> Result<f64, WireError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], WireError> {
        let len = self.read_u32()? as usize;
        self.take(len)
    }

    pub fn read_str(&mut self) -> Result<&'a str, WireError> {
        let b = self.read_bytes()?;
        std::str::from_utf8(b).map_err(|_| WireError::InvalidUtf8)
    }
}

pub trait WireEncode {
    fn wire_encode(&self, w: &mut WireWriter);
}

pub trait WireDecode: Sized {
    fn wire_decode(r: &mut WireReader<'_>) -> Result<Self, WireError>;
}

impl WireEncode for () {
    fn wire_encode(&self, _w: &mut WireWriter) {}
}

impl WireDecode for () {
    fn wire_decode(_r: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(())
    }
}

macro_rules! impl_wire_prim {
    ($ty:ty, $enc:ident, $dec:ident) => {
        impl WireEncode for $ty {
            fn wire_encode(&self, w: &mut WireWriter) {
                w.$enc(*self);
            }
        }
        impl WireDecode for $ty {
            fn wire_decode(r: &mut WireReader<'_>) -> Result<Self, WireError> {
                r.$dec()
            }
        }
    };
}

impl_wire_prim!(bool, write_bool, read_bool);
impl_wire_prim!(u8, write_u8, read_u8);
impl_wire_prim!(i8, write_i8, read_i8);
impl_wire_prim!(u16, write_u16, read_u16);
impl_wire_prim!(i16, write_i16, read_i16);
impl_wire_prim!(u32, write_u32, read_u32);
impl_wire_prim!(i32, write_i32, read_i32);
impl_wire_prim!(u64, write_u64, read_u64);
impl_wire_prim!(i64, write_i64, read_i64);
impl_wire_prim!(usize, write_usize, read_usize);
impl_wire_prim!(isize, write_isize, read_isize);
impl_wire_prim!(f32, write_f32, read_f32);
impl_wire_prim!(f64, write_f64, read_f64);

impl WireEncode for String {
    fn wire_encode(&self, w: &mut WireWriter) {
        w.write_str(self);
    }
}

impl WireDecode for String {
    fn wire_decode(r: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(r.read_str()?.to_string())
    }
}

impl<T: WireEncode> WireEncode for Option<T> {
    fn wire_encode(&self, w: &mut WireWriter) {
        match self {
            None => w.write_u8(0),
            Some(v) => {
                w.write_u8(1);
                v.wire_encode(w);
            }
        }
    }
}

impl<T: WireDecode> WireDecode for Option<T> {
    fn wire_decode(r: &mut WireReader<'_>) -> Result<Self, WireError> {
        match r.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(T::wire_decode(r)?)),
            tag => Err(WireError::InvalidOptionTag(tag)),
        }
    }
}

impl<T: WireEncode> WireEncode for Vec<T> {
    fn wire_encode(&self, w: &mut WireWriter) {
        let len = u32::try_from(self.len()).expect("rustbridge: Vec exceeds u32::MAX");
        w.write_u32(len);
        for item in self {
            item.wire_encode(w);
        }
    }
}

impl<T: WireDecode> WireDecode for Vec<T> {
    fn wire_decode(r: &mut WireReader<'_>) -> Result<Self, WireError> {
        let len = r.read_u32()? as usize;
        let mut out = Vec::with_capacity(len.min(4096));
        for _ in 0..len {
            out.push(T::wire_decode(r)?);
        }
        Ok(out)
    }
}
