#[cfg(feature = "codegen")]
pub mod codegen;

#[cfg(feature = "macros")]
pub use scarf_macros::bridge;

pub use crate::__private::abi::OwnedBytes;

#[doc(hidden)]
pub mod __private;
