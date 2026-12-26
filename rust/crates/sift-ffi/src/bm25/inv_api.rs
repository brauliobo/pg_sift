//! Direct C-ABI entrypoints for `SiftInvBuf` (replaces `src/bm25/bridge/inv.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::SiftSegEntry;
use crate::bm25::SiftTermFreq;
#[cfg(not(feature = "host-embed"))]
use crate::bm25::inv::sift_rs_inv_build_space;
#[cfg(not(feature = "host-embed"))]
use crate::bm25::inv_driver::sift_rs_ib_admit;
use crate::bm25::inv_driver::{
    RsInvBuf, SiftInvHostOps, SiftSpillMetaC, sift_rs_ib_add, sift_rs_ib_drop, sift_rs_ib_f21,
    sift_rs_ib_fields, sift_rs_ib_fits, sift_rs_ib_full, sift_rs_ib_new, sift_rs_ib_spill,
    sift_rs_ib_stat, sift_rs_ib_write,
};
#[cfg(feature = "host-pg")]
use crate::bm25::inv_driver::{
    sift_rs_ib_after, sift_rs_ib_attrs, sift_rs_ib_lifecycle, sift_rs_ib_write_fits,
};
use crate::bm25::query_api::check_r3;
#[cfg(feature = "host-pg")]
use crate::r3_bm25_ffi::host::r3_host_pfree;
use crate::r3_bm25_ffi::host::{
    host_alloc_zero_checked, r3_host_alloc, r3_host_check_interrupts, r3_host_mcxt_create,
    r3_host_mcxt_delete, r3_host_mcxt_switch,
};
use crate::r3_bm25_ffi::runs::runs_api::run_new;
#[cfg(feature = "host-pg")]
use crate::r3_bm25_ffi::runs::runs_api::run_new_home;
use crate::r3_bm25_ffi::runs::{
    CBatch, CRunIO, CSiftRun, batch_pos_limit, io_put_rs, sift_rs_r3_batch_flush,
    sift_rs_r3_batch_put, sift_rs_r3_io_init_write, sift_rs_r3_run_finish, sift_rs_r3_run_sample,
};
use crate::r3_bm25_ffi::seg_abi::{CItemPointerData, CSiftScoreRef};
use crate::r3_bm25_ffi::writer::{
    CSiftSegmentWriter, sift_rs_r3_segw_add_docs_attrs, sift_rs_r3_segw_attrs,
    sift_rs_r3_segw_begin, sift_rs_r3_segw_begin_term, sift_rs_r3_segw_captured_attrs,
    sift_rs_r3_segw_end_term, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish, sift_segw_track,
};

const POOL_MAX_BLOCKS: u32 = 60_000;
#[cfg(not(feature = "host-embed"))]
const ALLOCSET_SMALL_MAXSIZE: usize = 8 * 1024;

/// Opaque `SiftInvBuf` allocated in parent `MemoryContext`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftInvBuf {
    pub parent: *mut c_void,
    pub rs: *mut RsInvBuf,
    pub drop_handle: *mut c_void,
    pub sw: *mut CSiftSegmentWriter,
    pub bt: *mut CBatch,
    pub io: *mut CRunIO,
}

use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_attr_src_try, r3_host_blob_max, r3_host_dict_max, r3_host_inv_pool_max,
    r3_host_inv_run_docs_limit, r3_host_seg_postings_knob,
};
#[cfg(feature = "host-pg")]
use crate::r3_bm25_ffi::host_ops::rs_drop_handle_now;
use crate::r3_bm25_ffi::host_ops::{r3_host_inv_check_reserve, rs_register_drop_handle};

#[inline]
fn tid_to_key(tid: *const CItemPointerData) -> u64 {
    // SAFETY: `tid` is a valid PG `ItemPointerData`.
    unsafe {
        let t = &*tid;
        let blk = t.block();
        (u64::from(blk) << 16) | u64::from(t.ip_posid)
    }
}

#[inline]
fn seg_postings_for(budget: usize) -> u64 {
    // SAFETY: reads testing knob and delegates to Rust sizing logic.
    let knob = unsafe { r3_host_seg_postings_knob() };
    crate::tbc_rest_ffi::bm25_runs::sift_rs_seg_postings(budget, knob)
}

unsafe extern "C" fn ib_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_ib_new`.
    unsafe { sift_rs_ib_drop(p.cast::<RsInvBuf>()) };
}

unsafe extern "C" fn inv_check_reserve_cb(
    ctx: *mut c_void,
    build_limit: usize,
    bytes: usize,
    rs_live: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    // SAFETY: delegates to host PG reserve check (no-op on embedded hosts).
    unsafe { r3_host_inv_check_reserve((*b).parent, build_limit, bytes, rs_live, eb) }
}

unsafe extern "C" fn inv_segw_add_docs_cb(
    ctx: *mut c_void,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    attrs: *const i64,
    nulls: *const u8,
    n: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    // SAFETY: direct Rust-to-Rust call into segment writer.
    unsafe { sift_rs_r3_segw_add_docs_attrs((*b).sw, keys, dl, fdl, attrs, nulls, n, eb) }
}

unsafe extern "C" fn inv_segw_begin_term_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    haspos: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    let mut pw: *mut c_void = ptr::null_mut();
    // SAFETY: direct Rust-to-Rust call into segment writer.
    unsafe {
        let st = sift_rs_r3_segw_begin_term((*b).sw, term.cast::<u8>(), len, &mut pw, eb);
        if st != SiftStatus::Ok {
            return st;
        }
        (*(*b).bt).pw = pw;
        (*(*b).bt).n = 0;
        (*(*b).bt).haspos = haspos;
    }
    SiftStatus::Ok
}

unsafe extern "C" fn inv_segw_put_postings_cb(
    ctx: *mut c_void,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    pos: *const u8,
    plen: *const u32,
    n: c_int,
    haspos: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    let mut off: usize = 0;
    for i in 0..(n.max(0) as usize) {
        // SAFETY: direct Rust-to-Rust call into `batch_put`.
        let st = unsafe {
            let rec = if pos.is_null() {
                ptr::null()
            } else {
                pos.add(off)
            };
            let rlen = if plen.is_null() { 0 } else { *plen.add(i) };
            let st =
                sift_rs_r3_batch_put((*b).bt, *keys.add(i), *tf.add(i), *dl.add(i), rec, rlen, eb);
            if haspos {
                off += rlen as usize;
            }
            st
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

unsafe extern "C" fn inv_segw_end_term_cb(ctx: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    // SAFETY: flushes batch and ends term directly in Rust.
    unsafe {
        let st = sift_rs_r3_batch_flush((*b).bt, eb);
        if st != SiftStatus::Ok {
            return st;
        }
        sift_rs_r3_segw_end_term((*b).sw, eb)
    }
}

unsafe extern "C" fn inv_run_sample_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    // SAFETY: direct Rust-to-Rust call into `run_sample`.
    unsafe { sift_rs_r3_run_sample((*b).io, term.cast::<u8>(), len, eb) }
}

unsafe extern "C" fn inv_run_put_cb(
    ctx: *mut c_void,
    data: *const u8,
    len: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = ctx.cast::<CSiftInvBuf>();
    // SAFETY: direct Rust-to-Rust call into `io_put_rs`.
    match unsafe { io_put_rs(&mut *(*b).io, data, len.max(0) as usize, eb) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

static INV_HOST_OPS: SiftInvHostOps = SiftInvHostOps {
    check_reserve: Some(inv_check_reserve_cb),
    check_interrupts: Some(r3_host_check_interrupts),
    segw_add_docs: Some(inv_segw_add_docs_cb),
    segw_begin_term: Some(inv_segw_begin_term_cb),
    segw_put_postings: Some(inv_segw_put_postings_cb),
    segw_end_term: Some(inv_segw_end_term_cb),
    run_sample: Some(inv_run_sample_cb),
    run_put: Some(inv_run_put_cb),
};

#[inline]
fn pool_max() -> u32 {
    // SAFETY: reads test knob or returns `POOL_MAX_BLOCKS`.
    let k = unsafe { r3_host_inv_pool_max() };
    if k > 0 { k } else { POOL_MAX_BLOCKS }
}

/// Creates a `SiftInvBuf` in `mcxt` (`sift_inv_create`).
///
/// # Safety
/// `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_create(
    budget: usize,
    mcxt: *mut c_void,
    positions: bool,
) -> *mut CSiftInvBuf {
    // SAFETY: allocates zeroed `CSiftInvBuf` in `mcxt`.
    let b = unsafe { host_alloc_zero_checked::<CSiftInvBuf>(mcxt) };
    // SAFETY: initializes `b` and registers drop callback on `mcxt`.
    unsafe {
        (*b).parent = mcxt;
        (*b).rs = sift_rs_ib_new(
            budget,
            positions,
            seg_postings_for(budget.min(2usize << 30)),
            r3_host_blob_max(false),
            pool_max(),
        );
        (*b).drop_handle = rs_register_drop_handle(mcxt, (*b).rs.cast(), ib_drop_void);
    }
    b
}

/// Frees `b` immediately (`sift_inv_free`).
///
/// # Safety
/// `b` must be valid and not reused after this call.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_free(b: *mut CSiftInvBuf) {
    // SAFETY: drops Rust buffer and frees `b`.
    unsafe {
        rs_drop_handle_now((*b).drop_handle);
        (*b).rs = ptr::null_mut();
        r3_host_pfree(b.cast());
    }
}

/// Switches `b` to Format 2.1 sizing (`sift_inv_f21`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_f21(b: *mut CSiftInvBuf, f21: bool) {
    // SAFETY: delegates to Rust inv driver.
    unsafe {
        let budget = sift_rs_ib_stat((*b).rs, 2);
        sift_rs_ib_f21(
            (*b).rs,
            f21,
            seg_postings_for(budget),
            r3_host_blob_max(f21),
        );
    }
}

/// Sets per-document field count on `b` (`sift_inv_fields`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_fields(b: *mut CSiftInvBuf, nfields: c_int) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust inv driver.
    let st = unsafe { sift_rs_ib_fields((*b).rs, nfields, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// Sets captured INCLUDE attribute layout on `b` (`sift_inv_attrs`).
///
/// # Safety
/// `b` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_attrs(b: *mut CSiftInvBuf, layout: u16) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust inv driver.
    let st = unsafe { sift_rs_ib_attrs((*b).rs, layout, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// Parks `b` (`sift_inv_park`).
///
/// # Safety
/// `b` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_park(b: *mut CSiftInvBuf) {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_lifecycle((*b).rs, 0, 0, 0) };
}

/// Unparks `b` (`sift_inv_unpark`).
///
/// # Safety
/// `b` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_unpark(b: *mut CSiftInvBuf) {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_lifecycle((*b).rs, 1, 0, 0) };
}

/// Sets build memory limit on `b` (`sift_inv_set_build_limit`).
///
/// # Safety
/// `b` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_set_build_limit(b: *mut CSiftInvBuf, bytes: usize, fill: usize) {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_lifecycle((*b).rs, 2, bytes, fill) };
}

/// Returns whether `b` is full (`sift_inv_full`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_full(b: *const CSiftInvBuf) -> bool {
    // SAFETY: `b` is valid.
    unsafe {
        let f21 = sift_rs_ib_stat((*b).rs, 6) != 0;
        sift_rs_ib_full(
            (*b).rs,
            pool_max(),
            r3_host_inv_run_docs_limit(),
            r3_host_dict_max(f21),
        )
    }
}

/// Returns whether a document with `(nterms, textlen)` fits `b` (`sift_inv_fits`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_fits(
    b: *const CSiftInvBuf,
    nterms: c_int,
    textlen: usize,
) -> bool {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_fits((*b).rs, nterms, textlen, pool_max()) }
}

/// Returns small-doc threshold of `b` (`sift_inv_small_doc`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_small_doc(b: *const CSiftInvBuf) -> usize {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_stat((*b).rs, 0) }
}

/// Returns whether `tid` sorts after the last buffered doc in `b` (`sift_inv_after`).
///
/// # Safety
/// `b` and `tid` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_after(b: *const CSiftInvBuf, tid: *const CItemPointerData) -> bool {
    // SAFETY: `b` and `tid` are valid.
    unsafe { sift_rs_ib_after((*b).rs, tid_to_key(tid)) }
}

/// Returns whether `b` holds zero documents (`sift_inv_empty`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_empty(b: *const CSiftInvBuf) -> bool {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_stat((*b).rs, 7) != 0 }
}

/// Returns live memory bytes held by `b` (`sift_inv_mem_bytes`).
///
/// # Safety
/// `b` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_mem_bytes(b: *const CSiftInvBuf) -> usize {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_stat((*b).rs, 8) }
}

/// Returns whether writing `b` directly fits `available` bytes (`sift_inv_write_fits`).
///
/// # Safety
/// `b` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_write_fits(b: *const CSiftInvBuf, available: usize) -> bool {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_write_fits((*b).rs, available) }
}

/// Returns minimum build space for `(fields, attrs)` (`sift_inv_build_space`).
#[cfg(not(feature = "host-embed"))]
pub(crate) fn sift_inv_build_space(fields: c_int, attrs: u16) -> usize {
    sift_rs_inv_build_space(fields, c_int::from(attrs & 0xff))
}

/// Returns spill space needed by `b` (`sift_inv_spill_space`).
///
/// # Safety
/// `b` must be valid.
#[cfg(not(feature = "host-embed"))]
pub(crate) unsafe fn sift_inv_spill_space(b: *const CSiftInvBuf) -> usize {
    // SAFETY: `b` is valid.
    unsafe { sift_rs_ib_stat((*b).rs, 1) }
}

/// Checks if `terms[..nterms]` can be admitted into `b` within `available` bytes (`sift_inv_admit`).
///
/// # Safety
/// `b` and `terms` must be valid.
#[cfg(not(feature = "host-embed"))]
pub(crate) unsafe fn sift_inv_admit(
    b: *const CSiftInvBuf,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    available: usize,
) -> bool {
    // SAFETY: `b` and `terms` are valid.
    unsafe {
        sift_rs_ib_admit(
            (*b).rs,
            terms,
            nterms,
            pool_max(),
            ALLOCSET_SMALL_MAXSIZE,
            available,
        )
    }
}

unsafe fn inv_add_common(
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
    resolve_first: bool,
) -> bool {
    let mut full = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust inv driver.
    let st = unsafe {
        let f21 = sift_rs_ib_stat((*b).rs, 6) != 0;
        sift_rs_ib_add(
            (*b).rs,
            b.cast(),
            &INV_HOST_OPS,
            tid_to_key(tid),
            terms,
            nterms,
            dl,
            attrs,
            nulls,
            resolve_first,
            pool_max(),
            r3_host_inv_run_docs_limit(),
            r3_host_dict_max(f21),
            &mut full,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    full
}

/// Adds a document with captured INCLUDE attributes to `b` (`sift_inv_add_attrs`).
///
/// # Safety
/// `b`, `tid`, `terms`, and `attrs` (when layout != 0) must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_add_attrs(
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
) -> bool {
    // SAFETY: delegates to `inv_add_common`.
    unsafe { inv_add_common(b, tid, terms, nterms, dl, attrs, nulls, false) }
}

/// Adds a document without attributes to `b` (`sift_inv_add`).
///
/// # Safety
/// `b`, `tid`, and `terms` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_add(
    b: *mut CSiftInvBuf,
    tid: *const CItemPointerData,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
) -> bool {
    // SAFETY: delegates to `inv_add_common`.
    unsafe { inv_add_common(b, tid, terms, nterms, dl, ptr::null(), 0, true) }
}

unsafe fn inv_write_tracked_inner(
    b: *mut CSiftInvBuf,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cxt: *mut c_void = ptr::null_mut();
    // SAFETY: creates temporary memory context under `b->parent`.
    let st = unsafe {
        r3_host_mcxt_create(
            (*b).parent,
            c"sift segment write".as_ptr(),
            false,
            &mut cxt,
            eb,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: switches into `cxt` and restores + deletes on every exit path.
    let old = unsafe { r3_host_mcxt_switch(cxt) };
    // SAFETY: writes buffered inverted data into a new segment inside `cxt`.
    let res = unsafe {
        let budget = sift_rs_ib_stat((*b).rs, 2);
        let nf = sift_rs_ib_stat((*b).rs, 3) as c_int;
        let layout = sift_rs_ib_stat((*b).rs, 4) as u16;
        let positions = sift_rs_ib_stat((*b).rs, 5) != 0;
        let mut sw: *mut CSiftSegmentWriter = ptr::null_mut();
        let st1 = sift_rs_r3_segw_begin(wt, seg_gen, ref_p, cxt, positions, budget, &mut sw, eb);
        if st1 != SiftStatus::Ok {
            st1
        } else {
            let mut attr_src: *mut c_void = ptr::null_mut();
            let st2 = if layout == 0 {
                r3_host_attr_src_try(wt, cxt, &mut attr_src, eb)
            } else {
                SiftStatus::Ok
            };
            if st2 != SiftStatus::Ok {
                st2
            } else {
                let mut bt_raw: *mut c_void = ptr::null_mut();
                let st3 = r3_host_alloc(
                    cxt,
                    core::mem::size_of::<CBatch>(),
                    true,
                    false,
                    &mut bt_raw,
                    eb,
                );
                if st3 != SiftStatus::Ok {
                    st3
                } else {
                    let bt = bt_raw.cast::<CBatch>();
                    (*bt).pos_limit = batch_pos_limit(budget);
                    let mut st4 = SiftStatus::Ok;
                    if !attr_src.is_null() {
                        st4 = sift_rs_r3_segw_attrs(sw, attr_src.cast(), eb);
                    } else if layout != 0 {
                        st4 = sift_rs_r3_segw_captured_attrs(sw, layout, eb);
                    }
                    if st4 == SiftStatus::Ok && nf != 0 {
                        st4 = sift_rs_r3_segw_fields(sw, nf, eb);
                    }
                    if st4 == SiftStatus::Ok {
                        sift_segw_track(sw, progress, arg);
                        (*b).sw = sw;
                        (*b).bt = bt;
                        st4 = sift_rs_ib_write((*b).rs, b.cast(), &INV_HOST_OPS, eb);
                        (*b).sw = ptr::null_mut();
                        (*b).bt = ptr::null_mut();
                    }
                    if st4 == SiftStatus::Ok {
                        st4 = sift_rs_r3_segw_finish(sw, entry, eb);
                    }
                    st4
                }
            }
        }
    };
    // SAFETY: restores caller's memory context and deletes `cxt`.
    unsafe {
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cxt);
    }
    res
}

/// Writes buffered inverted data directly to a segment with progress tracking (`sift_inv_write_tracked`).
///
/// # Safety
/// `b`, `wt`, `ref_p`, and `entry` must be valid.
pub(crate) unsafe fn sift_inv_write_tracked(
    b: *mut CSiftInvBuf,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to zero-Drop-on-exit helper.
    let st =
        unsafe { inv_write_tracked_inner(b, wt, seg_gen, ref_p, entry, progress, arg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// Writes buffered inverted data directly to a segment (`sift_inv_write`).
///
/// # Safety
/// `b`, `wt`, `ref_p`, and `entry` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_write(
    b: *mut CSiftInvBuf,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
) {
    // SAFETY: delegates to `sift_inv_write_tracked`.
    unsafe { sift_inv_write_tracked(b, wt, seg_gen, ref_p, entry, None, ptr::null_mut()) };
}

unsafe fn spill_to_inner(
    b: *mut CSiftInvBuf,
    run: *mut CSiftRun,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cx: *mut c_void = ptr::null_mut();
    // SAFETY: creates temporary spill context under `b->parent`.
    let st =
        unsafe { r3_host_mcxt_create((*b).parent, c"sift inv spill".as_ptr(), false, &mut cx, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: switches into `cx` and restores + deletes on every exit path.
    let old = unsafe { r3_host_mcxt_switch(cx) };
    // SAFETY: spills buffered inverted data to run inside `cx`.
    let res = unsafe {
        let mut io = MaybeUninit::<CRunIO>::zeroed().assume_init();
        let mut meta = SiftSpillMetaC::default();
        let budget = sift_rs_ib_stat((*b).rs, 2);
        let st1 = sift_rs_r3_io_init_write(&mut io, run, budget, eb);
        if st1 != SiftStatus::Ok {
            st1
        } else {
            (*b).io = &mut io;
            let st2 = sift_rs_ib_spill((*b).rs, b.cast(), &INV_HOST_OPS, &mut meta, eb);
            (*b).io = ptr::null_mut();
            if st2 != SiftStatus::Ok {
                st2
            } else {
                (*run).ndocs = u64::from(meta.ndocs);
                (*run).sum_dl = meta.sum_dl;
                if (*run).nfields > 0 {
                    let fdl_dst = run.add(1).cast::<u64>();
                    ptr::copy_nonoverlapping(
                        meta.sum_fdl.as_ptr(),
                        fdl_dst,
                        (*run).nfields as usize,
                    );
                }
                let st3 = sift_rs_r3_run_finish(run, &mut io, eb);
                if st3 == SiftStatus::Ok {
                    (*run).maxdf = meta.maxdf;
                    (*run).maxblob = meta.maxblob;
                    (*run).dict = meta.dict_bytes;
                }
                st3
            }
        }
    };
    // SAFETY: restores caller's memory context and deletes `cx`.
    unsafe {
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cx);
    }
    res
}

/// Spills `b` to a new sorted run (`sift_inv_spill`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inv_spill(b: *mut CSiftInvBuf) -> *mut CSiftRun {
    // SAFETY: allocates run header and spills into it.
    let run = unsafe {
        let nf = sift_rs_ib_stat((*b).rs, 3) as c_int;
        run_new((*b).parent, ptr::null_mut(), ptr::null_mut(), 0, 0, nf)
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to zero-Drop-on-exit helper.
    let st = unsafe { spill_to_inner(b, run, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    run
}

/// Spills `b` to a new sorted run in `home` (`sift_inv_spill_fileset`).
///
/// # Safety
/// `b` and `home` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_inv_spill_fileset(
    b: *mut CSiftInvBuf,
    home: *mut c_void,
) -> *mut CSiftRun {
    // SAFETY: allocates run header in `home` and spills into it.
    let run = unsafe {
        let nf = sift_rs_ib_stat((*b).rs, 3) as c_int;
        run_new_home((*b).parent, home.cast(), nf)
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to zero-Drop-on-exit helper.
    let st = unsafe { spill_to_inner(b, run, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    run
}
