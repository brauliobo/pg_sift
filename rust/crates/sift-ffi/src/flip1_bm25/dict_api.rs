//! Direct C-ABI entrypoints for `SiftDictWriter`, `SiftDict`, `SiftDictIter`,
//! and `SiftTermMatcher` (replaces `src/bm25/bridge/dict.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::fst_api::{
    CSiftFstBuilder, CSiftFstHeader, fst_builder_add_status, sift_fst_builder_abort,
    sift_fst_builder_bytes,
};
use crate::bm25_engine::query_api::check_r3;
use crate::bm25_engine::{SiftFst, SiftQNode};
use crate::c_host::sift_host_limit_get;
use crate::flip1_bm25::SiftTermInfo;
use crate::flip1_bm25::dict_driver::{
    RsDictIter, RsDictReader, RsDictWriter, RsTermMatcher, SiftDictReadOps, SiftDictWriteOps,
    sift_rs_di_drop, sift_rs_dr_drop, sift_rs_dw_add, sift_rs_dw_drop, sift_rs_dw_finish,
    sift_rs_dw_new, sift_rs_dw_nslots, sift_rs_dw_nterms, sift_rs_tm_drop,
};
use crate::r3_bm25_ffi::host::{
    host_alloc_typed, r3_host_alloc, r3_host_check_interrupts, r3_host_mcxt_current, r3_host_pfree,
    r3_host_spool_close, r3_host_spool_len, r3_host_spool_write, set_err,
};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftSegHeaderData, CSiftStreamReader, r3_seg_spool_pool, r3_seg_spool_shared, r3_seg_sr_read,
    r3_seg_sr_unlock, r3_seg_sw_tell, r3_seg_sw_write_spool,
};

pub(super) const SIFT_SEC_DICT: usize = 2;
pub(super) const SIFT_SEC_DICTIDX: usize = 3;
const SIFT_FST_MAGIC: u32 = 0x4653_5431;
const SIFT_FST_VERSION: u32 = 1;
const SIFT_DICT_BLOCK_MAX_BYTES: i64 = 65535;
pub(super) const SQ_REGEX: u32 = 3;
pub(super) const SQ_FUZZY: u32 = 4;

/// C-ABI callback matching `SiftDictVisit` in `src/bm25/dict/dict.h`.
pub type SiftDictVisitFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *const SiftTermInfo) -> bool>;
/// C-ABI callback matching `SiftDictSkip` in `src/bm25/dict/dict.h`.
pub type SiftDictSkipFn = Option<
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *const c_char, *mut c_int) -> bool,
>;
/// C-ABI callback matching `SiftDictSample` in `src/bm25/dict/dict.h`.
pub type SiftDictSampleFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u64, u64)>;

/// Opaque `SiftDictWriter`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDictWriter {
    pub sw: *mut c_void,
    pub fmt64: bool,
    pub fst: *mut CSiftFstBuilder,
    pub fst_spool: *mut c_void,
    pub fst_estimate: u64,
    pub pool: *mut c_void,
    pub spool: *mut c_void,
    pub idx: *mut c_void,
    pub rs: *mut RsDictWriter,
    pub drop_handle: *mut c_void,
}

/// Opaque `SiftDict`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDict {
    pub sr: *mut CSiftStreamReader,
    pub mcxt: *mut c_void,
    pub fst: *mut SiftFst,
    pub rs: *mut RsDictReader,
}

/// Opaque `SiftDictIter`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDictIter {
    pub d: *mut CSiftDict,
    pub rs: *mut RsDictIter,
    pub drop_handle: *mut c_void,
}

/// Opaque `SiftTermMatcher`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTermMatcher {
    pub leaf: *const SiftQNode,
    pub rs: *mut RsTermMatcher,
}

use crate::r3_bm25_ffi::host_ops::io_ops::{r3_host_dict_max, r3_pos_sw_write_try};
pub(super) use crate::r3_bm25_ffi::host_ops::stats::r3_host_dict_stat;
pub(super) use crate::r3_bm25_ffi::host_ops::{
    rs_drop_handle_now, rs_register_drop_handle, sift_bm25_host_dict_sample_try,
    sift_bm25_host_dict_skip_try, sift_bm25_host_dict_visit_try, sift_bm25_host_matcher_raw_pfx,
};

unsafe extern "C" fn dw_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_dw_new`.
    unsafe { sift_rs_dw_drop(p.cast::<RsDictWriter>()) };
}

pub(super) unsafe extern "C" fn dr_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_dr_open`.
    unsafe { sift_rs_dr_drop(p.cast::<RsDictReader>()) };
}

pub(super) unsafe extern "C" fn di_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_di_open`.
    unsafe { sift_rs_di_drop(p.cast::<RsDictIter>()) };
}

pub(super) unsafe extern "C" fn tm_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_tm_new`.
    unsafe { sift_rs_tm_drop(p.cast::<RsTermMatcher>()) };
}

unsafe extern "C" fn dw_write_dict_cb(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` is a valid `CSiftDictWriter`.
    unsafe { r3_host_spool_write((*ctx.cast::<CSiftDictWriter>()).spool, data.cast(), len, eb) }
}

unsafe extern "C" fn dw_write_idx_cb(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` is a valid `CSiftDictWriter`.
    unsafe { r3_host_spool_write((*ctx.cast::<CSiftDictWriter>()).idx, data.cast(), len, eb) }
}

unsafe extern "C" fn dw_fst_add_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    blk: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let w = ctx.cast::<CSiftDictWriter>();
    // SAFETY: `w` is valid; directly calls Rust FST builder without C bounce.
    unsafe {
        if (*w).fst.is_null() {
            return SiftStatus::Ok;
        }
        fst_builder_add_status((*w).fst, term, len, blk, eb)
    }
}

static DW_OPS: SiftDictWriteOps = SiftDictWriteOps {
    write_dict: Some(dw_write_dict_cb),
    write_idx: Some(dw_write_idx_cb),
    fst_add: Some(dw_fst_add_cb),
};

unsafe extern "C" fn dr_read_cb(
    ctx: *mut c_void,
    off: u64,
    dst: *mut u8,
    len: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` is a valid `CSiftStreamReader`.
    unsafe { r3_seg_sr_read(ctx.cast::<CSiftStreamReader>(), off, len, dst.cast(), eb) }
}

unsafe extern "C" fn dr_unlock_cb(ctx: *mut c_void) {
    // SAFETY: `ctx` is a valid `CSiftStreamReader`.
    unsafe { r3_seg_sr_unlock(ctx.cast::<CSiftStreamReader>()) };
}

unsafe extern "C" fn dr_on_probe_cb() {
    // SAFETY: testing stat increment.
    unsafe { r3_host_dict_stat(0, 1) };
}

unsafe extern "C" fn dr_on_scan_block_cb() {
    // SAFETY: testing stat increment.
    unsafe { r3_host_dict_stat(1, 1) };
}

unsafe extern "C" fn dr_on_fst_bytes_cb(n: u64) {
    // SAFETY: testing stat high-water mark.
    unsafe { r3_host_dict_stat(2, n) };
}

pub(super) static DR_OPS: SiftDictReadOps = SiftDictReadOps {
    read_stream: Some(dr_read_cb),
    unlock_stream: Some(dr_unlock_cb),
    check_interrupts: Some(r3_host_check_interrupts),
    on_probe: Some(dr_on_probe_cb),
    on_scan_block: Some(dr_on_scan_block_cb),
    on_fst_bytes: Some(dr_on_fst_bytes_cb),
};

#[inline]
fn dict_block_bytes_limit() -> u32 {
    // SAFETY: static limit lookup.
    unsafe { sift_host_limit_get(c"dict_block_bytes".as_ptr(), SIFT_DICT_BLOCK_MAX_BYTES) as u32 }
}

unsafe fn alloc_dict_spool(
    pool: *mut c_void,
    arena: *mut c_void,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to spool pool or shared arena.
    unsafe {
        if !arena.is_null() {
            r3_seg_spool_shared(arena, out, eb)
        } else {
            r3_seg_spool_pool(pool.cast(), out, eb)
        }
    }
}

pub(crate) unsafe fn dict_writer_begin_status(
    sw: *mut c_void,
    packed: bool,
    pos2: bool,
    fmt64: bool,
    pool: *mut c_void,
    arena: *mut c_void,
    out: *mut *mut CSiftDictWriter,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed `CSiftDictWriter` in `CurrentMemoryContext`.
    let w = match unsafe {
        host_alloc_typed::<CSiftDictWriter>(r3_host_mcxt_current(), 1, true, false, eb)
    } {
        Ok(p) => p,
        Err(st) => return st,
    };
    // SAFETY: initializes `w` fields and backing spools.
    unsafe {
        (*w).sw = sw;
        (*w).fmt64 = fmt64;
        (*w).pool = pool;
        if fmt64 {
            let mut fsp: *mut c_void = ptr::null_mut();
            let fst_st = alloc_dict_spool(pool, arena, &mut fsp, eb);
            if fst_st != SiftStatus::Ok {
                return fst_st;
            }
            let mut fraw: *mut c_void = ptr::null_mut();
            let ast = r3_host_alloc(
                r3_host_mcxt_current(),
                core::mem::size_of::<CSiftFstBuilder>(),
                true,
                false,
                &mut fraw,
                eb,
            );
            if ast != SiftStatus::Ok {
                r3_host_spool_close(fsp);
                return ast;
            }
            let fb = fraw.cast::<CSiftFstBuilder>();
            (*fb).rs = crate::bm25_engine::fst::sift_rs_fst_builder_new();
            (*fb).spool = fsp;
            (*w).fst = fb;
        }
        let s1 = alloc_dict_spool(pool, arena, &mut (*w).spool, eb);
        if s1 != SiftStatus::Ok {
            return s1;
        }
        let s2 = alloc_dict_spool(pool, arena, &mut (*w).idx, eb);
        if s2 != SiftStatus::Ok {
            return s2;
        }
        (*w).rs = sift_rs_dw_new(packed, pos2, fmt64, r3_seg_sw_tell(sw));
        (*w).drop_handle =
            rs_register_drop_handle(r3_host_mcxt_current(), (*w).rs.cast(), dw_drop_void);
        *out = w;
    }
    SiftStatus::Ok
}

/// Begins a dictionary writer (`sift_dict_writer_begin_fmt`).
///
/// # Safety
/// `sw` must be valid; `pool` and `arena` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_writer_begin_fmt(
    sw: *mut c_void,
    packed: bool,
    pos2: bool,
    fmt64: bool,
    pool: *mut c_void,
    arena: *mut c_void,
) -> *mut CSiftDictWriter {
    let mut w: *mut CSiftDictWriter = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st =
        unsafe { dict_writer_begin_status(sw, packed, pos2, fmt64, pool, arena, &mut w, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    w
}

pub(crate) unsafe fn dict_add_status(
    w: *mut CSiftDictWriter,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: adds one term entry via Rust dict driver.
    unsafe {
        sift_rs_dw_add(
            (*w).rs,
            w.cast(),
            &DW_OPS,
            term,
            len,
            info,
            r3_host_dict_max((*w).fmt64),
            dict_block_bytes_limit(),
            eb,
        )
    }
}

/// Adds a term to dictionary writer `w` (`sift_dict_add`).
///
/// # Safety
/// `w`, `term[..len]`, and `info` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_add(
    w: *mut CSiftDictWriter,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { dict_add_status(w, term, len, info, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// Returns count of non-inline slots written so far (`sift_dict_writer_nslots`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_writer_nslots(w: *const CSiftDictWriter) -> u32 {
    // SAFETY: `w` and `(*w).rs` are valid.
    unsafe { sift_rs_dw_nslots((*w).rs) }
}

/// Disables internal FST builder when an external FST spool will be adopted (`sift_dict_writer_external_fst`).
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_writer_external_fst(w: *mut CSiftDictWriter) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: validates precondition and aborts internal FST builder.
    let st = unsafe {
        if (*w).fst.is_null() || sift_rs_dw_nterms((*w).rs) != 0 {
            set_err(
                &mut eb,
                SiftStatus::ErrInvariant,
                "sift: external FST after dictionary entries",
            )
        } else {
            sift_fst_builder_abort((*w).fst);
            (*w).fst = ptr::null_mut();
            SiftStatus::Ok
        }
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// Adopts an externally built FST spool (`sift_dict_writer_adopt_fst`).
///
/// # Safety
/// `w` and `sp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_writer_adopt_fst(
    w: *mut CSiftDictWriter,
    sp: *mut c_void,
    estimate: u64,
) {
    // SAFETY: `w` is valid.
    unsafe {
        (*w).fst_spool = sp;
        (*w).fst_estimate = estimate;
    }
}

pub(crate) unsafe fn dict_writer_finish_status(
    w: *mut CSiftDictWriter,
    hdr: *mut CSiftSegHeaderData,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nterms: u64 = 0;
    let mut dict_len: u64 = 0;
    let mut idx_len: u64 = 0;
    let mut root_ptr: *const u64 = ptr::null();
    let mut root_n: u32 = 0;
    // SAFETY: finishes dict writer and streams dict/dictidx/dictroot/FST to `w->sw`.
    unsafe {
        let st = sift_rs_dw_finish(
            (*w).rs,
            w.cast(),
            &DW_OPS,
            dict_block_bytes_limit(),
            &mut nterms,
            &mut dict_len,
            &mut idx_len,
            &mut root_ptr,
            &mut root_n,
            eb,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        (*hdr).nterms = nterms;
        (*hdr).sections[SIFT_SEC_DICT].off = r3_seg_sw_tell((*w).sw);
        (*hdr).sections[SIFT_SEC_DICT].len = dict_len;
        let st1 = r3_seg_sw_write_spool((*w).sw, (*w).spool, eb);
        if st1 != SiftStatus::Ok {
            return st1;
        }
        (*hdr).sections[SIFT_SEC_DICTIDX].off = r3_seg_sw_tell((*w).sw);
        (*hdr).sections[SIFT_SEC_DICTIDX].len = idx_len;
        let st2 = r3_seg_sw_write_spool((*w).sw, (*w).idx, eb);
        if st2 != SiftStatus::Ok {
            return st2;
        }
        (*hdr).dictroot_off = r3_seg_sw_tell((*w).sw);
        (*hdr).dictroot_n = root_n;
        if root_n > 0 {
            let st3 = r3_pos_sw_write_try(
                (*w).sw,
                root_ptr.cast::<u8>(),
                (root_n as usize) * core::mem::size_of::<u64>(),
                eb,
            );
            if st3 != SiftStatus::Ok {
                return st3;
            }
        }
        if (*w).fmt64 {
            let empty = CSiftFstHeader {
                magic: SIFT_FST_MAGIC,
                version: SIFT_FST_VERSION,
                fst_bytes: 0,
            };
            if !(*w).fst_spool.is_null() && (*w).fst_estimate <= dict_len {
                let fhdr = CSiftFstHeader {
                    magic: SIFT_FST_MAGIC,
                    version: SIFT_FST_VERSION,
                    fst_bytes: r3_host_spool_len((*w).fst_spool),
                };
                let st4 = r3_pos_sw_write_try(
                    (*w).sw,
                    (&raw const fhdr).cast::<u8>(),
                    core::mem::size_of::<CSiftFstHeader>(),
                    eb,
                );
                if st4 != SiftStatus::Ok {
                    return st4;
                }
                let st5 = r3_seg_sw_write_spool((*w).sw, (*w).fst_spool, eb);
                if st5 != SiftStatus::Ok {
                    return st5;
                }
                (*w).fst_spool = ptr::null_mut();
            } else if !(*w).fst.is_null() && sift_fst_builder_bytes((*w).fst) <= dict_len {
                let fb = (*w).fst;
                (*w).fst = ptr::null_mut();
                // Seal and flush FST directly via status helpers.
                crate::bm25_engine::fst::sift_rs_fst_builder_seal((*fb).rs);
                let st4 = crate::bm25_engine::fst_api::fst_flush_chunk_status(fb, eb);
                let payload_len = crate::bm25_engine::fst::sift_rs_fst_builder_written((*fb).rs);
                if st4 != SiftStatus::Ok {
                    crate::bm25_engine::fst::sift_rs_fst_builder_drop((*fb).rs);
                    r3_host_pfree(fb.cast());
                    return st4;
                }
                let fhdr = CSiftFstHeader {
                    magic: SIFT_FST_MAGIC,
                    version: SIFT_FST_VERSION,
                    fst_bytes: payload_len,
                };
                let st5 = r3_pos_sw_write_try(
                    (*w).sw,
                    (&raw const fhdr).cast::<u8>(),
                    core::mem::size_of::<CSiftFstHeader>(),
                    eb,
                );
                let st6 = if st5 == SiftStatus::Ok {
                    r3_seg_sw_write_spool((*w).sw, (*fb).spool, eb)
                } else {
                    st5
                };
                crate::bm25_engine::fst::sift_rs_fst_builder_drop((*fb).rs);
                r3_host_pfree(fb.cast());
                if st6 != SiftStatus::Ok {
                    return st6;
                }
            } else {
                let st4 = r3_pos_sw_write_try(
                    (*w).sw,
                    (&raw const empty).cast::<u8>(),
                    core::mem::size_of::<CSiftFstHeader>(),
                    eb,
                );
                if st4 != SiftStatus::Ok {
                    return st4;
                }
            }
            if !(*w).fst.is_null() {
                sift_fst_builder_abort((*w).fst);
                (*w).fst = ptr::null_mut();
            }
            if !(*w).fst_spool.is_null() {
                r3_host_spool_close((*w).fst_spool);
                (*w).fst_spool = ptr::null_mut();
            }
        }
        rs_drop_handle_now((*w).drop_handle);
    }
    SiftStatus::Ok
}

/// Finishes dictionary writer `w` and populates `hdr` (`sift_dict_writer_finish`).
///
/// # Safety
/// `w` and `hdr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_writer_finish(
    w: *mut CSiftDictWriter,
    hdr: *mut CSiftSegHeaderData,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { dict_writer_finish_status(w, hdr, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}
