//! Live C-ABI cutover for `src/col/am/rel.c`, backed by `sift-col-am::rel`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_pg_base::host_result;
use std::collections::HashMap;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::col::api::SiftColSchema;
use crate::common::{SIFT_META_QUARANTINED, cstr_bytes};
use crate::host::{quar_host_view as sift_quar_host_view, sift_quar_table};
use crate::types::sift_quar_local;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_core::sys::runtime::quarantine::CQuarShmView;

#[derive(Copy, Clone, Debug)]
struct PlanRelEntry {
    inval: u64,
    cid: u32,
    rel: *const c_void,
}

const REL_CACHE_MAX: usize = 64;

#[derive(Debug, Default)]
struct PlanCacheState {
    leaf_plan_seq: u64,
    plan_memo: *mut HostMemCtx,
    plan_rels_epoch: u64,
    plan_rels: HashMap<u32, PlanRelEntry>,
    rel_cache_cx: *mut HostMemCtx,
    rel_cache_inval: u64,
    rel_cache_cid: u32,
    rel_cache_quar_gen: u64,
    rel_cache_dirty: bool,
    rel_cache_in_plan_used: bool,
    rel_cache: HashMap<u32, *const c_void>,
    cache_cx: *mut HostMemCtx,
    cache_seq: u64,
    last_inval: u64,
    last_cid: u32,
    last_xmin: u32,
    last_xmax: u32,
    last_xcnt: u32,
}

/// Returns `(any_active, shm_generation)` for quarantine state in O(1) without locks.
fn quarantine_state() -> (bool, u64) {
    // SAFETY: backend is single-threaded; `sift_quar_local` is fixed-size BSS (`[CQuarEntry; 8]`).
    let local_any = unsafe {
        let local = ptr::addr_of!(sift_quar_local);
        let mut hit = false;
        for i in 0..8 {
            if (*local)[i].used {
                hit = true;
                break;
            }
        }
        hit
    };
    // SAFETY: `sift_quar_table` returns null or the attached `QuarShm` pointer without throwing.
    let q = unsafe { sift_quar_table() };
    if q.is_null() {
        return (local_any, 0);
    }
    let mut v = MaybeUninit::<CQuarShmView>::zeroed();
    // SAFETY: fills view pointers from valid `QuarShm`.
    unsafe { sift_quar_host_view(q, v.as_mut_ptr()) };
    // SAFETY: `v` was initialized by `sift_quar_host_view`.
    let v = unsafe { v.assume_init() };
    // SAFETY: `active_count`, `nspill`, and `generation` are valid atomic fields in `QuarShm`.
    let (act, nsp, gen_num) = unsafe {
        (
            (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.generation.cast::<AtomicU64>()).load(Ordering::Relaxed),
        )
    };
    (local_any || act != 0 || nsp != 0, gen_num)
}

thread_local! {
    static PLAN_STATE: RefCell<PlanCacheState> = RefCell::new(PlanCacheState::default());
}

use sift_pg_col::am::predicate_values::{
    sift_r3_rel_desc_attname, sift_r3_rel_present_layouts_try,
};
use sift_pg_col::am::relation_schema::{
    sift_r3_rel_build_with_try, sift_r3_rel_cache_snap_state, sift_r3_rel_create_cache_memo_try,
    sift_r3_rel_create_plan_memo_try, sift_r3_rel_oid_format_try, sift_r3_rel_private_try,
    sift_r3_rel_rekey_run_try, sift_r3_rel_set_status_flags, sift_r3_rel_stored_layout_try,
};

unsafe extern "C" {
    static mut am_leaf_plan: u64;
}

/// Pure-Rust implementation of `sift_cschema_same_leaves`.
///
/// # Safety
/// `old`, `cur`, and `desc` must be valid PG/Sift pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cschema_same_leaves(
    old: *const SiftColSchema,
    cur: *const SiftColSchema,
    desc: *mut c_void,
) -> bool {
    if old.is_null() || cur.is_null() {
        return false;
    }
    // SAFETY: `old` and `cur` are non-null schema pointers.
    let (os, cs) = unsafe { (&*old, &*cur) };
    if os.ncols != cs.ncols || os.ncols < 0 {
        return false;
    }
    let ncols = cs.ncols as usize;
    if ncols == 0 {
        return true;
    }
    // SAFETY: `cols` has `ncols` entries.
    let (ocols, ccols) = unsafe {
        (
            core::slice::from_raw_parts(os.cols, ncols),
            core::slice::from_raw_parts(cs.cols, ncols),
        )
    };
    for i in 0..ncols {
        let a: &SiftColDef = &ocols[i];
        let b: &SiftColDef = &ccols[i];
        if a.id != b.id
            || a.parent != b.parent
            || a.kind != b.kind
            || a.store != b.store
            || a.flags != b.flags
            || a.attno != b.attno
            || a.col_type != b.col_type
            || a.scale != b.scale
            || a.lanes != b.lanes
            || a.lane != b.lane
        {
            return false;
        }
        // SAFETY: `path` pointers are valid NUL-terminated C strings.
        let (ap, bp) = unsafe { (cstr_bytes(a.path), cstr_bytes(b.path)) };
        if ap != bp {
            let name: &[u8] = if b.attno > 0 {
                // SAFETY: `desc` is a valid PG `TupleDesc` and `b.attno` is 1-based.
                unsafe { cstr_bytes(sift_r3_rel_desc_attname(desc, c_int::from(b.attno))) }
            } else {
                b""
            };
            if !bp.starts_with(name) {
                return false;
            }
            let tail = bp.len() - name.len();
            if ap.len() <= tail || ap[ap.len() - tail..] != bp[name.len()..] {
                return false;
            }
        }
    }
    true
}

/// Builds a `SiftColRel` selecting the presence layout matching the stored metapage hash.
///
/// # Safety
/// `index`, `mcxt`, `out_rel`, and `err` must be valid pointers.
pub unsafe fn sift_rs_col_build_rel(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    out_rel: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let mut layouts = [0u32; 3];
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_rel_present_layouts_try(index, layouts.as_mut_ptr()) };
            let mut r = ptr::null_mut();
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            let mut r_hash = sift_pg_base::guard::host_out(0u32, |output, eb| unsafe {
                sift_r3_rel_build_with_try(index, mcxt, layouts[0], &mut r, output, eb)
            })?;
            let mut stored = false;
            let mut hash = 0u32;
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            let flags = sift_pg_base::guard::host_out(0u32, |output, eb| unsafe {
                sift_r3_rel_stored_layout_try(index, r.cast(), &mut stored, &mut hash, output, eb)
            })?;
            if stored && r_hash != hash && (layouts[0] != layouts[1] || layouts[0] != layouts[2]) {
                for i in 1..3 {
                    if layouts[i] == layouts[0] || (i == 2 && layouts[2] == layouts[1]) {
                        continue;
                    }
                    let mut o = ptr::null_mut();
                    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                    let o_hash = sift_pg_base::guard::host_out(0u32, |output, eb| unsafe {
                        sift_r3_rel_build_with_try(index, mcxt, layouts[i], &mut o, output, eb)
                    })?;
                    if o_hash == hash {
                        r = o;
                        r_hash = o_hash;
                        break;
                    }
                }
            }
            let stale = stored && r_hash != hash;
            let out_flag = stored && (flags & SIFT_META_QUARANTINED) != 0;
            // SAFETY: sets boolean fields on freshly built `SiftColRel`.
            unsafe { sift_r3_rel_set_status_flags(r.cast(), stale, out_flag) };
            // SAFETY: caller provides writable `out_rel`.
            unsafe { *out_rel = r };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Entrypoint for `sift_col_rekey`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_rekey(
    index: *mut HostRel,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
    out_rekeyed: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    let rekeyed = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        sift_r3_rel_rekey_run_try(index, attno, from, to, output, eb)
    })?;
    // SAFETY: caller provides writable `out_rekeyed`.
    unsafe { *out_rekeyed = rekeyed };
    Ok(())
}

/// Entrypoint for `sift_col_index_oid_format` and `sift_col_index_oid_engine`.
///
/// # Safety
/// `out_major` must be valid writable pointers.
pub unsafe fn sift_rs_col_oid_format(
    indexoid: u32,
    serving: bool,
    out_major: *mut u16,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    let major = sift_pg_base::guard::host_out(0u16, |output, eb| unsafe {
        sift_r3_rel_oid_format_try(indexoid, serving, output, eb)
    })?;
    // SAFETY: caller provides writable `out_major`.
    unsafe { *out_major = major };
    Ok(())
}

/// Reset callback invoked when PG deletes/resets the planning memo context.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_plan_memo_reset(_arg: *mut c_void) {
    PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.plan_memo = ptr::null_mut();
        st.plan_rels.clear();
        st.plan_rels_epoch = 0;
        st.rel_cache_in_plan_used = false;
    });
    // SAFETY: backend is single-threaded; matches `src/col/am/rel.c`.
    unsafe { am_leaf_plan = 0 };
}

/// Pure-Rust `sift_col_plan_begin`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_plan_begin() -> bool {
    // SAFETY: backend is single-threaded.
    if unsafe { am_leaf_plan } != 0 {
        return false;
    }
    PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.leaf_plan_seq = st.leaf_plan_seq.wrapping_add(1);
        // SAFETY: backend is single-threaded.
        unsafe { am_leaf_plan = st.leaf_plan_seq };
    });
    true
}

/// Entrypoint for `sift_col_plan_end`.
///
/// # Safety
/// `err` must be writable.
pub unsafe fn sift_rs_col_plan_end(started: bool) -> Result<(), sift_host::SiftError> {
    if !started {
        return Ok(());
    }
    // SAFETY: backend is single-threaded.
    unsafe { am_leaf_plan = 0 };
    let (cx, dirty_rel_cx) = PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.rel_cache_in_plan_used = false;
        let dcx = if st.rel_cache_dirty {
            st.rel_cache_cx
        } else {
            ptr::null_mut()
        };
        (st.plan_memo, dcx)
    });
    if !cx.is_null() {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { host_result!(sift_r3_rel_delete_mcxt_try(cx)) }?;
    }
    if !dirty_rel_cx.is_null() {
        // SAFETY: host callback resets persistent relcache memo outside any active plan.
        unsafe { host_result!(sift_r3_rel_reset_mcxt_try(dirty_rel_cx)) }?;
        PLAN_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.rel_cache.clear();
            st.rel_cache_dirty = false;
        });
    }
    Ok(())
}

fn plan_memo_impl() -> Result<(*mut HostMemCtx, u64), sift_host::SiftError> {
    // SAFETY: backend is single-threaded.
    let plan = unsafe { am_leaf_plan };
    if plan == 0 {
        return Ok((ptr::null_mut(), 0));
    }
    let existing = PLAN_STATE.with(|cell| cell.borrow().plan_memo);
    if !existing.is_null() {
        return Ok((existing, plan));
    }
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_r3_rel_create_plan_memo_try(output, eb)
    })?;
    PLAN_STATE.with(|cell| {
        cell.borrow_mut().plan_memo = cx;
    });
    Ok((cx, plan))
}

/// Entrypoint for `sift_col_plan_memo`.
///
/// # Safety
/// `plan_out`, `cx_out`, and `err` must be valid writable pointers.
pub unsafe fn sift_rs_col_plan_memo(
    plan_out: *mut u64,
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let (cx, plan) = plan_memo_impl()?;
            if !cx.is_null() && !plan_out.is_null() {
                // SAFETY: caller provides writable `plan_out`.
                unsafe { *plan_out = plan };
            }
            // SAFETY: caller provides writable `cx_out`.
            unsafe { *cx_out = cx };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Entrypoint for `sift_col_plan_cache_memo`.
///
/// # Safety
/// `epoch_out`, `cx_out`, and `err` must be valid writable pointers.
pub unsafe fn sift_rs_col_plan_cache_memo(
    epoch_out: *mut u64,
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let mut inval = 0u64;
            let mut cid = 0u32;
            let mut xmin = 0u32;
            let mut xmax = 0u32;
            let mut xcnt = 0u32;
            // SAFETY: reads backend globals and active snapshot fields (non-throwing).
            unsafe {
                sift_r3_rel_cache_snap_state(&mut inval, &mut cid, &mut xmin, &mut xmax, &mut xcnt);
            }
            let (mut cx, need_reset) = PLAN_STATE.with(|cell| {
                let st = cell.borrow();
                let changed = !st.cache_cx.is_null()
                    && (st.last_inval != inval
                        || st.last_cid != cid
                        || st.last_xmin != xmin
                        || st.last_xmax != xmax
                        || st.last_xcnt != xcnt);
                (st.cache_cx, changed)
            });
            if cx.is_null() {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { host_result!(sift_r3_rel_create_cache_memo_try(&mut cx)) }?;
                PLAN_STATE.with(|cell| {
                    cell.borrow_mut().cache_cx = cx;
                });
            } else if need_reset {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { host_result!(sift_r3_rel_reset_mcxt_try(cx)) }?;
                PLAN_STATE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.cache_seq = st.cache_seq.wrapping_add(1);
                });
            }
            let epoch = PLAN_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.cache_seq == 0 {
                    st.cache_seq = 1;
                }
                st.last_inval = inval;
                st.last_cid = cid;
                st.last_xmin = xmin;
                st.last_xmax = xmax;
                st.last_xcnt = xcnt;
                st.cache_seq
            });
            // SAFETY: caller provides writable `epoch_out` and `cx_out`.
            unsafe {
                *epoch_out = epoch;
                *cx_out = cx;
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Entrypoint for `sift_col_plan_rel` backed by Rust `HashMap`.
///
/// # Safety
/// `index`, `out_rel` must be valid pointers.
pub unsafe fn sift_rs_col_plan_rel(
    index: *mut HostRel,
    out_rel: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: reads `RelationGetRelid(index)` and backend cache state (non-throwing).
    let (oid, inval, cid) = unsafe {
        let oid = sift_cpg_rel_oid(index);
        let mut inval = 0u64;
        let mut cid = 0u32;
        let mut dummy = 0u32;
        sift_r3_rel_cache_snap_state(&mut inval, &mut cid, &mut dummy, &mut dummy, &mut dummy);
        (oid, inval, cid)
    };
    // Fast path: persistent cross-query cache keyed by `(oid, inval, cid, quar_gen)`.
    // Bypassed whenever any index is quarantined so out-of-service transitions are never
    // masked by a cached `SiftColRel`. Resetting only occurs when no pointer from
    // `rel_cache_cx` has been handed out in the current plan.
    let (quar_active, quar_gen) = quarantine_state();
    // SAFETY: backend is single-threaded.
    let in_plan = unsafe { am_leaf_plan } != 0;
    let (hit, need_init, need_reset, can_store) = PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if quar_active {
            if !st.rel_cache_cx.is_null() && !st.rel_cache.is_empty() {
                if !in_plan || !st.rel_cache_in_plan_used {
                    return (None, false, true, false);
                }
                st.rel_cache_dirty = true;
            }
            return (None, false, false, false);
        }
        if st.rel_cache_cx.is_null() {
            return (None, true, false, true);
        }
        if !st.rel_cache_dirty
            && st.rel_cache_inval == inval
            && st.rel_cache_cid == cid
            && st.rel_cache_quar_gen == quar_gen
        {
            if let Some(&rel) = st.rel_cache.get(&oid) {
                if in_plan {
                    st.rel_cache_in_plan_used = true;
                }
                return (Some(rel), false, false, false);
            }
            return (None, false, false, st.rel_cache.len() < REL_CACHE_MAX);
        }
        if !in_plan || !st.rel_cache_in_plan_used {
            return (None, false, true, true);
        }
        st.rel_cache_dirty = true;
        (None, false, false, false)
    });
    if let Some(rel) = hit {
        // SAFETY: caller provides writable `out_rel`.
        unsafe { *out_rel = rel };
        return Ok(());
    }
    if need_reset && !can_store {
        let existing = PLAN_STATE.with(|cell| cell.borrow().rel_cache_cx);
        // SAFETY: resets persistent cache memory context when no active plan pointer references it.
        unsafe { host_result!(sift_r3_rel_reset_mcxt_try(existing)) }?;
        PLAN_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.rel_cache.clear();
            st.rel_cache_dirty = false;
        });
    }
    if need_init || (need_reset && can_store) || can_store {
        let rcx = if need_init {
            // SAFETY: allocates persistent cache memory context inside `SIFT_HOST_TRY`.
            let new_cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
                sift_r3_rel_create_cache_memo_try(output, eb)
            })?;
            PLAN_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                st.rel_cache_cx = new_cx;
                st.rel_cache_inval = inval;
                st.rel_cache_cid = cid;
                st.rel_cache_quar_gen = quar_gen;
                st.rel_cache_dirty = false;
            });
            new_cx
        } else if need_reset {
            let existing = PLAN_STATE.with(|cell| cell.borrow().rel_cache_cx);
            // SAFETY: resets persistent cache memory context when no active plan pointer references it.
            unsafe { host_result!(sift_r3_rel_reset_mcxt_try(existing)) }?;
            PLAN_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                st.rel_cache.clear();
                st.rel_cache_inval = inval;
                st.rel_cache_cid = cid;
                st.rel_cache_quar_gen = quar_gen;
                st.rel_cache_dirty = false;
            });
            existing
        } else {
            PLAN_STATE.with(|cell| cell.borrow().rel_cache_cx)
        };
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_r3_rel_private_try(index, rcx, output, eb)
        })?;
        let (quar_after, quar_gen_after) = quarantine_state();
        PLAN_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if in_plan {
                st.rel_cache_in_plan_used = true;
            }
            if !quar_after
                && quar_gen_after == quar_gen
                && !st.rel_cache_dirty
                && st.rel_cache_inval == inval
                && st.rel_cache_cid == cid
                && st.rel_cache_quar_gen == quar_gen
                && st.rel_cache.len() < REL_CACHE_MAX
            {
                st.rel_cache.insert(oid, rel.cast_const());
            }
        });
        // SAFETY: caller provides writable `out_rel`.
        unsafe { *out_rel = rel.cast_const() };
        return Ok(());
    }

    let (cx, plan) = plan_memo_impl()?;
    if cx.is_null() {
        // SAFETY: reads `CurrentMemoryContext`.
        let cur = unsafe { sift_r3_rel_current_mcxt() };
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |rel, eb| unsafe {
            sift_r3_rel_private_try(index, cur, rel, eb)
        })?;
        // SAFETY: caller provides writable `out_rel`.
        unsafe { *out_rel = rel.cast_const() };
        return Ok(());
    }
    let cached = PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.plan_rels_epoch != plan {
            st.plan_rels.clear();
            st.plan_rels_epoch = plan;
        }
        st.plan_rels
            .get(&oid)
            .filter(|e| e.inval == inval && e.cid == cid)
            .map(|e| e.rel)
    });
    if let Some(rel) = cached {
        // SAFETY: caller provides writable `out_rel`.
        unsafe { *out_rel = rel };
        return Ok(());
    }
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_r3_rel_private_try(index, cx, output, eb)
    })?;
    PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.plan_rels_epoch == plan {
            st.plan_rels.insert(
                oid,
                PlanRelEntry {
                    inval,
                    cid,
                    rel: rel.cast_const(),
                },
            );
        }
    });
    // SAFETY: caller provides writable `out_rel`.
    unsafe { *out_rel = rel.cast_const() };
    Ok(())
}

use crate::types::{sift_cpg_mcxt_current as sift_r3_rel_current_mcxt, sift_cpg_rel_oid};
use sift_pg_base::pg::externs::{
    sift_host_pg_mcxt_delete as sift_r3_rel_delete_mcxt_try,
    sift_host_pg_mcxt_reset as sift_r3_rel_reset_mcxt_try,
};
