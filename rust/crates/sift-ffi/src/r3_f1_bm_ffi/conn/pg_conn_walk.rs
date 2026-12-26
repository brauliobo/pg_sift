//! `SIFT_HOST_TRY`-guarded Format 1 connection journal walk hooks, public C
//! connection entrypoints, and `sift_f1_journal_ops` / `sift_f1_conn_ops` callbacks
//! (`src/host_pg/f1_leaf_a2.c` op 1).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::plan_pg_ffi::agg2_scope_keymap::{
    sift_keymap_hold, sift_keymap_member_hash, sift_keymap_release,
};
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_core_ffi::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::build::pg_build_ops::{pg_mem_assert_within, pg_mem_init_sub};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::conn::conn_driver::{
    sift_rs_conn_auto, sift_rs_conn_enable, sift_rs_conn_fill_srf, sift_rs_conn_find,
    sift_rs_conn_horizon, sift_rs_conn_inserted_rows, sift_rs_conn_leaves, sift_rs_conn_lifecycle,
};
use crate::r3_f1_bm_ffi::conn::fill_found::sift_rs_conn_found_proof;
use crate::r3_f1_bm_ffi::conn::pg_conn_ops::conn_rel_info;
use crate::r3_f1_bm_ffi::conn::{
    ConnTombRecC, SIFT_CONN_NO_JOURNAL, SIFT_CONN_NOT_COMPLETE, SIFT_CONN_OK, SIFT_CONN_SNAPSHOT,
    SiftConnGenC, SiftConnKeysC, SiftConnStampC, SiftConnTagsC, sift_rs_conn_changed,
    sift_rs_conn_gen, sift_rs_conn_tags, sift_rs_conn_take, sift_rs_conn_vouches,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3_infallible, cur_mcxt, dir_read_snap, mcxt_create, mcxt_delete, rel_meta_info, xid_op,
};
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on;
use crate::r3_f1_bm_ffi::root::supersede::tombs_flush_impl;
use crate::r3_f1_bm_ffi::root::tomblog::col_log_impl;
use crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_ok_log;
use crate::r3_f1_ct_ffi::core_f1_tomb_ext_abi::tomb_peek_keys_rs;
use crate::r3_f1_ct_ffi::core_tomb_abi::{CSiftTombKeyWalk, CSiftTombKeys, CSiftTombLog};
use crate::r3_f1_ct_ffi::core_tomb_iter::{
    sift_rs_f1_tomb_key_begin, sift_rs_f1_tomb_key_next, sift_tomb_key_end,
};
use crate::r3_f1_ct_ffi::core_tomb_journal::{
    CSiftJournalWalk, sift_rs_f1_journal_begin, sift_rs_f1_journal_next,
};
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_xid_state;
use crate::r3_f1_ws_ffi::amscan::pg_ops::status_from_res;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_summary;
use sift_abi::ffi::CSiftTomb;

use crate::r3_f1_bm_ffi::conn::pg_conn_ops::{SIFT_TOMB_KEYS_KEY, SIFT_TOMB_KEYS_TAGATT_SHIFT};
use crate::r3_f1_bm_ffi::track::SIFT_XID_ABORTED;

struct ConnWalkHandle {
    cx: *mut HostMemCtx,
    relid: u32,
    walk: CSiftTombKeyWalk,
    pages: *mut CSiftJournalWalk,
    mt: SiftMemTrackerC,
    i: u64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_conn_journal_info(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    why_out: *mut c_int,
    lineage_out: *mut u64,
    trim_out: *mut u32,
    tagatt_out: *mut i16,
    snap_xmin_out: *mut u32,
    next_xid_out: *mut u32,
    log_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let im = unsafe { rel_meta_info(index)? };
        let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
        unsafe { sift_errctx_push(&mut ctx, im.oid) };
        let inner = (|| -> Result<(), SiftError> {
            let mut rsi = SiftF1APgReq::sub(1).i(1, 2).i(2, 5).p(0, snap);
            unsafe { f1a2_try(1, &mut rsi)? };
            let (snap_xmin, is_mvcc, is_ser) = (rsi.u32s[0], rsi.b[0], rsi.b[1]);
            let next_xid = unsafe { xid_op(3)? };
            unsafe {
                *why_out = SIFT_CONN_OK;
                *lineage_out = 0;
                *trim_out = 0;
                *tagatt_out = 0;
                *snap_xmin_out = snap_xmin;
                *next_xid_out = next_xid;
                *log_out = ptr::null_mut();
            }
            if !is_mvcc || is_ser || snap_xmin < 3 {
                unsafe { *why_out = SIFT_CONN_SNAPSHOT };
                return Ok(());
            }
            let log_p = if unsafe { sift_col_track_on(index) } {
                col_log_impl(index, false)?
            } else {
                ptr::null_mut()
            };
            if log_p.is_null() {
                unsafe { *why_out = SIFT_CONN_NO_JOURNAL };
                return Ok(());
            }
            let log = unsafe { &*log_p.cast::<CSiftTombLog>() };
            if !log.keys_cover || log.keys.lineage == 0 {
                unsafe { *why_out = SIFT_CONN_NO_JOURNAL };
                return Ok(());
            }
            let mut ok_log = false;
            let mut eb2 = SiftErrBuf::zeroed();
            check_host_st(
                unsafe {
                    sift_rs_col_track_ok_log(index, heap, snap, log_p, &mut ok_log, &mut eb2)
                },
                &eb2,
            )?;
            if !ok_log {
                unsafe { *why_out = SIFT_CONN_NOT_COMPLETE };
            } else {
                unsafe {
                    *lineage_out = log.keys.lineage;
                    *trim_out = log.keys.trim;
                    *tagatt_out = (log.keys.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i16;
                    *log_out = log_p;
                }
            }
            Ok(())
        })();
        unsafe { sift_errctx_pop(&mut ctx) };
        inner
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn sift_r3_conn_gen_of(
    index: *mut c_void,
    gen_out: *mut SiftConnGenC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let im = unsafe { rel_meta_info(index)? };
        let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
        unsafe { sift_errctx_push(&mut ctx, im.oid) };
        let inner = (|| -> Result<(), SiftError> {
            tombs_flush_impl()?;
            let (snap, _, _, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 0, false, false)? };
            let mut k = CSiftTombKeys::default();
            let mut n = 0u64;
            let mut cov = false;
            let mut eb2 = SiftErrBuf::zeroed();
            let st = unsafe {
                tomb_peek_keys_rs(index, snap.cast(), &mut k, &mut n, &mut cov, &mut eb2)
            };
            if !snap.is_null() {
                unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
            }
            check_host_st(st, &eb2)?;
            unsafe {
                *gen_out = SiftConnGenC {
                    lineage: k.lineage,
                    records: n,
                    trim: k.trim,
                    _pad: 0,
                };
                *ok_out = cov && k.lineage != 0;
            }
            Ok(())
        })();
        unsafe { sift_errctx_pop(&mut ctx) };
        inner
    })();
    status_from_res(res, err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_conn_walk_begin(
    index: *mut c_void,
    log: *mut c_void,
    xmin: u32,
    adds: bool,
    tags: *const SiftConnTagsC,
    tagatt: i16,
    walk_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let im = unsafe { rel_meta_info(index)? };
        let walkcx = unsafe { mcxt_create(cur_mcxt(), c"sift key journal walk", true)? };
        let mut h = Box::new(ConnWalkHandle {
            cx: walkcx,
            relid: im.oid,
            walk: unsafe { core::mem::zeroed() },
            pages: ptr::null_mut(),
            mt: SiftMemTrackerC::default(),
            i: 0,
        });
        let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
        unsafe { sift_errctx_push(&mut ctx, im.oid) };
        let inner = (|| -> Result<(), SiftError> {
            unsafe { pg_mem_init_sub(&mut h.mt, c"col_conn_changed", walkcx, 32 * 1024)? };
            let mut eb2 = SiftErrBuf::zeroed();
            if !tags.is_null() || adds {
                let page_tags = if !tags.is_null() {
                    let t = unsafe { &*tags };
                    if t.fill.is_none() && !t.all && t.att == tagatt {
                        t.page_tags.as_ptr()
                    } else {
                        ptr::null()
                    }
                } else {
                    ptr::null()
                };
                check_host_st(
                    unsafe {
                        sift_rs_f1_journal_begin(
                            index,
                            log.cast(),
                            xmin,
                            page_tags,
                            walkcx.cast(),
                            &mut h.pages,
                            &mut eb2,
                        )
                    },
                    &eb2,
                )?;
            } else {
                let full_log = col_log_impl(index, true)?;
                check_host_st(
                    unsafe {
                        sift_rs_f1_tomb_key_begin(
                            &mut h.walk,
                            full_log.cast(),
                            SIFT_TOMB_KEYS_KEY,
                            walkcx.cast(),
                            &mut eb2,
                        )
                    },
                    &eb2,
                )?;
            }
            Ok(())
        })();
        unsafe { sift_errctx_pop(&mut ctx) };
        if let Err(e) = inner {
            unsafe { mcxt_delete(walkcx) };
            return Err(e);
        }
        unsafe { *walk_out = Box::into_raw(h).cast() };
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn sift_r3_conn_walk_next(
    walk: *mut c_void,
    rec_out: *mut ConnTombRecC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let h = unsafe { &mut *walk.cast::<ConnWalkHandle>() };
        let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
        unsafe { sift_errctx_push(&mut ctx, h.relid) };
        let mut rec_p: *const CSiftTomb = ptr::null();
        let mut eb2 = SiftErrBuf::zeroed();
        let st = if !h.pages.is_null() {
            unsafe { sift_rs_f1_journal_next(h.pages, &mut rec_p, &mut eb2) }
        } else {
            unsafe { sift_rs_f1_tomb_key_next(&mut h.walk, &mut rec_p, &mut eb2) }
        };
        unsafe { sift_errctx_pop(&mut ctx) };
        check_host_st(st, &eb2)?;
        if rec_p.is_null() {
            unsafe { *has_out = false };
        } else {
            let idx = h.i;
            h.i += 1;
            if (idx & 1023) == 0 {
                unsafe { pg_mem_assert_within(&mut h.mt)? };
            }
            let r = unsafe { &*rec_p };
            unsafe {
                *rec_out = ConnTombRecC {
                    succ: r.succ,
                    xid: r.xid,
                    flags: r.flags,
                    kind: r.kind as u8,
                    _pad: 0,
                };
                *has_out = true;
            }
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn sift_r3_conn_walk_end(walk: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    if !walk.is_null() {
        let mut h = unsafe { Box::from_raw(walk.cast::<ConnWalkHandle>()) };
        if h.pages.is_null() {
            unsafe { sift_tomb_key_end(&mut h.walk) };
        }
        unsafe { mcxt_delete(h.cx) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_xid_aborted(
    xid: u32,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_xid_state(xid) == SIFT_XID_ABORTED as u32 };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_tags_fill_cb(
    tags: *mut SiftConnTagsC,
    _index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1).i(1, 2).i(2, 7).p(0, tags.cast());
    status_from_res(unsafe { f1a2_try(1, &mut r) }, err)
}

pub(crate) unsafe fn sift_r3_conn_keymap_hashes(
    km: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    words_out: *mut i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: holds keymap while computing member hashes for `nkeys`.
    unsafe {
        sift_keymap_hold(km.cast());
        for i in 0..nkeys as usize {
            *words_out.add(i) = sift_keymap_member_hash(km.cast(), *keys.add(i)) as i64;
        }
        sift_keymap_release(km.cast());
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_wbuf_rows(
    index: *mut c_void,
    e: *const SiftSegEntry,
    is_wbuf_out: *mut bool,
    rows_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut rwb = SiftF1APgReq::sub(10).p(1, e.cast_mut().cast());
        unsafe { call3_infallible(0, &mut rwb) };
        let is_wb = rwb.b[0];
        let mut rows = 0u64;
        if is_wb {
            let mut pages = 0u64;
            let mut eb2 = SiftErrBuf::zeroed();
            check_host_st(
                unsafe { sift_rs_cwbuf_summary(index, e.cast(), &mut rows, &mut pages, &mut eb2) },
                &eb2,
            )?;
        }
        unsafe {
            *is_wbuf_out = is_wb;
            *rows_out = rows;
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn sift_r3_conn_stamp_inserted_since(
    st: *const SiftConnStampC,
    horizon: u32,
    inserted_out: *mut u64,
) -> bool {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 2)
        .i(2, 3)
        .p(0, st.cast_mut().cast())
        .u(0, horizon);
    if unsafe { f1a2_try(1, &mut r) }.is_err() {
        return false;
    }
    unsafe { *inserted_out = r.u64s[0] };
    r.b[0]
}

pub(crate) unsafe fn sift_r3_conn_register_drop(
    mcxt: *mut HostMemCtx,
    state: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_host_mcxt_register_cb(mcxt, drop_fn, state, err) }
}

pub(crate) unsafe fn sift_r3_conn_scan_keys(
    parent: *mut c_void,
    key: i16,
    snap: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, i64, i64),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 2)
        .i(2, 6)
        .p(0, parent)
        .i(3, i32::from(key))
        .p(1, snap)
        .p(2, cb as usize as *mut c_void)
        .p(3, arg);
    status_from_res(unsafe { f1a2_try(1, &mut r) }, err)
}

/* ---- Public C connection entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_inserted_rows(
    _heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
) -> u64 {
    let mut out = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_inserted_rows(index, stamp, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_resolve(heap: *mut c_void, index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_conn_lifecycle(0, heap, index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_start(heap: *mut c_void, index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_conn_lifecycle(1, heap, index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_alter(index: *mut c_void) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_lifecycle(2, ptr::null_mut(), index, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_leaves(
    index: *mut c_void,
    defs: *mut SiftColDef,
    n: c_int,
    max: c_int,
    found: *mut c_int,
    nconn: *mut c_int,
) -> c_int {
    let mut out = n;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_leaves(index, defs, n, max, found, nconn, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_find(
    heap: *mut c_void,
    index: *mut c_void,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
    found: *mut c_int,
    parent_index: *mut u32,
) -> c_int {
    let mut out = -1;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_find(
                heap,
                index,
                fk,
                parent_relid,
                parent_key,
                found,
                parent_index,
                &mut out,
                eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_auto(heap: *mut c_void, index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_conn_auto(heap, index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_enable(
    heap: *mut c_void,
    index: *mut c_void,
    read_after: bool,
    tag_att: i16,
) -> u64 {
    let mut out = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_enable(heap, index, read_after, tag_att, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_horizon(index: *mut c_void) -> u32 {
    let mut out = 0u32;
    unsafe { pg_rs_call(index, |eb| sift_rs_conn_horizon(index, &mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_tags(
    att: i16,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
) -> *mut SiftConnTagsC {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_conn_tags(att, keys, nkeys, km, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_take(
    heap: *mut c_void,
    index: *mut c_void,
    resolve: *mut c_void,
    stamp: *mut SiftConnStampC,
    gen_out: *mut SiftConnGenC,
) -> c_int {
    let mut out = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_take(heap, index, resolve, stamp, gen_out, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_gen(index: *mut c_void, gen_out: *mut SiftConnGenC) -> bool {
    let mut out = false;
    unsafe { pg_rs_call(index, |eb| sift_rs_conn_gen(index, gen_out, &mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_vouches(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
) -> c_int {
    let mut out = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_vouches(heap, index, stamp, snap, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_conn_changed_by(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    adds: bool,
    tags: *mut SiftConnTagsC,
    out: *mut SiftConnKeysC,
) -> c_int {
    let mut res = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_changed(
                heap, index, stamp, snap, cap, adds, 0, tags, out, &mut res, eb,
            )
        });
    }
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_changed(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    heap_rows: bool,
    out: *mut SiftConnKeysC,
) -> c_int {
    let mut res = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_changed(
                heap,
                index,
                stamp,
                snap,
                cap,
                false,
                i32::from(heap_rows),
                ptr::null_mut(),
                out,
                &mut res,
                eb,
            )
        });
    }
    res
}

/* ---- Vtable entrypoints wired into `f1_leaf_a2.c` ops tables ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_jops_take(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    stamp: *mut SiftConnStampC,
) -> c_int {
    unsafe { sift_conn_take(heap, index, snap, stamp, ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_jops_state(
    index: *mut c_void,
    lineage: *mut u64,
    records: *mut u64,
) -> bool {
    let mut g = SiftConnGenC {
        lineage: 0,
        records: 0,
        trim: 0,
        _pad: 0,
    };
    if !unsafe { sift_conn_gen(index, &mut g) } {
        return false;
    }
    unsafe {
        *lineage = g.lineage;
        *records = g.records;
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_jops_alter(_heap: *mut c_void, index: *mut c_void) {
    unsafe { sift_conn_alter(index) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_jops_fill(index: *mut c_void, fcinfo: *mut c_void) -> usize {
    unsafe { pg_rs_call(index, |eb| sift_rs_conn_fill_srf(index, fcinfo, eb)) };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_cops_conn(
    heap: *mut c_void,
    index: *mut c_void,
    fk: i16,
    parent: u32,
    key: i16,
    parent_index: *mut u32,
) -> c_int {
    let mut leaf = 0;
    unsafe { sift_conn_find(heap, index, fk, parent, key, &mut leaf, parent_index) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_cops_proof(
    index: *mut c_void,
    c: c_int,
    oldest: *mut SiftConnStampC,
    clean: *mut bool,
) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_conn_found_proof(index, c, oldest, clean, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_found_leaf(
    index: *mut c_void,
    lay: *const SiftSrcLayoutC,
    attno: c_int,
) -> *const SiftSrcLeafC {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(index, |eb| {
            crate::ffi_guard!(eb, {
                let mut ra = SiftF1APgReq::sub(0).i(1, 1).i(2, 5).i(3, attno);
                f1a2_try(1, &mut ra)?;
                let c = ra.i32s[3];
                let cr = conn_rel_info(index)?;
                if c < 0 || c >= cr.i32s[4] {
                    let im = rel_meta_info(index)?;
                    return Err(SiftError::Invariant {
                        msg: format!(
                            "index {} has no connection {c} to read the found flag of",
                            im.oid
                        ),
                    });
                }
                let idx = *cr.p[1].cast::<c_int>().add(c as usize);
                out = (*lay).leaf.add(idx as usize);
                Ok(())
            })
        });
    }
    out
}
