//! The declarations of Vulkan and of the C library.
#![allow(unsafe_code, non_camel_case_types, non_snake_case, non_upper_case_globals, missing_debug_implementations)]
#![allow(clippy::all, clippy::undocumented_unsafe_blocks)]
include!("../bindings/vulkan.rs");
include!("../bindings/libc.rs");
