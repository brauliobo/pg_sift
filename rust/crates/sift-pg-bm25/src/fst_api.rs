use crate::fst::{
    RsFstBuilder, sift_rs_fst_builder_add, sift_rs_fst_builder_buffered, sift_rs_fst_builder_bytes,
    sift_rs_fst_builder_new, sift_rs_fst_builder_seal, sift_rs_fst_builder_take_chunk, sift_rs_fst_builder_written,
};
use crate::host::{host_alloc_zero_checked, pg_mcxt_current, pg_pfree, unwrap_or_raise};
use crate::runs::RunSpool;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
const FST_FLUSH_CHUNK: usize = 4096;
/// C-ABI mirror of `SiftFstHeader` in `src/bm25/dict/fst.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFstHeader {
    pub magic: u32,
    pub version: u32,
    pub fst_bytes: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFstBuilder {
    pub rs: *mut RsFstBuilder,
    pub spool: Option<RunSpool>,
    pub sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    pub drop_handle: *mut c_void,
}
impl CSiftFstBuilder {
    pub(crate) fn new() -> Self {
        let rs = sift_rs_fst_builder_new();
        let drop_handle =
            unsafe { rs_register_drop_handle(pg_mcxt_current(), rs.cast(), drop_box_void::<RsFstBuilder>) };
        Self { rs, spool: None, sw: ptr::null_mut(), drop_handle }
    }
}
use crate::dict_api::drop_box_void;
use crate::dispatch::{rs_drop_handle_now, rs_register_drop_handle};
pub(crate) unsafe fn fst_flush_chunk(b: *mut CSiftFstBuilder) -> Result<(), SiftError> {
    unsafe {
        let b = &mut *b;
        let chunk = sift_rs_fst_builder_take_chunk(&mut *b.rs);
        if chunk.is_empty() {
            return Ok(());
        }
        match (b.sw.as_mut(), &b.spool) {
            (Some(sw), _) => crate::dispatch::io::seg_sw_write(sw, &chunk),
            (None, Some(spool)) => spool.write(&chunk),
            (None, None) => Err(SiftError::invariant("sift: dictionary spool is closed")),
        }
    }
}
pub unsafe fn sift_fst_builder_stream(sw: *mut sift_pg_base::abi::engine::CStreamWriter) -> *mut CSiftFstBuilder {
    unsafe {
        let b = host_alloc_zero_checked::<CSiftFstBuilder>(None);
        b.write(CSiftFstBuilder { sw, ..CSiftFstBuilder::new() });
        b
    }
}
pub(crate) unsafe fn fst_builder_add(
    b: *mut CSiftFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
) -> Result<(), SiftError> {
    unsafe {
        let rs = (*b).rs;
        sift_rs_fst_builder_add(rs, term, len, val)?;
        if sift_rs_fst_builder_buffered(rs.as_ref()) >= FST_FLUSH_CHUNK {
            return fst_flush_chunk(b);
        }
        Ok(())
    }
}
pub unsafe fn sift_fst_builder_add(b: *mut CSiftFstBuilder, term: *const c_char, len: c_int, val: u64) {
    unwrap_or_raise(unsafe { fst_builder_add(b, term, len, val) });
}
pub unsafe fn sift_fst_builder_bytes(b: &CSiftFstBuilder) -> u64 {
    unsafe { sift_rs_fst_builder_bytes(b.rs.as_ref()) }
}
pub(crate) unsafe fn sift_fst_builder_abort(b: *mut CSiftFstBuilder) {
    unsafe {
        drop((*b).spool.take());
        rs_drop_handle_now((*b).drop_handle);
        pg_pfree(b);
    }
}
pub unsafe fn sift_fst_builder_finish_stream(b: *mut CSiftFstBuilder) -> u64 {
    let (res, bytes) = unsafe {
        let rs = (*b).rs;
        sift_rs_fst_builder_seal(rs.as_mut());
        let res = fst_flush_chunk(b);
        let bytes = sift_rs_fst_builder_written(rs.as_ref());
        rs_drop_handle_now((*b).drop_handle);
        pg_pfree(b);
        (res, bytes)
    };
    unwrap_or_raise(res);
    bytes
}
