use std::any::Any;
use std::fmt;
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub const PROTOCOL_VERSION: u32 = 1;

const _: () = assert!(
    std::mem::size_of::<usize>() == 8,
    "scarf requires 64-bit targets"
);

pub const STATUS_OK: usize = 0;
pub const STATUS_ERR: usize = 1;
pub const STATUS_PANIC: usize = 2;
pub const STATUS_PENDING: usize = 3;
pub const STATUS_DONE: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ScarfBuf {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl ScarfBuf {
    pub const fn empty() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }

    pub fn from_vec(v: Vec<u8>) -> Self {
        let mut v = ManuallyDrop::new(v);
        Self {
            ptr: v.as_mut_ptr(),
            len: v.len(),
            cap: v.capacity(),
        }
    }
}

/// Frees a buffer previously created via [`ScarfBuf::from_vec`].
///
/// # Safety
/// `ptr`, `len`, and `cap` must originate from [`ScarfBuf::from_vec`] in this
/// library and must not be freed more than once.
pub unsafe fn free_buf(ptr: *mut u8, len: usize, cap: usize) {
    if !ptr.is_null() && cap > 0 {
        unsafe {
            drop(Vec::from_raw_parts(ptr, len, cap));
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiInfo {
    pub protocol_version: u32,
    pub pod_count: u32,
    pub schema_hash: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PodFieldLayout {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub offset: usize,
}

unsafe impl Sync for PodFieldLayout {}

impl PodFieldLayout {
    pub const fn new(name: &'static str, offset: usize) -> Self {
        Self {
            name_ptr: name.as_ptr(),
            name_len: name.len(),
            offset,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PodLayout {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub size: usize,
    pub align: usize,
    pub fields_ptr: *const PodFieldLayout,
    pub fields_len: usize,
}

unsafe impl Sync for PodLayout {}

impl PodLayout {
    pub const fn new(
        name: &'static str,
        size: usize,
        align: usize,
        fields: &'static [PodFieldLayout],
    ) -> Self {
        Self {
            name_ptr: name.as_ptr(),
            name_len: name.len(),
            size,
            align,
            fields_ptr: fields.as_ptr(),
            fields_len: fields.len(),
        }
    }
}

/// Zero-copy Rust-owned byte buffer transferred across the FFI boundary.
/// Go receives `(ptr, len, cap)` without copying and releases via
/// `__scarf_free`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnedBytes(Vec<u8>);

impl OwnedBytes {
    pub fn new(v: Vec<u8>) -> Self {
        Self(v)
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for OwnedBytes {
    fn from(v: Vec<u8>) -> Self {
        Self(v)
    }
}

impl Deref for OwnedBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "rust panic".to_string()
    }
}

/// Executes `f` inside `catch_unwind`. If `f` panics, writes the UTF-8 panic
/// message to `out_err` and returns [`STATUS_PANIC`].
///
/// # Safety
/// `out_err` must be null or point to a valid writable [`ScarfBuf`].
pub unsafe fn catch_ffi<F>(out_err: *mut ScarfBuf, f: F) -> usize
where
    F: FnOnce() -> usize,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(status) => status,
        Err(payload) => {
            let msg = panic_payload_message(&*payload);
            if !out_err.is_null() {
                unsafe {
                    *out_err = ScarfBuf::from_vec(msg.into_bytes());
                }
            }
            STATUS_PANIC
        }
    }
}

/// Writes a byte buffer into `out`.
///
/// # Safety
/// `out` must be a valid writable pointer to [`ScarfBuf`].
pub unsafe fn write_out_buf(out: *mut ScarfBuf, bytes: Vec<u8>) {
    if !out.is_null() {
        unsafe {
            *out = ScarfBuf::from_vec(bytes);
        }
    }
}

/// Formats a wire decode failure as an FFI panic message.
pub fn wire_decode_panic(err: impl fmt::Display) -> ! {
    panic!("scarf wire decode error: {err}")
}

#[cfg(test)]
mod tests {
    use super::{STATUS_PANIC, ScarfBuf, catch_ffi, free_buf};
    use crate::__private::wire::{WireDecode, WireEncode, WireReader, WireWriter};

    #[test]
    fn wire_primitives_roundtrip() {
        let mut w = WireWriter::new();
        true.wire_encode(&mut w);
        (-42i32).wire_encode(&mut w);
        (3.5f64).wire_encode(&mut w);
        "hello scarf".to_string().wire_encode(&mut w);
        vec![1u16, 2, 300].wire_encode(&mut w);
        Some(99u64).wire_encode(&mut w);
        None::<u64>.wire_encode(&mut w);

        let bytes = w.into_vec();
        let mut r = WireReader::new(&bytes);
        assert!(bool::wire_decode(&mut r).unwrap());
        assert_eq!(i32::wire_decode(&mut r).unwrap(), -42);
        assert_eq!(f64::wire_decode(&mut r).unwrap(), 3.5);
        assert_eq!(String::wire_decode(&mut r).unwrap(), "hello scarf");
        assert_eq!(Vec::<u16>::wire_decode(&mut r).unwrap(), vec![1, 2, 300]);
        assert_eq!(Option::<u64>::wire_decode(&mut r).unwrap(), Some(99));
        assert_eq!(Option::<u64>::wire_decode(&mut r).unwrap(), None);
        assert!(r.is_eof());
    }

    #[test]
    fn catch_ffi_captures_panic() {
        let mut out = ScarfBuf::empty();
        let st = unsafe {
            catch_ffi(&mut out, || {
                panic!("boom-test");
            })
        };
        assert_eq!(st, STATUS_PANIC);
        let msg = unsafe {
            let s = std::slice::from_raw_parts(out.ptr, out.len).to_vec();
            free_buf(out.ptr, out.len, out.cap);
            String::from_utf8(s).unwrap()
        };
        assert_eq!(msg, "boom-test");
    }
}
