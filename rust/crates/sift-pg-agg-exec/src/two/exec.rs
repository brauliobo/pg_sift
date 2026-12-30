use super::ops_exec;
use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_ptr, mcxt_alloc, mcxt_cur};
use crate::common::{pg_run, pg_run_void};
use crate::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_spill_parts,
    sift_agg_group_spill_stats,
};
use crate::host::{explain_int, explain_text, explain_uint, mcxt_delete, sift_two_stream_explain};
use crate::shared::externs as pg;
use crate::two::abi::{pg_hash_probe_each, state_tail, two_pg_ptr_call};
use crate::two::fold::{
    TwoFold, sift_two_fold_cells, sift_two_fold_group, sift_two_fold_stream_parallel_batches,
};
use crate::two::hash::CTwoHash;
use crate::two::join_plan::{two_explain_arms, two_explain_routes, two_fold_arms, two_fold_pair};
use crate::two::plan_exports::sift_rs_two_compute_dim_offsets;
use crate::two::preagg::two_run_preagg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgCustomScanState, PgExecutorState};
use sift_host::SiftError;
const TWOL_KEYS: c_int = 0;
const TWOL_CELLS: c_int = 1;
const TWOL_AGGS: c_int = 2;
pub unsafe extern "C" fn sift_agg_two_input_states(
    node: *const PgCustomScanState,
) -> *mut sift_abi::PgList {
    unsafe { state_tail(node.cast_mut()).arms.cast() }
}
pub unsafe fn sift_two_note_inner_group(st_ptr: *mut PgCustomScanState, g: *const c_void) {
    unsafe {
        if g.is_null() {
            return;
        }
        let st = state_tail(st_ptr);
        let mut puts = 0u64;
        let mut bytes = 0u64;

        sift_agg_group_spill_stats(g.cast(), &mut puts, &mut bytes);
        st.inner_spill_count += puts;
        st.inner_spill_bytes += bytes;
        st.inner_spill_parts += sift_agg_group_spill_parts(g.cast());
        st.inner_peak_bytes = st.inner_peak_bytes.max(sift_agg_group_bytes(g.cast()));
        st.inner_budget_bytes = st.inner_budget_bytes.max(sift_agg_group_budget(g.cast()));
    }
}
pub unsafe fn sift_two_drop_fold(st_ptr: *mut PgCustomScanState) -> *mut TwoFold {
    unsafe {
        let st = state_tail(st_ptr);
        if !st.group.is_null() {
            let _ = super::ops::free_group(st.group)
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
            st.group = ptr::null_mut();
        }
        ptr::null_mut()
    }
}
pub unsafe fn two_open_fold_inner(
    st_ptr: *mut PgCustomScanState,
) -> Result<*mut TwoFold, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let descriptor =
            sift_pg_base::sys::pg_slot_desc(sift_pg_base::sys::pg_scanstate_slot(st_ptr.cast()));
        let fold =
            super::direct::new_fold(st.spec, st.inputs, st.fold_cx, st.gcx, descriptor.cast())?;
        st.group = sift_two_fold_group(fold).cast();
        Ok(fold)
    }
}
pub unsafe extern "C" fn sift_two_open_fold(st_ptr: *mut PgCustomScanState) -> *mut TwoFold {
    unsafe { two_pg_ptr_call(|| two_open_fold_inner(st_ptr).map(<*mut TwoFold>::cast)) }.cast()
}
unsafe fn drain_inner_group_inner(
    st_ptr: *mut PgCustomScanState,
    sub: *mut c_void,
    css: *mut c_void,
    igroup: *mut c_void,
    hash: *mut CTwoHash,
    fold: *mut TwoFold,
) -> Result<(), SiftError> {
    unsafe {
        super::ops::finish_group(igroup)?;
        loop {
            let mut has_row = false;
            let mut out_slot = core::ptr::null_mut();
            crate::guard::call_host(|eb| {
                pg::sift_two_pg_project(
                    &mut has_row,
                    igroup.cast(),
                    css.cast(),
                    sub.cast(),
                    &mut out_slot,
                    eb,
                )
            })?;
            if !has_row {
                break;
            }
            if !hash.is_null() {
                pg_hash_probe_each(hash, out_slot.cast(), |sp| {
                    two_fold_pair(st_ptr, fold, out_slot.cast(), sp.cast())
                })?;
            } else {
                super::fold::sift_rs_two_fold_cell(fold, out_slot.cast(), core::ptr::null_mut())?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_two_drain_inner_group(
    st_ptr: *mut PgCustomScanState,
    sub: *mut sift_abi::handles::SubqueryScanState,
    css: *mut sift_abi::PgCustomScanState,
    igroup: *mut c_void,
    hash: *mut CTwoHash,
    fold: *mut TwoFold,
) {
    pg_run_void(|| unsafe {
        drain_inner_group_inner(st_ptr, sub.cast(), css.cast(), igroup, hash, fold)
    });
}
unsafe fn sort_groups(st_ptr: *mut PgCustomScanState) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let n = list_len(st.sort.cast());
        let mut att = Vec::with_capacity(n.max(1) as usize);
        let mut op = Vec::with_capacity(n.max(1) as usize);
        let mut coll = Vec::with_capacity(n.max(1) as usize);
        let mut nf = Vec::with_capacity(n.max(1) as usize);
        for i in 0..n {
            let k = list_nth_ptr(st.sort.cast(), i);
            att.push(list_nth_i32(k.cast(), 0) as i16);
            op.push(list_nth_i32(k.cast(), 1) as u32);
            coll.push(list_nth_i32(k.cast(), 2) as u32);
            nf.push(list_nth_i32(k.cast(), 3) != 0);
        }
        super::ops_exec::sort_groups(
            st_ptr,
            att.as_ptr().cast_mut().cast(),
            op.as_ptr().cast_mut().cast(),
            coll.as_ptr().cast_mut().cast(),
            nf.as_ptr().cast_mut().cast(),
            i64::from(n),
        )
    }
}
unsafe fn two_run(
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
) -> Result<(), SiftError> {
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
        let mut fold = ptr::null_mut();
        if !two_run_preagg(st_ptr, estate, &mut fold)? {
            let dk0 = if st.ndims > 0 { *st.dim_kind } else { 0 };
            if sift_agg_two::exec_plan::stream_fallback_eligible(
                st.ndims,
                dk0,
                !st.post.is_null(),
            ) {
                fold = ops_exec::stream_fallback(st_ptr)?.cast::<TwoFold>();
            }
            if fold.is_null() {
                fold = two_open_fold_inner(st_ptr)?;
                two_fold_arms(st_ptr, fold)?;
            }
        }
        let mut folded_group = ptr::null_mut();
        super::fold::sift_rs_two_fold_finish(fold, &mut folded_group)?;
        st.group = folded_group;
        st.stream_parallel_batches = sift_two_fold_stream_parallel_batches(&*fold);
        st.cells += sift_two_fold_cells(fold);
        st.ran = true;
        if !st.sort.is_null() {
            sort_groups(st_ptr)?;
        }
        Ok(())
    }
}
unsafe fn two_reset(st_ptr: *mut PgCustomScanState) {
    unsafe {
        let st = state_tail(st_ptr);
        if !st.sorted.is_null() {
            let _ = super::ops_exec::end_sort(st.sorted.cast())
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
            st.sorted = ptr::null_mut();
        }
        for &g in sift_pg_base::guard::opt_slice(st.arm_groups, st.n_arm_groups.max(0) as usize) {
            if !g.is_null() {
                let _ = super::ops::free_group(g)
                    .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
            }
        }
        st.n_arm_groups = 0;
        st.arm_group_at = 0;
        if !st.group.is_null() {
            let _ = super::ops::free_group(st.group)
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
        let _ = crate::abi::pg_leaves::c_try(|| {
            crate::abi::pg_leaves::sift_plan_reset(st.fold_cx.cast())
        });
    }
}
pub unsafe extern "C" fn sift_tgv_two_begin(
    node: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    eflags: c_int,
) {
    pg_run_void(|| unsafe {
        crate::guard::call_host(|err| {
            pg::sift_two_pg_begin(i64::from(eflags), node.cast(), estate.cast(), err)
        })?;
        let st = state_tail(node);
        let first_kind = if st.ndims > 0 { *st.dim_kind } else { 0 };
        if sift_agg_two::exec_plan::need_combined_dim_slot(st.ndims, first_kind) {
            let bytes = st.ndims as usize * size_of::<c_int>();
            let cx = mcxt_cur();
            st.dim_off = mcxt_alloc(cx, bytes)?.cast();
            st.dim_ncols = mcxt_alloc(cx, bytes)?.cast();
            ops_exec::dimension_widths(node)?;
            let st = state_tail(node);
            let width = sift_rs_two_compute_dim_offsets(st.dim_ncols, st.ndims, st.dim_off);
            ops_exec::init_slot(node, estate, i64::from(width))?;
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_tgv_two_next(ss: *mut PgCustomScanState) -> *mut sift_abi::HostSlot {
    unsafe {
        two_pg_ptr_call(|| {
            let st = state_tail(ss);
            if !st.ran {
                let estate = sift_pg_base::sys::pg_planstate_state(ss.cast());
                two_run(ss, estate.cast())?;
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
    pg_run_void(|| unsafe {
        ops_exec::end_arms(node)?;
        two_reset(node);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_tgv_two_shutdown(node: *mut PgCustomScanState) {
    pg_run_void(|| unsafe { ops_exec::shutdown_arms(node) });
}
pub unsafe extern "C" fn sift_tgv_two_rescan(node: *mut PgCustomScanState) {
    pg_run_void(|| unsafe {
        two_reset(node);
        ops_exec::rescan_arms(node)
    });
}
pub unsafe extern "C" fn sift_tgv_two_explain(
    node: *mut PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    pg_run_void(|| unsafe {
        let st = state_tail(node);
        let narms = list_len(st.arms);
        crate::guard::call_host(|eb| {
            explain_int(
                es,
                c"Input Aggregate Count".as_ptr(),
                ptr::null(),
                i64::from(narms),
                eb,
            )
        })?;
        super::explain::explain_labels(
            node,
            es,
            i64::from(TWOL_KEYS),
            i64::from(TWOL_CELLS),
            i64::from(TWOL_AGGS),
        )?;
        let (mut analyze, mut text_fmt, mut verbose) = (false, false, false);
        crate::guard::call_host(|_| {
            crate::shared::externs::vector::sift_vx_explain(
                es,
                &mut analyze,
                &mut text_fmt,
                &mut verbose,
            )
        })?;
        two_explain_routes(node, es, analyze)?;
        if analyze {
            if st.scope_served {
                crate::guard::call_host(|eb| {
                    explain_text(es, c"Scope Source".as_ptr(), c"Stored summary".as_ptr(), eb)
                })?;
                let cov = if st.scope_dirty {
                    c"Corrected with changes"
                } else {
                    c"Current"
                };
                crate::guard::call_host(|eb| {
                    explain_text(es, c"Summary Coverage".as_ptr(), cov.as_ptr(), eb)
                })?;
            }
            crate::guard::call_host(|eb| {
                explain_uint(
                    es,
                    c"Intermediate Groups".as_ptr(),
                    ptr::null(),
                    st.cells,
                    eb,
                )
            })?;
            sift_two_stream_explain(st.streamed, st.stream_parallel_batches, es);
            if st.disjoint_folds > 0 {
                crate::guard::call_host(|eb| {
                    explain_int(
                        es,
                        c"Disjoint Arms".as_ptr(),
                        ptr::null(),
                        i64::from(st.disjoint_folds),
                        eb,
                    )
                })?;
            }
            if st.preagg_grans > 0 {
                crate::guard::call_host(|eb| {
                    explain_uint(
                        es,
                        c"Pre-Aggregated Granules".as_ptr(),
                        ptr::null(),
                        st.preagg_grans,
                        eb,
                    )
                })?;
            }
            if st.stored_preagg_arms > 0 {
                crate::guard::call_host(|eb| {
                    explain_int(
                        es,
                        c"Stored Preaggregate Arms".as_ptr(),
                        ptr::null(),
                        i64::from(st.stored_preagg_arms),
                        eb,
                    )
                })?;
            }
            if !st.fallback_reason.is_null() {
                crate::guard::call_host(|eb| {
                    explain_text(es, c"Fallback Reason".as_ptr(), st.fallback_reason, eb)
                })?;
            }
            two_explain_arms(node, es, text_fmt, verbose)?;
        }
        Ok(())
    });
}
