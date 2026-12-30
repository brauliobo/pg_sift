//! The entry of `sift_cli`, which `make` links from the same archive as the plugin.
use core::ffi::{c_char, c_int};

#[unsafe(no_mangle)]
extern "C" fn main(_count: c_int, _args: *const *const c_char) -> c_int {
    crate::cli::main()
}
