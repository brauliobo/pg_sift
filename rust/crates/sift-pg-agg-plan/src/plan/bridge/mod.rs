#[cfg(feature = "host-pg")]
pub mod ast;
#[cfg(feature = "host-pg")]
pub mod ast_helpers;
#[cfg(feature = "host-pg")]
pub mod ir;
#[cfg(feature = "host-pg")]
pub mod pg;
#[cfg(feature = "host-pg")]
pub mod pg_ast;
#[cfg(feature = "host-pg")]
pub mod pt;
#[cfg(feature = "host-pg")]
pub mod rewrite;
#[cfg(feature = "host-pg")]
pub mod shells;
#[cfg(feature = "host-pg")]
pub mod shells_spill;
#[cfg(feature = "host-pg")]
pub mod support;

pub unsafe fn host_alloc_in(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
) -> *mut sift_abi::PgNode {
    unsafe {
        crate::c::sift_host_alloc(
            cx,
            core::ptr::null_mut(),
            bytes.max(1),
            8,
            zero,
            core::ptr::null_mut(),
        )
        .cast()
    }
}
