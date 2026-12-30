use crate::fst::{
    RsFstBuilder, sift_rs_fst_builder_add, sift_rs_fst_builder_buffered, sift_rs_fst_builder_bytes,
    sift_rs_fst_builder_drop, sift_rs_fst_builder_new, sift_rs_fst_builder_seal,
    sift_rs_fst_builder_take_chunk, sift_rs_fst_builder_written, sift_rs_fst_open_mem,
    sift_rs_fst_scan_collect,
};
use crate::host::{
    host_alloc_zero_checked, pg_mcxt_current, pg_pfree, pg_spool_close, pg_spool_write,
};
use crate::posblk::sift_rs_vec_u8_free;
use crate::query_api::checked_call;
use crate::query_api::{check_bm25, check_r3};
use crate::{SiftFst, SiftQNode};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
const FST_FLUSH_CHUNK: usize = 4096;
/// C-ABI mirror of `SiftFstHeader` in `src/bm25/dict/fst.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFstHeader {
    pub magic: u32,
    pub version: u32,
    pub fst_bytes: u64,
}
pub type SiftFstBlockCbFn = Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFstBuilder {
    pub rs: *mut RsFstBuilder,
    pub spool: *mut c_void,
    pub sw: *mut sift_pg_base::abi::engine::CStreamWriter,
}
use crate::dispatch::io::pos_sr_read_try;
use crate::dispatch::sift_bm25_host_fst_block_cb_try;
pub(crate) unsafe fn fst_flush_chunk_status(
    b: *mut CSiftFstBuilder,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut ptr_u8 = ptr::null_mut();
    let mut len: usize = 0;
    let mut cap: usize = 0;
    unsafe {
        sift_rs_fst_builder_take_chunk((*b).rs, &mut ptr_u8, &mut len, &mut cap);
        let st = if len > 0 && !ptr_u8.is_null() {
            if !(*b).sw.is_null() {
                crate::host::res_to_status(
                    crate::dispatch::io::seg_sw_write((*b).sw, ptr_u8.cast(), len),
                    eb,
                )
            } else {
                pg_spool_write((*b).spool, ptr_u8.cast(), len, eb)
            }
        } else {
            SiftStatus::Ok
        };
        sift_rs_vec_u8_free(ptr_u8, len, cap);
        st
    }
}
pub unsafe fn sift_fst_builder_stream(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
) -> *mut CSiftFstBuilder {
    unsafe {
        let b = host_alloc_zero_checked::<CSiftFstBuilder>(pg_mcxt_current());
        (*b).rs = sift_rs_fst_builder_new();
        (*b).sw = sw;
        b
    }
}
pub(crate) unsafe fn fst_builder_add_status(
    b: *mut CSiftFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(crate::guard::run_ffi(eb, || sift_rs_fst_builder_add(
            (*b).rs,
            term,
            len,
            val
        )));
        if sift_rs_fst_builder_buffered((*b).rs) >= FST_FLUSH_CHUNK {
            return fst_flush_chunk_status(b, eb);
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_fst_builder_add(
    b: *mut CSiftFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
) {
    unsafe { checked_call(|eb| fst_builder_add_status(b, term, len, val, eb)) };
}
pub unsafe fn sift_fst_builder_bytes(b: &CSiftFstBuilder) -> u64 {
    unsafe { sift_rs_fst_builder_bytes(b.rs) }
}
pub(crate) unsafe fn sift_fst_builder_abort(b: *mut CSiftFstBuilder) {
    unsafe {
        if !(*b).spool.is_null() {
            pg_spool_close((*b).spool);
        }
        sift_rs_fst_builder_drop((*b).rs);
        pg_pfree(b);
    }
}
pub unsafe fn sift_fst_builder_finish_stream(b: *mut CSiftFstBuilder) -> u64 {
    let mut eb = SiftErrBuf::default();
    let (st, bytes) = unsafe {
        sift_rs_fst_builder_seal((*b).rs);
        let st = fst_flush_chunk_status(b, &mut eb);
        let bytes = sift_rs_fst_builder_written((*b).rs);
        sift_rs_fst_builder_drop((*b).rs);
        pg_pfree(b);
        (st, bytes)
    };
    check_r3(st, &eb);
    bytes
}
pub unsafe fn sift_fst_open_mem(data: *const u8, len: u64, mcxt: *mut HostMemCtx) -> *mut SiftFst {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let fst = host_alloc_zero_checked::<SiftFst>(mcxt);
        let st2 = sift_rs_fst_open_mem(data, len, fst, &mut eb);
        check_bm25(st2, &eb);
        fst
    }
}
pub(crate) unsafe fn sift_fst_open_stream(
    sr: *mut c_void,
    off: u64,
    len: u64,
    mcxt: *mut HostMemCtx,
) -> *mut SiftFst {
    unsafe {
        let alloc_len = (len as usize).max(1);
        let buf = crate::host::unwrap_or_raise(crate::host::pg_alloc_res::<u8>(
            mcxt, alloc_len, false, true,
        ));
        crate::host::unwrap_or_raise(pos_sr_read_try(sr, off, buf, len as usize));
        sift_fst_open_mem(buf, len, mcxt)
    }
}
pub unsafe fn sift_fst_scan_blocks(
    fst: *const SiftFst,
    leaf: *const SiftQNode,
    field: c_char,
    cb: SiftFstBlockCbFn,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let (mut blocks, mut count, mut handled) = (ptr::null_mut(), 0usize, false);
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_fst_scan_collect(
            fst,
            leaf,
            field,
            &mut blocks,
            &mut count,
            &mut handled,
            &mut eb,
        );
        check_bm25(st, &eb);
        if !handled {
            return false;
        }
        let mut cb_err = Ok(());
        for i in 0..count {
            match sift_bm25_host_fst_block_cb_try(cb, arg, *blocks.add(i)) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    cb_err = Err(e);
                    break;
                }
            }
        }
        if !blocks.is_null() {
            pg_pfree(blocks);
        }
        crate::host::unwrap_or_raise(cb_err);
        true
    }
}
