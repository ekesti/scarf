#[cfg(feature = "codegen")]
pub mod codegen;

mod stream;

#[cfg(feature = "macros")]
pub use scarf_macros::bridge;

pub use crate::__private::abi::OwnedBytes;
pub use crate::stream::{SendFuture, Stream, StreamSender, stream};

#[doc(hidden)]
pub mod __private;
