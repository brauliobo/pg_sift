use crate::abi::entry::sift_two_run_raw;
use crate::abi::pg_leaves::{
    c_try, fast_estate, fast_scan, list_iter_int, list_iter_ptr, list_len, list_nth_ptr, mcxt_alloc, u64_p,
};
use crate::abi::pg_sys::{ExecShutdownNode, TTSOpsVirtual, list_concat_copy};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::state::agg_state_tail;
use crate::group::abi::CSiftAggGroup;
use crate::host::{sift_agg_group_free, sift_agg_group_next, sift_agg_star_scan_keys, sift_mem_allocset_create};
use crate::shared::externs::{
    ExecEndNode, tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot, tuplesort_performsort,
    tuplesort_puttupleslot,
};
use crate::two::abi::state_tail;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::handles::{SiftTwoCoverage, TwoFold, TwoHash};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::executor::{ExprScope, Slot};
use sift_pg_base::pg::planner::live;
use sift_pg_base::sys::pg::PlanState;
sift_pg_base::pg_extern! {
    pub fn ExecIndexEvalRuntimeKeys(econtext: *mut sift_abi::PgExprContext, rtkeys: *mut sift_pg_base::sys::pg::IndexRuntimeKeyInfo, nrt: c_int);
    pub fn ExecGetResultType(ps: *mut sift_pg_base::sys::pg::PlanState) -> *mut sift_abi::PgTupleDesc;
    pub fn TupleDescCopyEntry(dst: *mut u8, dst_att: i16, src: *mut u8, src_att: i16);
    fn ExecInitExtraTupleSlot(es: *mut sift_abi::PgExecutorState, td: *mut sift_abi::PgTupleDesc, ops: *const sift_pg_base::sys::pg::TupleTableSlotOps) -> *mut sift_abi::HostSlot;
    fn sift_two_stream(spec: *const CSiftAggSpec, inputs: *mut PgList, arms: *mut PgList, arm_ids: *mut PgList, dim: *mut PgList, dim_ps: *mut PlanState, fold_cx: *mut sift_abi::PgExprContext, hash_cx: *mut sift_abi::PgExprContext, gcx: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, hash: *mut TwoHash, streamed: *mut c_int) -> *mut TwoFold;
    fn sift_two_stream_cov(spec: *const CSiftAggSpec, inputs: *mut PgList, arms: *mut PgList, arm_ids: *mut PgList, dim: *mut PgList, dim_ps: *mut PlanState, fold_cx: *mut sift_abi::PgExprContext, hash_cx: *mut sift_abi::PgExprContext, gcx: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, hash: *mut TwoHash, fold: *mut TwoFold, cov: *mut SiftTwoCoverage, streamed: *mut c_int) -> *mut TwoFold;
    fn sift_two_stream_can_add(arms: *mut PgList, ids: *mut PgList, arm: *mut PlanState, id: c_int, gcx: *mut sift_abi::HostMemCtx) -> bool;
}
pub(super) fn find_arm_agg_st(p: Option<&PlanState>) -> Result<*mut u8, SiftError> {
    let mut p: *mut u8 = p.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut().cast());
    while !p.is_null() {
        let state = unsafe { live(p)? };
        let (subquery, child) = crate::host::arm_scan(state)?;
        if subquery {
            p = child.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
            continue;
        }
        let (outer, plan) = crate::host::arm_state(state)?;
        let (tag, kind, custom) = crate::host::arm_details(plan)?;
        if tag == 7 || (tag == 8 && (kind == 3 || (kind == 0 && crate::host::arm_tree(plan)?.0))) {
            p = outer.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
            continue;
        }
        if tag == 15 && custom {
            return Ok(p);
        }
        break;
    }
    Ok(ptr::null_mut())
}
fn two_custom_ps(st_ptr: super::abi::TwoState<'_>) -> Result<*mut u8, SiftError> {
    Ok(unsafe { sift_pg_base::sys::pg_css_custom_ps(st_ptr.as_ptr().cast()) }.cast())
}
pub(super) fn store_dimension(
    slot: &sift_abi::HostSlot,
    source: Option<&sift_abi::HostSlot>,
    offset: usize,
    count: usize,
) -> Result<(), SiftError> {
    let (values, nulls) = crate::abi::pg_leaves::row_cells(slot);
    for i in 0..count {
        let datum = source.map(|s| s.value(i)).transpose()?.flatten();
        values[offset + i].set(datum.unwrap_or_default());
        nulls[offset + i].set(datum.is_none());
    }
    Ok(())
}
pub(super) fn unique_keys(
    hash: &mut crate::two::hash::CTwoHash,
    expressions: Option<&PgList>,
    collations: &mut [u32],
) -> Result<bool, SiftError> {
    unsafe { Ok(c_try(|| crate::two::direct::sift_two_hash_unique_for_exprs(hash, expressions, collations))?) }
}
pub(super) fn preaggregate(
    state: super::abi::TwoState<'_>,
    estate: &mut sift_abi::PgExecutorState,
    mut subplan: Option<&mut sift_pg_base::sys::pg::SubqueryScanState>,
    custom_scan: &mut sift_abi::PgCustomScanState,
    inner_state: &mut sift_abi::handles::SiftAggState,
    outer_spec: &CSiftAggSpec,
    pl: &sift_pg_base::sys::pg::Plan,
    mut hash: Option<&mut crate::two::hash::CTwoHash>,
    fold: &mut crate::two::fold::TwoFold,
    allow_bail: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mut completed: bool;
        let st_p = state_tail(state);
        let es_info = fast_estate(&*ptr::from_mut(estate).cast());
        let snap = u64_p::<c_void>(es_info[0]);
        let css = ptr::from_mut(custom_scan);
        let ist_p = ptr::from_mut(inner_state);
        let ist = agg_state_tail(ist_p.cast());
        let os = outer_spec;
        let gr0 = ist.stats.grans_preagg;
        let css_i = fast_scan(&*css.cast());
        let slot = &*u64_p::<sift_abi::HostSlot>(css_i[1]);
        let (desc, ectx) =
            (sift_pg_sys::pg_slot_desc(slot.as_ptr().cast()).cast::<c_void>(), u64_p::<c_void>(css_i[3]));
        completed = true;
        for k in 0..(ist.nsources as usize) {
            let src = &mut *ist.sources.add(k);
            let icx = c_try(|| sift_mem_allocset_create(st_p.gcx, c"sift agg two inner fallback".as_ptr()))?;
            let mut _mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(icx.cast()));
            let ig = match c_try(|| crate::host::sift_agg_group_new(src.spec, icx.cast(), desc.cast())) {
                Ok(g) => g,
                Err(e) => {
                    _mcxt = None;
                    let del = c_try(|| MemoryContextDelete(icx.cast()));
                    return Err::<bool, _>(e).and(del.map(|()| false));
                }
            };
            let (mut uf, mut keys, mut nk, mut bi) = (false, src.keys, src.nkeys, false);
            let body_res = (|| -> Result<(), SiftError> {
                if src.nrt > 0 {
                    c_try(|| ExecIndexEvalRuntimeKeys(ectx.cast(), src.rtkeys.cast(), src.nrt))?;
                }
                if !ist.star.is_null() && !src.index.is_null() {
                    let in_max = (*(*src.ops).zone).in_keys_max;
                    keys = c_try(|| {
                        sift_agg_star_scan_keys(
                            ist.star.cast(),
                            src.index.cast(),
                            src.keys.cast(),
                            0,
                            in_max,
                            (&raw mut nk).cast(),
                        )
                    })?
                    .cast();
                }
                let f: unsafe extern "C" fn(
                    *const CSiftAggSpec,
                    *mut u8,
                    *const u8,
                    *const CSiftAggSpec,
                    *mut CSiftAggGroup,
                    *mut u8,
                    *mut u8,
                    *mut u8,
                    c_int,
                    *mut u8,
                    *const u8,
                    *mut CSiftAggScanStats,
                    *mut u8,
                    *mut bool,
                ) -> bool = crate::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_two_level.cast());
                let fg = crate::two::fold::sift_two_fold_group(fold);
                let ok = c_try(|| {
                    f(
                        os,
                        fg.cast(),
                        ptr::from_ref(pl).cast(),
                        src.spec,
                        ig,
                        src.heap.cast(),
                        src.index.cast(),
                        keys.cast(),
                        nk,
                        snap.cast(),
                        src.router.cast(),
                        &raw mut ist.stats,
                        ist.star.cast(),
                        &raw mut uf,
                    )
                })?;
                if !ok {
                    if allow_bail && k == 0 && ist.stats.grans_preagg == gr0 && !uf {
                        if st_p.fallback_reason.is_null() {
                            st_p.fallback_reason = c"single-arm preagg bailed before any granule".as_ptr();
                        }
                        bi = true;
                    } else {
                        if st_p.fallback_reason.is_null() {
                            st_p.fallback_reason = c"single-arm preagg fell back to raw".as_ptr();
                        }
                        c_try(|| {
                            sift_two_run_raw(
                                &mut *ist_p.cast(),
                                src,
                                &mut *ig,
                                sift_pg_base::guard::opt_slice_mut(keys.cast(), nk.max(0) as usize),
                                &*snap.cast(),
                            );
                        })?;
                        uf = true;
                    }
                }
                if uf {
                    c_try(|| {
                        crate::two::exec::sift_two_drain_inner_group(
                            state,
                            subplan.as_deref_mut(),
                            &mut *css,
                            &mut *ig,
                            hash.as_deref_mut(),
                            fold,
                        );
                    })?;
                }
                Ok(())
            })();
            drop(_mcxt);
            let end = c_try(|| {
                crate::two::exec::sift_two_note_inner_group(state, ig.as_ref());
                sift_agg_group_free(ig);
                MemoryContextDelete(icx.cast());
            });
            body_res.and(end)?;
            if bi {
                completed = false;
                break;
            }
        }
        if completed {
            c_try(|| {
                crate::host::sift_agg_fuse_detach(&mut ist.arm);
            })?;
            st_p.preagg_grans += ist.stats.grans_preagg.wrapping_sub(gr0);
            st_p.stored_preagg_arms += i32::from(ist.stats.derived_preagg_used);
        }
        Ok(completed)
    }
}
pub(super) fn stream_can_add(
    remaining: Option<&mut PgList>,
    ids: Option<&mut PgList>,
    arm: Option<&PlanState>,
    group_context: Option<&mut sift_abi::HostMemCtx>,
    arm_id: i64,
) -> Result<bool, SiftError> {
    let remaining = remaining.map_or(ptr::null_mut(), ptr::from_mut);
    let ids = ids.map_or(ptr::null_mut(), ptr::from_mut);
    let arm_p = arm.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let group_context = group_context.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let raises = c_try(|| crate::two::direct::sift_two_fold_arm_projection_raises(arm))?;
        Ok(!raises && c_try(|| sift_two_stream_can_add(remaining, ids, arm_p, arm_id as c_int, group_context))?)
    }
}
pub(super) fn scope_level(
    state: super::abi::TwoState<'_>,
    estate: &sift_abi::PgExecutorState,
    inner_state: &mut sift_abi::handles::SiftAggState,
    custom_scan: &mut sift_abi::PgCustomScanState,
    outer_spec: &CSiftAggSpec,
    active_group: &mut CSiftAggGroup,
    plan: &sift_pg_base::sys::pg::Plan,
    hash: Option<&mut crate::two::hash::CTwoHash>,
    arm: Option<&mut PlanState>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut used_scope: bool;
        let st_p = state_tail(state);
        let ist = agg_state_tail(ptr::from_mut(inner_state).cast());
        let css = ptr::from_mut(custom_scan);
        used_scope = false;
        if ist.nsources != 1 || (*ist.spec).route.is_null() {
            return Ok(used_scope);
        }
        let src = &*ist.sources;
        let f_ptr = (*(*src.ops).jsonb).two_scope_level;
        if f_ptr.is_null() {
            return Ok(used_scope);
        }
        let css_i = fast_scan(&*css.cast());
        if src.nrt > 0 {
            c_try(|| ExecIndexEvalRuntimeKeys(u64_p(css_i[3]), src.rtkeys.cast(), src.nrt))?;
        }
        let es_info = fast_estate(&*ptr::from_ref(estate).cast());
        let arm_desc = c_try(|| ExecGetResultType(arm.map_or(ptr::null_mut(), ptr::from_mut)))?;
        let mut delta = false;
        let f: unsafe extern "C" fn(
            *const CSiftAggSpec,
            *mut CSiftAggGroup,
            *const u8,
            *const CSiftAggSpec,
            *mut u8,
            *mut u8,
            *mut u8,
            *mut u8,
            c_int,
            *mut u8,
            *mut u8,
            *mut u8,
            *mut u8,
            *mut bool,
        ) -> bool = crate::abi::pg_leaves::fn_ptr(f_ptr.cast());
        let ps: *mut c_void = css.cast();
        if c_try(|| {
            f(
                outer_spec,
                active_group,
                ptr::from_ref(plan).cast(),
                src.spec,
                ps.cast(),
                src.heap.cast(),
                src.index.cast(),
                src.keys.cast(),
                src.nkeys,
                u64_p(es_info[0]),
                ist.star.cast(),
                hash.map_or(ptr::null_mut(), |h| ptr::from_mut(h).cast()),
                arm_desc.cast(),
                &raw mut delta,
            )
        })? {
            c_try(|| {
                crate::host::sift_agg_fuse_detach(&mut ist.arm);
            })?;
            st_p.scope_served = true;
            st_p.scope_dirty |= delta;
            used_scope = true;
        }
        Ok(used_scope)
    }
}
pub(super) fn projection_raises(arm: Option<&PlanState>) -> Result<bool, SiftError> {
    Ok(sift_pg_base::pg::guard(|| crate::two::direct::sift_two_fold_arm_projection_raises(arm))?)
}
pub(super) fn detach_arm(inner_state: &mut sift_abi::handles::SiftAggState) -> Result<(), SiftError> {
    unsafe {
        let ist = agg_state_tail(ptr::from_mut(inner_state).cast());
        c_try(|| {
            crate::host::sift_agg_fuse_detach(&mut ist.arm);
        })?;
        Ok(())
    }
}
pub(super) fn run_stream(
    state: super::abi::TwoState<'_>,
    remaining: Option<&mut PgList>,
    ids: Option<&mut PgList>,
    dimension: Option<&mut PgList>,
    hash: Option<&mut crate::two::hash::CTwoHash>,
    fold: Option<&mut crate::two::fold::TwoFold>,
) -> Result<*mut u8, SiftError> {
    let arms = remaining.map_or(ptr::null_mut(), ptr::from_mut);
    let arm_ids = ids.map_or(ptr::null_mut(), ptr::from_mut);
    let dim = dimension.map_or(ptr::null_mut(), ptr::from_mut);
    let hash = hash.map_or(ptr::null_mut(), ptr::from_mut);
    let cov = fold.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let st_p = state_tail(state);
        let css_i = fast_scan(&*state.as_ptr().cast());
        let slot = &*u64_p::<sift_abi::HostSlot>(css_i[1]);
        let desc = sift_pg_sys::pg_slot_desc(slot.as_ptr().cast()).cast::<c_void>();
        let (spec, inputs) = (st_p.spec, st_p.inputs);
        let (fcx, hcx, gcx) = (st_p.fold_cx, st_p.hash_cx, st_p.gcx.cast());
        let streamed = &raw mut st_p.streamed;
        Ok(c_try(|| {
            if cov.is_null() {
                sift_two_stream(
                    spec,
                    inputs,
                    arms,
                    arm_ids,
                    dim,
                    ptr::null_mut(),
                    fcx,
                    hcx,
                    gcx,
                    desc.cast(),
                    hash.cast(),
                    streamed,
                )
            } else {
                sift_two_stream_cov(
                    spec,
                    inputs,
                    arms,
                    arm_ids,
                    dim,
                    ptr::null_mut(),
                    fcx,
                    hcx,
                    gcx,
                    desc.cast(),
                    hash.cast(),
                    cov.cast(),
                    ptr::null_mut(),
                    streamed,
                )
            }
        })?
        .cast())
    }
}
pub(super) fn init_groups(state: super::abi::TwoState<'_>) -> Result<sift_pg_base::pg::PgMcxtGuard, SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let css_i = fast_scan(&*state.as_ptr().cast());
        let qcx = u64_p::<sift_abi::HostMemCtx>(css_i[5]);
        let guard = sift_pg_base::pg::PgMcxtGuard::switch(qcx);
        st_p.gcx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg two groups".as_ptr()))?.cast();
        let na = list_len(st_p.arms.cast::<PgList>().as_ref()).max(0) as usize;
        st_p.arm_groups = mcxt_alloc(&*st_p.gcx.cast(), na * size_of::<*mut u8>())?.cast();
        Ok(guard)
    }
}
pub(super) fn stream_fallback(state: super::abi::TwoState<'_>) -> Result<*mut u8, SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let css_i = fast_scan(&*state.as_ptr().cast());
        let slot = &*u64_p::<sift_abi::HostSlot>(css_i[1]);
        let desc = sift_pg_sys::pg_slot_desc(slot.as_ptr().cast()).cast::<c_void>();
        let (dim, dim_ps) = if st_p.ndims != 0 {
            (
                list_nth_ptr(st_p.dims.cast::<PgList>().as_ref(), 0),
                list_nth_ptr((two_custom_ps(state)?).cast::<PgList>().as_ref(), 0),
            )
        } else {
            (ptr::null_mut(), ptr::null_mut())
        };
        Ok(c_try(|| {
            sift_two_stream(
                st_p.spec,
                st_p.inputs,
                st_p.arms,
                st_p.arm_id_attnos,
                dim.cast(),
                dim_ps.cast(),
                st_p.fold_cx,
                st_p.hash_cx,
                st_p.gcx.cast(),
                desc.cast(),
                ptr::null_mut(),
                &raw mut st_p.streamed,
            )
        })?
        .cast())
    }
}
pub(super) fn sort_groups(
    state: super::abi::TwoState<'_>,
    columns: &mut [i16],
    operators: &mut [u32],
    collations: &mut [u32],
    nulls_first: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let css_i = fast_scan(&*state.as_ptr().cast());
        let sl = u64_p::<c_void>(css_i[1]);
        let slot = &*u64_p::<sift_abi::HostSlot>(css_i[1]);
        let td = sift_pg_sys::pg_slot_desc(slot.as_ptr().cast());
        st_p.sorted = c_try(|| {
            tuplesort_begin_heap(
                td.cast(),
                columns.len() as c_int,
                columns.as_mut_ptr(),
                operators.as_mut_ptr(),
                collations.as_mut_ptr(),
                nulls_first.as_mut_ptr(),
                crate::pg::externs::work_mem,
                ptr::null_mut(),
                0,
            )
        })?;
        let mut at = 0;
        loop {
            slot.clear()?;
            if !next_group(st_p, slot, &mut at)? {
                break;
            }
            c_try(|| tuplesort_puttupleslot(st_p.sorted.cast(), sl.cast()))?;
        }
        c_try(|| tuplesort_performsort(st_p.sorted.cast()))?;
        Ok(())
    }
}
pub(super) fn end_sort(sort: &mut sift_pg_base::sys::pg::Tuplesortstate) -> Result<(), SiftError> {
    unsafe {
        c_try(|| tuplesort_end(sort))?;
        Ok(())
    }
}
pub(super) fn inspect_arm(
    state: sift_pg_base::pg::borrow::PgRef<'_, PlanState>,
) -> Result<Option<(*mut u8, *mut u8)>, SiftError> {
    let (_, plan) = crate::host::arm_state(state)?;
    let (subquery, child) = crate::host::arm_scan(state)?;
    let (sub, css, scan_plan) = if subquery {
        let Some(child) = child else { return Ok(None) };
        if crate::host::arm_tree(plan)?.1 {
            return Ok(None);
        }
        (state.as_ptr().cast(), child, crate::host::arm_state(child)?.1)
    } else {
        (ptr::null_mut(), state, plan)
    };
    let (tag, _, custom) = crate::host::arm_details(scan_plan)?;
    Ok((tag == 15 && custom && !crate::host::arm_tree(scan_plan)?.1).then_some((sub, css.as_ptr().cast())))
}
pub(super) fn clear_star(inner_state: &mut sift_abi::handles::SiftAggState, run_preagg: bool) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(ptr::from_mut(inner_state).cast());
        if !run_preagg {
            c_try(|| {
                crate::host::sift_agg_scope_route_clear_star(st.spec.cast(), st.sources, st.nsources);
            })?;
        }
        if run_preagg || !st.star_preopened {
            c_try(|| crate::two::cohorts::sift_two_arm_star_close(inner_state))?;
        }
        Ok(())
    }
}
pub(super) fn close_star(inner_state: &mut sift_abi::handles::SiftAggState) -> Result<(), SiftError> {
    unsafe {
        c_try(|| crate::two::cohorts::sift_two_arm_star_close(inner_state))?;
        Ok(())
    }
}
pub(super) fn compile_grouping(
    t: &crate::two::abi::CTwoPlan,
    gf: &sift_pg_sys::pg::GroupingFunc,
) -> Result<bool, SiftError> {
    unsafe {
        use crate::abi::pg_leaves::node_fields;
        use sift_abi::agg::SAGG_GROUPING;
        use sift_abi::pg::INT4OID;
        let gfp = gf;
        let nargs = list_len(gfp.refs.cast::<PgList>().as_ref());
        let mut ok = (nargs as usize) <= SIFT_AGG_MAX_KEYS && gfp.agglevelsup == 0;
        let mut keys = [0i32; SIFT_AGG_MAX_KEYS];
        if ok {
            let pgc = sift_pg_base::pg::borrow::PgListRef::from_raw(u64_p(node_fields::grouping(live(t.root)?)[0]));
            for (ri, r) in list_iter_int(gfp.refs.cast()).take(nargs as usize).enumerate() {
                let ri = ri as i32;
                let r = r as u32;
                let ki = super::ops::group_position(pgc, r);
                if ki < 0 {
                    ok = false;
                    break;
                }
                keys[ri as usize] = ki;
            }
        }
        if ok {
            let sp = &mut *t.spec;
            let planner = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut());
            let mut call: crate::abi::spec::CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
            call.kind = SAGG_GROUPING;
            call.arg.attno = sp.funcs.count();
            call.restype = INT4OID;
            sp.funcs.push(planner, crate::abi::agg::CSiftAggFunc { nargs, key: keys })?;
            sp.calls.push(planner, call)?;
        }
        Ok(ok)
    }
}
pub(super) fn dimension_widths(state: super::abi::TwoState<'_>) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        for (d, cp) in list_iter_ptr::<u8>(cps.cast()).take(st_p.ndims as usize).enumerate() {
            let td = c_try(|| ExecGetResultType(cp.cast()))?;
            *st_p.dim_ncols.add(d) = sift_pg_base::sys::pg_tupdesc_natts(td.cast());
        }
        Ok(())
    }
}
pub(super) fn init_slot(
    state: super::abi::TwoState<'_>,
    estate: &mut sift_abi::PgExecutorState,
    width: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        let td = c_try(|| {
            sift_pg_sys::pg::tuple_desc((width as c_int).max(1), |td| {
                let mut att = 1i16;
                for cp in list_iter_ptr::<u8>(cps.cast()).take(st_p.ndims as usize) {
                    let dt = ExecGetResultType(cp.cast());
                    let natts = sift_pg_base::sys::pg_tupdesc_natts(dt.cast());
                    for c in 0..natts {
                        TupleDescCopyEntry(td.cast(), att, dt.cast(), (c + 1) as i16);
                        att += 1;
                    }
                }
            })
        })?;
        st_p.dim_slot = c_try(|| ExecInitExtraTupleSlot(estate, td.cast(), &raw const TTSOpsVirtual))?;
        Ok(())
    }
}
fn next_group(st: &crate::two::abi::CTwoStateTail, slot: &sift_abi::HostSlot, at: &mut i32) -> Result<bool, SiftError> {
    unsafe {
        let raw = slot.as_ptr().cast();
        let vals = sift_pg_base::pg::exec::slot_values(raw).cast();
        let nulls = sift_pg_base::pg::exec::slot_isnull(raw);
        loop {
            let last = *at == st.n_arm_groups;
            let group = if last { st.group } else { *st.arm_groups.add(*at as usize) };
            if c_try(|| sift_agg_group_next(group.cast(), vals, nulls))? {
                c_try(|| sift_pg_sys::pg::ExecStoreVirtualTuple(raw))?;
                return Ok(true);
            }
            if last {
                return Ok(false);
            }
            *at += 1;
        }
    }
}
pub(super) fn next_row(state: super::abi::TwoState<'_>) -> Result<*mut u8, SiftError> {
    unsafe {
        let st = state_tail(state);
        let css = fast_scan(&*state.as_ptr().cast());
        let sl = u64_p::<c_void>(css[1]);
        let slot = &*sl.cast::<sift_abi::HostSlot>();
        slot.clear()?;
        let context = (&*u64_p::<sift_abi::PgExprContext>(css[3])).row_memory();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(context.as_ptr());
        let got = if st.sorted.is_null() {
            let mut at = st.arm_group_at;
            let got = next_group(st, slot, &mut at)?;
            st.arm_group_at = at;
            got
        } else {
            let got = c_try(|| {
                tuplesort_gettupleslot(st.sorted.cast(), true, false, st.sorted_slot.cast(), ptr::null_mut())
            })?;
            if got {
                c_try(|| crate::abi::pg_leaves::sift_pwt_copy(sl.cast(), st.sorted_slot.cast()))?;
            }
            got
        };
        Ok(if got { sl.cast() } else { ptr::null_mut() })
    }
}
pub(super) fn end_arms(state: super::abi::TwoState<'_>) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        let all = c_try(|| list_concat_copy(st_p.arms, cps.cast()))?;
        for arm in list_iter_ptr::<u8>(all.cast()) {
            c_try(|| ExecEndNode(arm.cast()))?;
        }
        Ok(())
    }
}
pub(super) fn shutdown_arms(state: super::abi::TwoState<'_>) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        for arm in list_iter_ptr::<u8>(st_p.arms.cast()) {
            c_try(|| ExecShutdownNode(arm.cast()))?;
        }
        Ok(())
    }
}
pub(super) fn rescan_arms(state: super::abi::TwoState<'_>) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let ps: *mut c_void = state.as_ptr().cast();
        for arm in list_iter_ptr::<u8>(st_p.arms.cast()) {
            c_try(|| crate::host::sift_agg_rescan_child(ps.cast(), arm.cast()))?;
        }
        c_try(|| crate::abi::pg_leaves::sift_pwt_rescan(state.as_ptr()))?;
        Ok(())
    }
}
