use crate::fst::{
    RsFstBuilder, sift_rs_fst_builder_add, sift_rs_fst_builder_buffered, sift_rs_fst_builder_bytes,
    sift_rs_fst_builder_new, sift_rs_fst_builder_seal, sift_rs_fst_builder_take_chunk, sift_rs_fst_builder_written,
};
use crate::host::{host_alloc_zero_checked, pg_mcxt_current, pg_pfree, pg_spool_close, spool_write, unwrap_or_raise};
use crate::posblk::sift_rs_vec_u8_free;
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
    pub spool: *mut c_void,
    pub sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    pub drop_handle: *mut c_void,
}
impl CSiftFstBuilder {
    pub(crate) fn new() -> Self {
        let rs = sift_rs_fst_builder_new();
        let drop_handle =
            unsafe { rs_register_drop_handle(pg_mcxt_current(), rs.cast(), drop_box_void::<RsFstBuilder>) };
        Self { rs, spool: ptr::null_mut(), sw: ptr::null_mut(), drop_handle }
    }
}
use crate::dict_api::drop_box_void;
use crate::dispatch::{rs_drop_handle_now, rs_register_drop_handle};
pub(crate) unsafe fn fst_flush_chunk(b: *mut CSiftFstBuilder) -> Result<(), SiftError> {
    let mut ptr_u8 = ptr::null_mut();
    let mut len: usize = 0;
    let mut cap: usize = 0;
    unsafe {
        let (rs, sw, spool) = ((*b).rs, (*b).sw, (*b).spool);
        sift_rs_fst_builder_take_chunk(rs, &mut ptr_u8, &mut len, &mut cap);
        let res = if len > 0 && !ptr_u8.is_null() {
            if !sw.is_null() {
                crate::dispatch::io::seg_sw_write(sw, ptr_u8.cast(), len)
            } else {
                spool_write(spool, ptr_u8.cast(), len)
            }
        } else {
            Ok(())
        };
        sift_rs_vec_u8_free(ptr_u8, len, cap);
        res
    }
}
pub unsafe fn sift_fst_builder_stream(sw: *mut sift_pg_base::abi::engine::CStreamWriter) -> *mut CSiftFstBuilder {
    unsafe {
        let b = host_alloc_zero_checked::<CSiftFstBuilder>(pg_mcxt_current());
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
        if sift_rs_fst_builder_buffered(rs) >= FST_FLUSH_CHUNK {
            return fst_flush_chunk(b);
        }
        Ok(())
    }
}
pub unsafe fn sift_fst_builder_add(b: *mut CSiftFstBuilder, term: *const c_char, len: c_int, val: u64) {
    unwrap_or_raise(unsafe { fst_builder_add(b, term, len, val) });
}
pub unsafe fn sift_fst_builder_bytes(b: &CSiftFstBuilder) -> u64 {
    unsafe { sift_rs_fst_builder_bytes(b.rs) }
}
pub(crate) unsafe fn sift_fst_builder_abort(b: *mut CSiftFstBuilder) {
    unsafe {
        let CSiftFstBuilder { spool, drop_handle, .. } = *b;
        if !spool.is_null() {
            pg_spool_close(spool);
        }
        rs_drop_handle_now(drop_handle);
        pg_pfree(b);
    }
}
pub unsafe fn sift_fst_builder_finish_stream(b: *mut CSiftFstBuilder) -> u64 {
    let (res, bytes) = unsafe {
        let rs = (*b).rs;
        sift_rs_fst_builder_seal(rs);
        let res = fst_flush_chunk(b);
        let bytes = sift_rs_fst_builder_written(rs);
        rs_drop_handle_now((*b).drop_handle);
        pg_pfree(b);
        (res, bytes)
    };
    unwrap_or_raise(res);
    bytes
}
