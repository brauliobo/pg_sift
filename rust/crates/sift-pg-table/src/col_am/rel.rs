use crate::col::api::SiftColSchema;
use crate::common::{SIFT_META_QUARANTINED, cstr_bytes};
use crate::host::quar_host_view as sift_quar_host_view;
use crate::host::sift_quar_table;
use crate::types::sift_quar_local;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::quarantine::CQuarShmView;
use std::collections::HashMap;
#[derive(Copy, Clone, Debug)]
struct PlanRelEntry {
    inval: u64,
    cid: u32,
    rel: *const sift_abi::HostRel,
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
    cache_dirty: bool,
    cache_in_plan_used: bool,
    last_inval: u64,
    last_cid: u32,
    last_xmin: u32,
    last_xmax: u32,
    last_xcnt: u32,
    last_quar_gen: u64,
}
fn quarantine_state() -> (bool, u64) {
    unsafe {
        let local_any = {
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
        let q = sift_quar_table();
        if q.is_null() {
            return (local_any, 0);
        }
        let mut v: CQuarShmView = FromZeros::new_zeroed();
        sift_quar_host_view(q, &raw mut v);
        let (act, nsp, gen_num) = (
            (*v.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed),
            (*v.generation.cast::<AtomicU64>()).load(Ordering::Relaxed),
        );
        (local_any || act != 0 || nsp != 0, gen_num)
    }
}
sift_pg_base::pg_backend_local! {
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
#[unsafe(no_mangle)]
pub static am_leaf_plan: AtomicU64 = AtomicU64::new(0);
pub unsafe extern "C" fn sift_cschema_same_leaves(
    old: *const SiftColSchema,
    cur: *const SiftColSchema,
    desc: *mut sift_abi::PgTupleDesc,
) -> bool {
    unsafe {
        if old.is_null() || cur.is_null() {
            return false;
        }
        let (os, cs) = (&*old, &*cur);
        if os.ncols != cs.ncols || os.ncols < 0 {
            return false;
        }
        let ncols = cs.ncols as usize;
        if ncols == 0 {
            return true;
        }
        let (ocols, ccols) = (
            core::slice::from_raw_parts(os.cols, ncols),
            core::slice::from_raw_parts(cs.cols, ncols),
        );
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
            let (ap, bp) = (cstr_bytes(a.path), cstr_bytes(b.path));
            if ap != bp {
                let name: &[u8] = if b.attno > 0 {
                    cstr_bytes(sift_r3_rel_desc_attname(desc, c_int::from(b.attno)))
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
}
pub unsafe fn sift_rs_col_build_rel(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    out_rel: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let mut layouts = [0u32; 3];
                sift_r3_rel_present_layouts_try(index, layouts.as_mut_ptr());
                let mut r = ptr::null_mut();
                let mut r_hash = sift_pg_base::guard::host_out(0u32, |output, eb| {
                    sift_r3_rel_build_with_try(index, mcxt, layouts[0], &mut r, output, eb)
                })?;
                let (mut stored, mut hash) = (false, 0u32);
                let flags = sift_pg_base::guard::host_out(0u32, |output, eb| {
                    sift_r3_rel_stored_layout_try(
                        index,
                        r.cast(),
                        &mut stored,
                        &mut hash,
                        output,
                        eb,
                    )
                })?;
                if stored
                    && r_hash != hash
                    && (layouts[0] != layouts[1] || layouts[0] != layouts[2])
                {
                    for i in 1..3 {
                        if layouts[i] == layouts[0] || (i == 2 && layouts[2] == layouts[1]) {
                            continue;
                        }
                        let mut o = ptr::null_mut();
                        let o_hash = sift_pg_base::guard::host_out(0u32, |output, eb| {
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
                sift_r3_rel_set_status_flags(r.cast(), stale, out_flag);
                *out_rel = r;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_col_rekey(
    index: *mut HostRel,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
    out_rekeyed: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rekeyed = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_rel_rekey_run_try(index, attno, from, to, output, eb)
        })?;
        *out_rekeyed = rekeyed;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_oid_format(
    indexoid: u32,
    serving: bool,
    out_major: *mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let major = sift_pg_base::guard::host_out(0u16, |output, eb| {
            sift_r3_rel_oid_format_try(indexoid, serving, output, eb)
        })?;
        *out_major = major;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_plan_memo_reset(_arg: *mut c_void) {
    PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.plan_memo = ptr::null_mut();
        st.plan_rels.clear();
        st.plan_rels_epoch = 0;
        st.rel_cache_in_plan_used = false;
    });
    am_leaf_plan.store(0, Ordering::Relaxed);
}
pub extern "C" fn sift_col_plan_begin() -> bool {
    if am_leaf_plan.load(Ordering::Relaxed) != 0 {
        return false;
    }
    PLAN_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.leaf_plan_seq = st.leaf_plan_seq.wrapping_add(1);
        am_leaf_plan.store(st.leaf_plan_seq, Ordering::Relaxed);
    });
    true
}
pub unsafe fn sift_rs_col_plan_end(started: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !started {
            return Ok(());
        }
        am_leaf_plan.store(0, Ordering::Relaxed);
        let (cx, dirty_rel_cx, dirty_cache_cx) = PLAN_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.rel_cache_in_plan_used = false;
            st.cache_in_plan_used = false;
            let dcx = if st.rel_cache_dirty {
                st.rel_cache_cx
            } else {
                ptr::null_mut()
            };
            let ccx = if st.cache_dirty {
                st.cache_cx
            } else {
                ptr::null_mut()
            };
            (st.plan_memo, dcx, ccx)
        });
        if !cx.is_null() {
            host_result!(sift_r3_rel_delete_mcxt_try(cx))?;
        }
        if !dirty_rel_cx.is_null() {
            host_result!(sift_r3_rel_reset_mcxt_try(dirty_rel_cx))?;
            PLAN_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                st.rel_cache.clear();
                st.rel_cache_dirty = false;
            });
        }
        if !dirty_cache_cx.is_null() {
            host_result!(sift_r3_rel_reset_mcxt_try(dirty_cache_cx))?;
            PLAN_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                st.cache_seq = st.cache_seq.wrapping_add(1);
                st.cache_dirty = false;
            });
        }
        Ok(())
    }
}
fn plan_memo_impl() -> Result<(*mut HostMemCtx, u64), sift_host::SiftError> {
    unsafe {
        let plan = am_leaf_plan.load(Ordering::Relaxed);
        if plan == 0 {
            return Ok((ptr::null_mut(), 0));
        }
        let existing = PLAN_STATE.with(|cell| cell.borrow().plan_memo);
        if !existing.is_null() {
            return Ok((existing, plan));
        }
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_rel_create_plan_memo_try(output, eb)
        })?;
        PLAN_STATE.with(|cell| {
            cell.borrow_mut().plan_memo = cx;
        });
        Ok((cx, plan))
    }
}
pub unsafe fn sift_rs_col_plan_memo(
    plan_out: *mut u64,
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let (cx, plan) = plan_memo_impl()?;
                if !cx.is_null() && !plan_out.is_null() {
                    *plan_out = plan;
                }
                *cx_out = cx;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_col_plan_cache_memo(
    epoch_out: *mut u64,
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let (mut inval, mut cid, mut xmin, mut xmax) = (0u64, 0u32, 0u32, 0u32);
                let mut xcnt = 0u32;
                sift_r3_rel_cache_snap_state(&mut inval, &mut cid, &mut xmin, &mut xmax, &mut xcnt);
                let (quar_active, quar_gen) = quarantine_state();
                let in_plan = am_leaf_plan.load(Ordering::Relaxed) != 0;
                let (mut cx, need_reset, use_plan_fallback) = PLAN_STATE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    let changed = !st.cache_cx.is_null()
                        && (st.cache_dirty
                            || quar_active
                            || st.last_inval != inval
                            || st.last_cid != cid
                            || st.last_xmin != xmin
                            || st.last_xmax != xmax
                            || st.last_xcnt != xcnt
                            || st.last_quar_gen != quar_gen);
                    if changed && in_plan && st.cache_in_plan_used {
                        st.cache_dirty = true;
                        return (ptr::null_mut(), false, true);
                    }
                    (st.cache_cx, changed, false)
                });
                if use_plan_fallback || quar_active {
                    let (pm_cx, pm_plan) = plan_memo_impl()?;
                    if !pm_cx.is_null() {
                        *epoch_out = pm_plan | (1u64 << 63);
                        *cx_out = pm_cx;
                        return Ok(());
                    }
                }
                if cx.is_null() {
                    host_result!(sift_r3_rel_create_cache_memo_try(&mut cx))?;
                    PLAN_STATE.with(|cell| {
                        cell.borrow_mut().cache_cx = cx;
                    });
                } else if need_reset {
                    host_result!(sift_r3_rel_reset_mcxt_try(cx))?;
                    PLAN_STATE.with(|cell| {
                        let mut st = cell.borrow_mut();
                        st.cache_seq = st.cache_seq.wrapping_add(1);
                        st.cache_dirty = false;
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
                    st.last_quar_gen = quar_gen;
                    if in_plan {
                        st.cache_in_plan_used = true;
                    }
                    st.cache_seq
                });
                *epoch_out = epoch;
                *cx_out = cx;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_col_plan_rel(
    index: *mut HostRel,
    out_rel: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (oid, inval, cid) = {
            let oid = sift_cpg_rel_oid(index);
            let (mut inval, mut cid, mut dummy) = (0u64, 0u32, 0u32);
            sift_r3_rel_cache_snap_state(&mut inval, &mut cid, &mut dummy, &mut dummy, &mut dummy);
            (oid, inval, cid)
        };
        let (quar_active, quar_gen) = quarantine_state();
        let index_quar = quar_active && sift_pg_col::host::agg::sift_index_quarantined(index);
        let in_plan = am_leaf_plan.load(Ordering::Relaxed) != 0;
        let (hit, need_init, need_reset, can_store) = PLAN_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if index_quar {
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
            *out_rel = rel;
            return Ok(());
        }
        if need_reset && !can_store {
            let existing = PLAN_STATE.with(|cell| cell.borrow().rel_cache_cx);
            host_result!(sift_r3_rel_reset_mcxt_try(existing))?;
            PLAN_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                st.rel_cache.clear();
                st.rel_cache_dirty = false;
            });
        }
        if need_init || (need_reset && can_store) || can_store {
            let rcx = if need_init {
                let new_cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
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
                host_result!(sift_r3_rel_reset_mcxt_try(existing))?;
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
            let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_rel_private_try(index, rcx, output, eb)
            })?;
            let (quar_after, quar_gen_after) = quarantine_state();
            let index_quar_after =
                quar_after && sift_pg_col::host::agg::sift_index_quarantined(index);
            PLAN_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                if in_plan {
                    st.rel_cache_in_plan_used = true;
                }
                if !index_quar_after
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
            *out_rel = rel.cast_const();
            return Ok(());
        }
        let (cx, plan) = plan_memo_impl()?;
        if cx.is_null() {
            let cur = sift_r3_rel_current_mcxt();
            let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |rel, eb| {
                sift_r3_rel_private_try(index, cur, rel, eb)
            })?;
            *out_rel = rel.cast_const();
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
            *out_rel = rel.cast();
            return Ok(());
        }
        let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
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
                        rel: rel.cast_const().cast(),
                    },
                );
            }
        });
        *out_rel = rel.cast_const();
        Ok(())
    }
}
use crate::types::sift_cpg_mcxt_current as sift_r3_rel_current_mcxt;
use crate::types::sift_cpg_rel_oid;
use sift_pg_base::pg::externs::sift_host_pg_mcxt_delete as sift_r3_rel_delete_mcxt_try;
use sift_pg_base::pg::externs::sift_host_pg_mcxt_reset as sift_r3_rel_reset_mcxt_try;
