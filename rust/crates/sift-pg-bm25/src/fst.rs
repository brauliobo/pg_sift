use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use sift_bm25::dict::fst::FstBuilder;
use sift_host::SiftError;
pub type SiftFstHashFn = Option<unsafe fn(*const u8, usize) -> u64>;
#[derive(Debug, Default)]
pub struct RsFstBuilder {
    inner: FstBuilder,
    hash_fn: SiftFstHashFn,
}
pub fn sift_rs_fst_builder_new() -> *mut RsFstBuilder {
    Box::into_raw(Box::default())
}
pub unsafe fn sift_rs_fst_builder_drop(b: *mut RsFstBuilder) {
    unsafe { sift_pg_base::guard::drop_raw_box(b) };
}
pub unsafe fn sift_rs_fst_builder_set_hash(b: *mut RsFstBuilder, fn_ptr: SiftFstHashFn) {
    if let Some(builder) = unsafe { b.as_mut() } {
        builder.hash_fn = fn_ptr;
    }
}
pub unsafe fn sift_rs_fst_builder_add(
    b: *mut RsFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let builder = b.as_mut().ok_or_else(|| SiftError::invalid("sift fst: null builder"))?;
        if len < 1 || term.is_null() {
            return Err(SiftError::invariant(format!("sift fst: invalid term len {len}")));
        }
        let slice = opt_slice(term.cast::<u8>(), len.max(0) as usize);
        if let Some(hf) = builder.hash_fn {
            let wrapper = |canon: &[u8]| hf(canon.as_ptr(), canon.len());
            builder.inner.add_with_hash(slice, val, Some(&wrapper))
        } else {
            builder.inner.add(slice, val)
        }
    }
}
pub unsafe fn sift_rs_fst_builder_buffered(b: *const RsFstBuilder) -> usize {
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.buffered_len())
}
pub unsafe fn sift_rs_fst_builder_written(b: *const RsFstBuilder) -> u64 {
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.written_bytes())
}
pub unsafe fn sift_rs_fst_builder_bytes(b: *const RsFstBuilder) -> u64 {
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.estimated_bytes())
}
pub unsafe fn sift_rs_fst_builder_seal(b: *mut RsFstBuilder) {
    unsafe {
        let Some(builder) = b.as_mut() else {
            return;
        };
        if let Some(hf) = builder.hash_fn {
            let wrapper = |canon: &[u8]| hf(canon.as_ptr(), canon.len());
            builder.inner.seal_with_hash(Some(&wrapper));
        } else {
            builder.inner.seal_with_hash::<fn(&[u8]) -> u64>(None);
        }
    }
}
pub unsafe fn sift_rs_fst_builder_take_chunk(
    b: *mut RsFstBuilder,
    out_ptr: &mut *mut u8,
    out_len: *mut usize,
    out_cap: &mut usize,
) {
    unsafe {
        if out_len.is_null() {
            return;
        }
        let Some(builder) = b.as_mut() else {
            *out_ptr = core::ptr::null_mut();
            *out_len = 0;
            *out_cap = 0;
            return;
        };
        crate::guard::export_vec_parts(builder.inner.take_chunk(), out_ptr, out_len, out_cap);
    }
}
