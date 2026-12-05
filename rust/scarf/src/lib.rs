#[cfg(feature = "codegen")]
pub mod codegen;

#[cfg(feature = "macros")]
pub use scarf_macros::bridge;

pub use crate::__private::abi::OwnedBytes;

#[doc(hidden)]
pub mod __private;

/// Defines `fn main()` for a zero-glibc Linux Static-PIE binary that hosts one
/// or more `#[scarf::bridge]` modules in-process inside a `CGO_ENABLED=0` Go
/// binary built with `-tags scarf_static`.
#[macro_export]
macro_rules! static_main {
    ($($($seg:ident)::+),* $(,)?) => {
        fn main() {
            $(::core::hint::black_box($($seg)::+::__scarf_keep_exports());)*
            $crate::__private::static_runtime::run_static_main();
        }
    };
}
