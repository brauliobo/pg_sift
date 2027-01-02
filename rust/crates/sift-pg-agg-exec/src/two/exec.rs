use super::abi::two_state;
use super::ops_exec;
use crate::abi::pg_leaves::{list_len, mcxt_alloc, mcxt_cur};
use crate::common::{pg_run, pg_run_void};
use crate::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_spill_parts, sift_agg_group_spill_stats,
};
use crate::host::{explain_int, explain_text, mcxt_delete};
use crate::shared::externs as pg;
use crate::two::abi::{pg_hash_probe_each, state_tail, two_pg_ptr_call};
use crate::two::fold::{TwoFold, sift_two_fold_cells, sift_two_fold_group, sift_two_fold_stream_parallel_batches};
use crate::two::hash::CTwoHash;
use crate::two::join_plan::{two_explain_arms, two_explain_routes, two_fold_arms, two_fold_pair};
use crate::two::plan_exports::sift_rs_two_compute_dim_offsets;
use crate::two::preagg::two_run_preagg;
use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::{PgCustomScanState, PgExecutorState};
use sift_host::SiftError;
use sift_pg_base::pg::explain::Explain;
const TWOL_KEYS: c_int = 0;
const TWOL_CELLS: c_int = 1;
const TWOL_AGGS: c_int = 2;
pub extern "C" fn sift_agg_two_input_states(node: Option<&PgCustomScanState>) -> *mut PgList {
    let Some(node) = node else { return ptr::null_mut() };
    pg_run(ptr::null_mut(), || Ok(state_tail(two_state(node)?).arms.cast()))
}
pub fn sift_two_note_inner_group(st_ptr: super::abi::TwoState<'_>, g: Option<&crate::group::abi::CSiftAggGroup>) {
    let Some(g_r) = g else {
        return;
    };
    unsafe {
        let st = state_tail(st_ptr);
        let mut puts = 0u64;
        let mut bytes = 0u64;

        sift_agg_group_spill_stats(g_r, &mut puts, &mut bytes);
        st.inner_spill_count += puts;
        st.inner_spill_bytes += bytes;
        st.inner_spill_parts += sift_agg_group_spill_parts(g_r);
        st.inner_peak_bytes = st.inner_peak_bytes.max(sift_agg_group_bytes(g_r));
        st.inner_budget_bytes = st.inner_budget_bytes.max(sift_agg_group_budget(g_r));
    }
}
pub fn sift_two_drop_fold(st_ptr: super::abi::TwoState<'_>) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        if !st.group.is_null() {
            super::ops::free_group(&mut *st.group.cast())?;
            st.group = ptr::null_mut();
        }
        Ok(())
    }
}
pub fn two_open_fold_inner(st_ptr: super::abi::TwoState<'_>) -> Result<*mut TwoFold, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let descriptor = sift_pg_base::sys::pg_slot_desc(sift_pg_base::sys::pg_scanstate_slot(st_ptr.as_ptr().cast()));
        let fold = super::direct::new_fold(
            &*st.spec,
            st.inputs.as_mut(),
            st.fold_cx.as_mut(),
            &mut *st.gcx,
            descriptor.cast::<sift_abi::PgTupleDesc>().as_mut(),
        )?;
        st.group = sift_two_fold_group(fold).cast();
        Ok(fold)
    }
}
pub extern "C" fn sift_two_open_fold(st_ptr: Option<&mut PgCustomScanState>) -> *mut TwoFold {
    let Some(st_ptr) = st_ptr else { return ptr::null_mut() };
    two_pg_ptr_call(|| two_open_fold_inner(two_state(st_ptr)?).map(<*mut TwoFold>::cast)).cast()
}
fn drain_inner_group_inner(
    st_ptr: super::abi::TwoState<'_>,
    sub: Option<&mut sift_pg_base::sys::pg::SubqueryScanState>,
    css: &mut sift_abi::PgCustomScanState,
    igroup: &mut crate::group::abi::CSiftAggGroup,
    mut hash: Option<&mut CTwoHash>,
    fold: &mut TwoFold,
) -> Result<(), SiftError> {
    let sub_p = sub.map_or(ptr::null_mut(), ptr::from_mut);
    let css_p = ptr::from_mut(css);
    let igroup_p = ptr::from_mut(igroup);
    unsafe {
        super::ops::finish_group(igroup)?;
        loop {
            let mut has_row = false;
            let mut out_slot = core::ptr::null_mut();
            crate::guard::call_host(|eb| {
                pg::sift_two_pg_project(&mut has_row, igroup_p.cast(), css_p.cast(), sub_p.cast(), &mut out_slot, eb)
            })?;
            if !has_row {
                break;
            }
            if let Some(hash) = hash.as_deref_mut() {
                pg_hash_probe_each(hash, &*out_slot.cast(), |sp| {
                    two_fold_pair(
                        st_ptr,
                        fold,
                        out_slot.cast::<sift_abi::HostSlot>().as_ref(),
                        sp.cast::<sift_abi::HostSlot>().as_ref(),
                    )
                })?;
            } else {
                super::fold::sift_rs_two_fold_cell(fold, out_slot.cast::<sift_abi::HostSlot>().as_ref(), None)?;
            }
        }
        Ok(())
    }
}
pub fn sift_two_drain_inner_group(
    st_ptr: super::abi::TwoState<'_>,
    sub: Option<&mut sift_pg_base::sys::pg::SubqueryScanState>,
    css: &mut sift_abi::PgCustomScanState,
    igroup: &mut crate::group::abi::CSiftAggGroup,
    hash: Option<&mut CTwoHash>,
    fold: &mut TwoFold,
) {
    pg_run_void(|| drain_inner_group_inner(st_ptr, sub, css, igroup, hash, fold));
}
fn sort_groups(st_ptr: super::abi::TwoState<'_>) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let n = list_len(st.sort.cast::<PgList>().as_ref());
        let mut att = Vec::with_capacity(n.max(1) as usize);
        let mut op = Vec::with_capacity(n.max(1) as usize);
        let mut coll = Vec::with_capacity(n.max(1) as usize);
        let mut nf = Vec::with_capacity(n.max(1) as usize);
        for k in crate::abi::pg_leaves::list_iter_ptr::<u8>(st.sort.cast()) {
            let mut ki = crate::abi::pg_leaves::list_iter_int(k.cast());
            att.push(ki.next().unwrap_or(0) as i16);
            op.push(ki.next().unwrap_or(0) as u32);
            coll.push(ki.next().unwrap_or(0) as u32);
            nf.push(ki.next().unwrap_or(0) != 0);
        }
        super::ops_exec::sort_groups(st_ptr, &mut att, &mut op, &mut coll, &mut nf)
    }
}
fn two_run(st_ptr: super::abi::TwoState<'_>, estate: &mut PgExecutorState) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let _old_mcxt = super::ops_exec::init_groups(st_ptr)?;
        st.preagg_grans = 0;
        st.stored_preagg_arms = 0;
        st.fallback_reason = ptr::null();
        st.disjoint_folds = 0;
        st.cells = 0;
        st.n_arm_groups = 0;
        st.arm_group_at = 0;
        let fold = if let Some(fold) = two_run_preagg(st_ptr, estate)? {
            fold
        } else {
            let st = state_tail(st_ptr);
            let dk0 = if st.ndims > 0 { *st.dim_kind } else { 0 };
            let streamed = if sift_agg_two::exec_plan::stream_fallback_eligible(st.ndims, dk0, !st.post.is_null()) {
                ops_exec::stream_fallback(st_ptr)?.cast::<TwoFold>().as_mut()
            } else {
                None
            };
            if let Some(fold) = streamed {
                fold
            } else {
                let fold = &mut *two_open_fold_inner(st_ptr)?;
                two_fold_arms(st_ptr, fold)?;
                fold
            }
        };
        super::fold::sift_rs_two_fold_finish(fold)?;
        let st = state_tail(st_ptr);
        st.group = fold.group;
        st.stream_parallel_batches = sift_two_fold_stream_parallel_batches(fold);
        st.cells += sift_two_fold_cells(fold);
        st.ran = true;
        if !st.sort.is_null() {
            sort_groups(st_ptr)?;
        }
        Ok(())
    }
}
fn two_reset(st_ptr: super::abi::TwoState<'_>) {
    unsafe {
        let st = state_tail(st_ptr);
        if !st.sorted.is_null() {
            let _ = super::ops_exec::end_sort(&mut *st.sorted.cast())
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
            st.sorted = ptr::null_mut();
        }
        for &g in sift_pg_base::guard::opt_slice(st.arm_groups, st.n_arm_groups.max(0) as usize) {
            if !g.is_null() {
                let _ =
                    super::ops::free_group(&mut *g.cast()).map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
            }
        }
        st.n_arm_groups = 0;
        st.arm_group_at = 0;
        if !st.group.is_null() {
            let _ = super::ops::free_group(&mut *st.group.cast())
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        }
        if !st.gcx.is_null() {
            mcxt_delete(st.gcx.cast());
        }
        st.gcx = ptr::null_mut();
        st.group = ptr::null_mut();
        st.cells = 0;
        st.preagg_grans = 0;
        st.stored_preagg_arms = 0;
        st.fallback_reason = ptr::null();
        st.scope_served = false;
        st.scope_dirty = false;
        st.streamed = 0;
        st.stream_parallel_batches = 0;
        st.inner_peak_bytes = 0;
        st.inner_budget_bytes = 0;
        st.inner_spill_count = 0;
        st.inner_spill_bytes = 0;
        st.inner_spill_parts = 0;
        st.ran = false;
        let _ = crate::abi::pg_leaves::c_try(|| crate::abi::pg_leaves::sift_plan_reset(st.fold_cx.cast()))
            .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
    }
}
pub unsafe extern "C" fn sift_tgv_two_begin(node: *mut PgCustomScanState, estate: *mut PgExecutorState, eflags: c_int) {
    pg_run_void(|| unsafe {
        crate::guard::call_host(|err| pg::sift_two_pg_begin(i64::from(eflags), node.cast(), estate.cast(), err))?;
        let node = two_state(&*node)?;
        let st = state_tail(node);
        let first_kind = if st.ndims > 0 { *st.dim_kind } else { 0 };
        if sift_agg_two::exec_plan::need_combined_dim_slot(st.ndims, first_kind) {
            let bytes = st.ndims as usize * size_of::<c_int>();
            let cx = mcxt_cur();
            st.dim_off = mcxt_alloc(&*cx.cast(), bytes)?.cast();
            st.dim_ncols = mcxt_alloc(&*cx.cast(), bytes)?.cast();
            ops_exec::dimension_widths(node)?;
            let st = state_tail(node);
            let ndims = st.ndims.max(0) as usize;
            let width = sift_rs_two_compute_dim_offsets(
                sift_pg_base::guard::opt_slice(st.dim_ncols, ndims),
                sift_pg_base::guard::opt_slice_mut(st.dim_off, ndims),
            );
            ops_exec::init_slot(node, &mut *estate, i64::from(width))?;
        }
        Ok(())
    });
}
pub extern "C" fn sift_tgv_two_next(ss: Option<&mut PgCustomScanState>) -> *mut sift_abi::HostSlot {
    let Some(ss) = ss else { return ptr::null_mut() };
    unsafe {
        two_pg_ptr_call(|| {
            let ss = two_state(ss)?;
            let st = state_tail(ss);
            if !st.ran {
                let estate = sift_pg_base::sys::pg_planstate_state(ss.as_ptr().cast());
                two_run(ss, &mut *estate.cast())?;
            }
            super::ops_exec::next_row(ss)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_tgv_two_exec(node: *mut sift_abi::PgNode) -> *mut sift_abi::HostSlot {
    pg_run(ptr::null_mut(), || unsafe {
        let mut tuple_slot = core::ptr::null_mut();
        crate::guard::call_host(|err| pg::sift_two_pg_exec(node.cast(), &mut tuple_slot, err))?;
        Ok(tuple_slot.cast())
    })
}
pub unsafe extern "C" fn sift_tgv_two_end(node: *mut PgCustomScanState) {
    pg_run_void(|| {
        let node = two_state(unsafe { &*node })?;
        ops_exec::end_arms(node)?;
        two_reset(node);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_tgv_two_shutdown(node: *mut PgCustomScanState) {
    pg_run_void(|| ops_exec::shutdown_arms(two_state(unsafe { &*node })?));
}
pub unsafe extern "C" fn sift_tgv_two_rescan(node: *mut PgCustomScanState) {
    pg_run_void(|| {
        let node = two_state(unsafe { &*node })?;
        two_reset(node);
        ops_exec::rescan_arms(node)
    });
}
pub unsafe extern "C" fn sift_tgv_two_explain(
    node: *mut PgCustomScanState,
    _ancestors: *mut PgList,
    es: *mut sift_abi::PgExplainState,
) {
    pg_run_void(|| unsafe {
        let node = two_state(&*node)?;
        let st = state_tail(node);
        let narms = list_len(st.arms.cast::<PgList>().as_ref());
        crate::guard::call_host(|eb| {
            explain_int(es, c"Input Aggregate Count".as_ptr(), ptr::null(), i64::from(narms), eb)
        })?;
        super::explain::explain_labels(
            node,
            &mut *es,
            i64::from(TWOL_KEYS),
            i64::from(TWOL_CELLS),
            i64::from(TWOL_AGGS),
        )?;
        let (mut analyze, mut text_fmt, mut verbose) = (false, false, false);
        crate::guard::call_host(|_| {
            crate::shared::externs::vector::sift_vx_explain(es, &mut analyze, &mut text_fmt, &mut verbose)
        })?;
        two_explain_routes(node, &mut *es, analyze)?;
        if analyze {
            if st.scope_served {
                crate::guard::call_host(|eb| {
                    explain_text(es, c"Scope Source".as_ptr(), c"Stored summary".as_ptr(), eb)
                })?;
                let cov = if st.scope_dirty { c"Corrected with changes" } else { c"Current" };
                crate::guard::call_host(|eb| explain_text(es, c"Summary Coverage".as_ptr(), cov.as_ptr(), eb))?;
            }
            (*es).unsigned(c"Intermediate Groups", st.cells)?;
            let count = |label: &CStr, n: i32| match n {
                1.. => crate::guard::call_host(|eb| explain_int(es, label.as_ptr(), ptr::null(), i64::from(n), eb)),
                _ => Ok(()),
            };
            let total = |label: &CStr, n: u64| match n {
                1.. => (*es).unsigned(label, n),
                _ => Ok(()),
            };
            count(c"Streamed Arms", st.streamed)?;
            total(c"Parallel Stream Batches", st.stream_parallel_batches)?;
            count(c"Disjoint Arms", st.disjoint_folds)?;
            total(c"Pre-Aggregated Granules", st.preagg_grans)?;
            count(c"Stored Preaggregate Arms", st.stored_preagg_arms)?;
            if !st.fallback_reason.is_null() {
                crate::guard::call_host(|eb| explain_text(es, c"Fallback Reason".as_ptr(), st.fallback_reason, eb))?;
            }
            two_explain_arms(node, &mut *es, text_fmt, verbose)?;
        }
        Ok(())
    });
}
