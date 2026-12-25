//! Direct C-ABI entrypoints for FST1 streaming builder & reader
//! (replaces FST section of `src/bm25/bridge/analyze.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::fst::{
    RsFstBuilder, SiftFstHashFn, sift_rs_fst_builder_add, sift_rs_fst_builder_buffered,
    sift_rs_fst_builder_bytes, sift_rs_fst_builder_drop, sift_rs_fst_builder_new,
    sift_rs_fst_builder_seal, sift_rs_fst_builder_set_hash, sift_rs_fst_builder_take_chunk,
    sift_rs_fst_builder_written, sift_rs_fst_open_mem, sift_rs_fst_scan_collect,
};
use crate::bm25_engine::posblk::sift_rs_vec_u8_free;
use crate::bm25_engine::query_api::{check_bm25, check_r3};
use crate::bm25_engine::{SiftFst, SiftQNode};
use crate::r3_bm25_ffi::host::{
    host_alloc_zero_checked, r3_host_alloc, r3_host_mcxt_current, r3_host_pfree,
    r3_host_spool_close, r3_host_spool_write,
};

const FST_FLUSH_CHUNK: usize = 4096;
const SIFT_FST_MAGIC: u32 = 0x4653_5431;
const SIFT_FST_VERSION: u32 = 1;

/// C-ABI mirror of `SiftFstHeader` in `src/bm25/dict/fst.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFstHeader {
    pub magic: u32,
    pub version: u32,
    pub fst_bytes: u64,
}

/// C-ABI callback matching `SiftFstBlockCb` in `src/bm25/dict/fst.h`.
pub type SiftFstBlockCbFn = Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>;

/// Opaque `SiftFstBuilder` allocated in host memory context.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFstBuilder {
    pub rs: *mut RsFstBuilder,
    pub spool: *mut c_void,
    pub sw: *mut c_void,
}

use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_spool_begin, r3_pos_sr_read_try, r3_pos_sw_write_try, r3_seg_sw_write_spool,
};
use crate::r3_bm25_ffi::host_ops::sift_bm25_host_fst_block_cb_try;

pub(crate) unsafe fn fst_flush_chunk_status(
    b: *mut CSiftFstBuilder,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ptr_u8: *mut u8 = ptr::null_mut();
    let mut len: usize = 0;
    let mut cap: usize = 0;
    // SAFETY: drains buffered FST bytes and writes to `sw` or `spool`.
    unsafe {
        sift_rs_fst_builder_take_chunk((*b).rs, &mut ptr_u8, &mut len, &mut cap);
        let st = if len > 0 && !ptr_u8.is_null() {
            if !(*b).sw.is_null() {
                r3_pos_sw_write_try((*b).sw, ptr_u8, len, eb)
            } else {
                r3_host_spool_write((*b).spool, ptr_u8.cast(), len, eb)
            }
        } else {
            SiftStatus::Ok
        };
        sift_rs_vec_u8_free(ptr_u8, len, cap);
        st
    }
}

/// Begins a streaming FST builder writing to `sw` (`sift_fst_builder_stream`).
///
/// # Safety
/// `sw` may be null (for spool-backed builders) or a valid `SiftStreamWriter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_stream(sw: *mut c_void) -> *mut CSiftFstBuilder {
    // SAFETY: allocates zeroed `CSiftFstBuilder` in `CurrentMemoryContext`.
    unsafe {
        let b = host_alloc_zero_checked::<CSiftFstBuilder>(r3_host_mcxt_current());
        (*b).rs = sift_rs_fst_builder_new();
        (*b).sw = sw;
        b
    }
}

/// Begins an FST builder backed by `spool` (`sift_fst_builder_spool`).
///
/// # Safety
/// `spool` must be a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_spool(spool: *mut c_void) -> *mut CSiftFstBuilder {
    // SAFETY: creates stream builder with null `sw` and sets `spool`.
    unsafe {
        let b = sift_fst_builder_stream(ptr::null_mut());
        (*b).spool = spool;
        b
    }
}

/// Begins an FST builder backed by a fresh default spool (`sift_fst_builder_begin`).
///
/// # Safety
/// Must be called with a valid active host `CurrentMemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_begin() -> *mut CSiftFstBuilder {
    let mut sp: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: opens default spool inside `BM25_TRY_RET`.
    let st = unsafe { r3_host_spool_begin(&mut sp, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    // SAFETY: `sp` is valid.
    unsafe { sift_fst_builder_spool(sp) }
}

/// Sets a custom suffix hash function for FST collision tests (`sift_fst_builder_set_hash`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_set_hash(b: *mut CSiftFstBuilder, fn_ptr: SiftFstHashFn) {
    // SAFETY: delegates to Rust FST builder.
    unsafe { sift_rs_fst_builder_set_hash((*b).rs, fn_ptr) };
}

pub(crate) unsafe fn fst_builder_add_status(
    b: *mut CSiftFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: adds term and flushes chunk if threshold reached.
    unsafe {
        let st = sift_rs_fst_builder_add((*b).rs, term, len, val, eb);
        if st != SiftStatus::Ok {
            return st;
        }
        if sift_rs_fst_builder_buffered((*b).rs) >= FST_FLUSH_CHUNK {
            return fst_flush_chunk_status(b, eb);
        }
        SiftStatus::Ok
    }
}

/// Adds `(term[..len], val)` to `b` (`sift_fst_builder_add`).
///
/// # Safety
/// `b` and `term[..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_add(
    b: *mut CSiftFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { fst_builder_add_status(b, term, len, val, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// Returns estimated total bytes of `b` (`sift_fst_builder_bytes`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_bytes(b: *const CSiftFstBuilder) -> u64 {
    // SAFETY: `b` and `(*b).rs` are valid.
    unsafe { sift_rs_fst_builder_bytes((*b).rs) }
}

/// Aborts and frees `b` (`sift_fst_builder_abort`).
///
/// # Safety
/// `b` must be valid and not reused after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_abort(b: *mut CSiftFstBuilder) {
    // SAFETY: closes spool if owned, drops Rust builder, frees C struct.
    unsafe {
        if !(*b).spool.is_null() {
            r3_host_spool_close((*b).spool);
        }
        sift_rs_fst_builder_drop((*b).rs);
        r3_host_pfree(b.cast());
    }
}

/// Seals and finishes a stream-backed FST builder (`sift_fst_builder_finish_stream`).
///
/// # Safety
/// `b` must be valid and not reused after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_finish_stream(b: *mut CSiftFstBuilder) -> u64 {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: seals, flushes final chunk, drops builder, frees struct.
    let (st, bytes) = unsafe {
        sift_rs_fst_builder_seal((*b).rs);
        let st = fst_flush_chunk_status(b, &mut eb);
        let bytes = sift_rs_fst_builder_written((*b).rs);
        sift_rs_fst_builder_drop((*b).rs);
        r3_host_pfree(b.cast());
        (st, bytes)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    bytes
}

/// Finishes a spool-backed FST builder, writing header + payload to `sw` (`sift_fst_builder_finish`).
///
/// # Safety
/// `b` and `sw` must be valid; `b` is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_builder_finish(b: *mut CSiftFstBuilder, sw: *mut c_void) -> u64 {
    let mut eb = SiftErrBuf::zeroed();
    let mut total: u64 = 0;
    // SAFETY: seals, flushes spool, writes `SiftFstHeader` + spool to `sw`, frees builder.
    let st = unsafe {
        sift_rs_fst_builder_seal((*b).rs);
        let st1 = fst_flush_chunk_status(b, &mut eb);
        if st1 != SiftStatus::Ok {
            sift_rs_fst_builder_drop((*b).rs);
            r3_host_pfree(b.cast());
            st1
        } else {
            let payload_len = sift_rs_fst_builder_written((*b).rs);
            let hdr = CSiftFstHeader {
                magic: SIFT_FST_MAGIC,
                version: SIFT_FST_VERSION,
                fst_bytes: payload_len,
            };
            total = (core::mem::size_of::<CSiftFstHeader>() as u64) + payload_len;
            let st2 = r3_pos_sw_write_try(
                sw,
                (&raw const hdr).cast::<u8>(),
                core::mem::size_of::<CSiftFstHeader>(),
                &mut eb,
            );
            let st3 = if st2 == SiftStatus::Ok {
                r3_seg_sw_write_spool(sw, (*b).spool, &mut eb)
            } else {
                st2
            };
            sift_rs_fst_builder_drop((*b).rs);
            r3_host_pfree(b.cast());
            st3
        }
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    total
}

/// Opens an in-memory FST payload (`sift_fst_open_mem`).
///
/// # Safety
/// `data[..len]` and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_open_mem(
    data: *const u8,
    len: u64,
    mcxt: *mut c_void,
) -> *mut SiftFst {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates zeroed `SiftFst` in `mcxt` and validates FST payload.
    let fst = unsafe { host_alloc_zero_checked::<SiftFst>(mcxt) };
    // SAFETY: validates FST payload and populates `fst`.
    let st2 = unsafe { sift_rs_fst_open_mem(data, len, fst, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st2, &eb) };
    fst
}

/// Opens an FST payload from a stream reader (`sift_fst_open_stream`).
///
/// # Safety
/// `sr` and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_open_stream(
    sr: *mut c_void,
    off: u64,
    len: u64,
    mcxt: *mut c_void,
) -> *mut SiftFst {
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let alloc_len = (len as usize).max(1);
    // SAFETY: allocates huge buffer in `mcxt` and copies FST payload from `sr`.
    let st = unsafe { r3_host_alloc(mcxt, alloc_len, false, true, &mut raw, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    let buf = raw.cast::<u8>();
    // SAFETY: reads `len` bytes from `sr` at `off` into `buf` and unlocks `sr`.
    let st2 = unsafe { r3_pos_sr_read_try(sr, off, buf, len as usize, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st2, &eb) };
    // SAFETY: opens FST over `buf[..len]`.
    unsafe { sift_fst_open_mem(buf, len, mcxt) }
}

/// Intersects `fst` with an expansion leaf, invoking `cb(arg, block_id)` (`sift_fst_scan_blocks`).
///
/// # Safety
/// `fst`, `leaf`, and `cb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fst_scan_blocks(
    fst: *const SiftFst,
    leaf: *const SiftQNode,
    field: c_char,
    cb: SiftFstBlockCbFn,
    arg: *mut c_void,
) -> bool {
    let mut blocks: *mut u64 = ptr::null_mut();
    let mut count: usize = 0;
    let mut handled = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: collects matching FST block IDs into host-allocated array.
    let st = unsafe {
        sift_rs_fst_scan_collect(
            fst,
            leaf,
            field,
            &mut blocks,
            &mut count,
            &mut handled,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    if !handled {
        return false;
    }
    let mut cb_st = SiftStatus::Ok;
    for i in 0..count {
        let mut keep = true;
        // SAFETY: `i < count`, invokes C block visitor inside `BM25_TRY_RET`.
        cb_st =
            unsafe { sift_bm25_host_fst_block_cb_try(cb, arg, *blocks.add(i), &mut keep, &mut eb) };
        if cb_st != SiftStatus::Ok || !keep {
            break;
        }
    }
    if !blocks.is_null() {
        // SAFETY: `blocks` was allocated in `CurrentMemoryContext`.
        unsafe { r3_host_pfree(blocks.cast()) };
    }
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(cb_st, &eb) };
    true
}
