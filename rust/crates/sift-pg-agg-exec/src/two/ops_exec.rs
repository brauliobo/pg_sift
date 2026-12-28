use crate::abi::entry::sift_two_run_raw;
use crate::abi::pg_leaves::{
    c_try, fast_clear, fast_estate, fast_plan_state, fast_scan, fast_store, fast_tuple, list_len,
    list_nth_ptr, mcxt_alloc, mcxt_switch, opaque, p_u64, u64_p,
};
use crate::abi::pg_sys::{
    CreateTemplateTupleDesc, ExecShutdownNode, TTSOpsVirtual, list_concat_copy,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::state::agg_state_tail;
use crate::group::abi::CSiftAggGroup;
use crate::host::{
    sift_agg_group_free, sift_agg_group_next, sift_agg_star_scan_keys, sift_mem_allocset_create,
};
use crate::shared::externs as pg;
use crate::shared::externs::{
    ExecEndNode, tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot,
    tuplesort_performsort, tuplesort_puttupleslot,
};
use crate::two::abi::state_tail;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::{PlanState, SiftTwoCoverage, TwoFold, TwoHash};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
sift_pg_base::pg_extern! {
    pub fn ExecIndexEvalRuntimeKeys(econtext: *mut sift_abi::PgExprContext, rtkeys: *mut sift_abi::handles::IndexRuntimeKeyInfo, nrt: c_int);
    pub fn ExecGetResultType(ps: *mut sift_abi::handles::PlanState) -> *mut sift_abi::PgTupleDesc;
    pub fn TupleDescCopyEntry(dst: *mut u8, dst_att: i16, src: *mut u8, src_att: i16);
    fn ExecInitExtraTupleSlot(es: *mut sift_abi::PgExecutorState, td: *mut sift_abi::PgTupleDesc, ops: *const sift_abi::handles::TupleTableSlotOps) -> *mut sift_abi::HostSlot;
    fn sift_two_stream(spec: *const CSiftAggSpec, inputs: *mut sift_abi::PgList, arms: *mut sift_abi::PgList, arm_ids: *mut sift_abi::PgList, dim: *mut sift_abi::PgList, dim_ps: *mut PlanState, fold_cx: *mut sift_abi::PgExprContext, hash_cx: *mut sift_abi::PgExprContext, gcx: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, hash: *mut TwoHash, streamed: *mut c_int) -> *mut TwoFold;
    fn sift_two_stream_cov(spec: *const CSiftAggSpec, inputs: *mut sift_abi::PgList, arms: *mut sift_abi::PgList, arm_ids: *mut sift_abi::PgList, dim: *mut sift_abi::PgList, dim_ps: *mut PlanState, fold_cx: *mut sift_abi::PgExprContext, hash_cx: *mut sift_abi::PgExprContext, gcx: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, hash: *mut TwoHash, fold: *mut TwoFold, cov: *mut SiftTwoCoverage, streamed: *mut c_int) -> *mut TwoFold;
    fn sift_two_stream_can_add(arms: *mut sift_abi::PgList, ids: *mut sift_abi::PgList, arm: *mut PlanState, id: c_int, gcx: *mut sift_abi::HostMemCtx) -> bool;
}
pub(super) unsafe fn find_arm_agg_st(mut p: *mut u8) -> Result<*mut u8, SiftError> {
    while !p.is_null() {
        let (scan_kind, child) = crate::host::arm_scan(p.cast())?;
        if scan_kind == 3 {
            p = child.cast();
            continue;
        }
        let (outer, plan) = crate::host::arm_state(p.cast())?;
        let (tag, kind, custom) = crate::host::arm_details(plan)?;
        if tag == 7 || (tag == 8 && (kind == 3 || (kind == 0 && crate::host::arm_tree(plan)?.0))) {
            p = outer.cast();
            continue;
        }
        if tag == 15 && custom {
            return Ok(p);
        }
        break;
    }
    Ok(ptr::null_mut())
}
unsafe fn two_custom_ps(st_ptr: *mut sift_abi::PgCustomScanState) -> Result<*mut u8, SiftError> {
    let mut custom_plans = core::ptr::null_mut();
    let mut slots_pointer2 = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|_| {
            pg::sift_two_pg_slots(st_ptr.cast(), &mut custom_plans, &mut slots_pointer2)
        })?
    };
    Ok(custom_plans.cast())
}
pub(super) unsafe fn store_dimension(
    slot: *mut sift_abi::HostSlot,
    source: *mut u8,
    offset: i64,
    count: i64,
) -> Result<(), SiftError> {
    unsafe {
        let mut ds_i = [0u64; 4];
        let _ = fast_tuple(opaque(slot), opaque(ds_i.as_mut_ptr()));
        let dv = u64_p::<u64>(ds_i[0]);
        let dn = u64_p::<bool>(ds_i[1]);
        let (off, nc) = (offset as usize, count as usize);
        if !source.is_null() {
            let _ = crate::abi::pg_leaves::pg_op(6, &[3, p_u64(source)])?;
            let mut sp_i = [0u64; 4];
            let _ = fast_tuple(opaque(source), opaque(sp_i.as_mut_ptr()));
            let sv = u64_p::<u64>(sp_i[0]);
            let sn = u64_p::<bool>(sp_i[1]);
            ptr::copy_nonoverlapping(sv, dv.add(off), nc);
            ptr::copy_nonoverlapping(sn, dn.add(off), nc);
        } else {
            ptr::write_bytes(dv.add(off), 0, nc);
            ptr::write_bytes(dn.add(off), 1, nc);
        }
        Ok(())
    }
}
pub(super) unsafe fn unique_keys(
    hash: *mut u8,
    expressions: *mut u8,
    collations: *mut u8,
) -> Result<bool, SiftError> {
    unsafe {
        Ok(c_try(|| {
            crate::two::direct::sift_two_hash_unique_for_exprs(
                hash.cast(),
                expressions.cast(),
                collations.cast(),
            )
        })?)
    }
}
pub(super) struct PreaggregateArgs {
    pub(super) state: *mut sift_abi::PgCustomScanState,
    pub(super) estate: *mut sift_abi::PgExecutorState,
    pub(super) subplan: *mut u8,
    pub(super) custom_scan: *mut u8,
    pub(super) inner_state: *mut u8,
    pub(super) outer_spec: *mut CSiftAggSpec,
    pub(super) plan_ptr: u64,
    pub(super) hash_ptr: u64,
    pub(super) fold_ptr: u64,
    pub(super) allow_bail: bool,
}
pub(super) unsafe fn preaggregate(
    PreaggregateArgs {
        state,
        estate,
        subplan,
        custom_scan,
        inner_state,
        outer_spec,
        plan_ptr,
        hash_ptr,
        fold_ptr,
        allow_bail,
    }: PreaggregateArgs,
) -> Result<bool, SiftError> {
    unsafe {
        let mut completed: bool;
        let st_p = state_tail(state);
        let mut es_info = [0u64; 2];
        let _ = fast_estate(opaque(estate), opaque(es_info.as_mut_ptr()));
        let snap = u64_p::<c_void>(es_info[0]);
        let (sub, css) = (subplan, custom_scan);
        let ist = agg_state_tail(inner_state.cast());
        let os = outer_spec;
        let (pl, hash, fold) = (
            u64_p::<c_void>(plan_ptr),
            u64_p::<c_void>(hash_ptr),
            u64_p::<c_void>(fold_ptr),
        );
        let gr0 = ist.stats.grans_preagg;
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(css), opaque(css_i.as_mut_ptr()));
        let mut sl_i = [0u64; 4];
        let _ = fast_tuple(u64_p(css_i[1]), opaque(sl_i.as_mut_ptr()));
        let (desc, ectx) = (u64_p::<c_void>(sl_i[2]), u64_p::<c_void>(css_i[3]));
        completed = true;
        for k in 0..(ist.nsources as usize) {
            let src = &mut *ist.sources.add(k);
            let icx = c_try(|| {
                sift_mem_allocset_create(st_p.gcx, c"sift agg two inner fallback".as_ptr())
            })?;
            let old = mcxt_switch(icx.cast());
            let ig = match c_try(|| {
                crate::host::sift_agg_group_new(src.spec, icx.cast(), desc.cast())
            }) {
                Ok(g) => g,
                Err(e) => {
                    mcxt_switch(old);
                    let _ = c_try(|| MemoryContextDelete(icx.cast()));
                    return Err(e);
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
                ) -> bool =
                    crate::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_two_level.cast());
                let fg = crate::two::fold::sift_two_fold_group(fold.cast());
                let ok = c_try(|| {
                    f(
                        os,
                        fg.cast(),
                        pl.cast_const().cast(),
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
                            st_p.fallback_reason =
                                c"single-arm preagg bailed before any granule".as_ptr();
                        }
                        bi = true;
                    } else {
                        if st_p.fallback_reason.is_null() {
                            st_p.fallback_reason = c"single-arm preagg fell back to raw".as_ptr();
                        }
                        c_try(|| {
                            sift_two_run_raw(
                                inner_state.cast(),
                                core::ptr::from_mut(src).cast(),
                                ig.cast(),
                                keys.cast(),
                                nk,
                                snap.cast(),
                            );
                        })?;
                        uf = true;
                    }
                }
                if uf {
                    c_try(|| {
                        crate::two::exec::sift_two_drain_inner_group(
                            state,
                            sub.cast(),
                            css.cast(),
                            ig.cast(),
                            hash.cast(),
                            fold.cast(),
                        );
                    })?;
                }
                Ok(())
            })();
            mcxt_switch(old);
            let _ = c_try(|| {
                crate::two::exec::sift_two_note_inner_group(state, ig.cast());
                sift_agg_group_free(ig);
                MemoryContextDelete(icx.cast());
            });
            body_res?;
            if bi {
                completed = false;
                break;
            }
        }
        if completed {
            c_try(|| {
                crate::host::sift_agg_fuse_detach(&raw mut ist.arm);
            })?;
            st_p.preagg_grans += ist.stats.grans_preagg.wrapping_sub(gr0);
            st_p.stored_preagg_arms += i32::from(ist.stats.derived_preagg_used);
        }
        Ok(completed)
    }
}
pub(super) struct RunCohortsArgs {
    pub(super) state: *mut sift_abi::PgCustomScanState,
    pub(super) estate: *mut sift_abi::PgExecutorState,
    pub(super) order: *mut u8,
    pub(super) eligible: *mut sift_abi::PgBitmapset,
    pub(super) subs: *mut u8,
    pub(super) scans: *mut u8,
    pub(super) states: u64,
    pub(super) specs: u64,
    pub(super) plans: u64,
    pub(super) hashes: u64,
    pub(super) folds: u64,
    pub(super) groups: u64,
    pub(super) first: i64,
    pub(super) last: i64,
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) allow_bail: bool,
}
pub(super) unsafe fn run_cohorts(
    RunCohortsArgs {
        state,
        estate,
        order,
        eligible,
        subs,
        scans,
        states,
        specs,
        plans,
        hashes,
        folds,
        groups,
        first,
        last,
        start,
        end,
        allow_bail,
    }: RunCohortsArgs,
) -> Result<(), SiftError> {
    unsafe {
        let ists = u64_p::<*mut u8>(states);
        let ord = order.cast::<c_int>();
        c_try(|| {
            crate::two::cohorts::sift_two_run_preagg_cohorts(
                crate::two::cohorts::SiftTwoRunPreaggCohortsArgs {
                    st: state,
                    estate,
                    order: ord,
                    nord: first as c_int,
                    narms: last as c_int,
                    eligible,
                    subs: subs.cast(),
                    csss: scans.cast(),
                    ists: ists.cast(),
                    plans: u64_p(specs),
                    has_pair: allow_bail,
                    pair_a0: start as c_int,
                    pair_a1: end as c_int,
                    hash: u64_p(plans),
                    fold_io: u64_p(hashes),
                    shared_done_io: u64_p(folds),
                    shared_bailed_io: u64_p(groups),
                },
            );
        })
    }
}
pub(super) unsafe fn stream_can_add(
    remaining: *mut u8,
    ids: *mut sift_abi::PgList,
    arm: *mut u8,
    group_context: *mut sift_abi::HostMemCtx,
    arm_id: i64,
) -> Result<bool, SiftError> {
    unsafe {
        let raises = c_try(|| crate::two::direct::sift_two_fold_arm_projection_raises(arm.cast()))?;
        Ok(!raises
            && c_try(|| {
                sift_two_stream_can_add(
                    remaining.cast(),
                    ids,
                    arm.cast(),
                    arm_id as c_int,
                    group_context,
                )
            })?)
    }
}
pub(super) struct ScopeLevelArgs {
    pub(super) state: *mut sift_abi::PgCustomScanState,
    pub(super) estate: *mut sift_abi::PgExecutorState,
    pub(super) inner_state: *mut u8,
    pub(super) custom_scan: *mut u8,
    pub(super) outer_spec: *mut u8,
    pub(super) active_group: *mut u8,
    pub(super) plan_ptr: u64,
    pub(super) hash_ptr: u64,
    pub(super) arm_ptr: u64,
}
pub(super) unsafe fn scope_level(
    ScopeLevelArgs {
        state,
        estate,
        inner_state,
        custom_scan,
        outer_spec,
        active_group,
        plan_ptr,
        hash_ptr,
        arm_ptr,
    }: ScopeLevelArgs,
) -> Result<bool, SiftError> {
    unsafe {
        let mut used_scope: bool;
        let st_p = state_tail(state);
        let ist = agg_state_tail(inner_state.cast());
        let css = custom_scan;
        used_scope = false;
        if ist.nsources != 1 || (*ist.spec).route.is_null() {
            return Ok(used_scope);
        }
        let src = &*ist.sources;
        let f_ptr = (*(*src.ops).jsonb).two_scope_level;
        if f_ptr.is_null() {
            return Ok(used_scope);
        }
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(css), opaque(css_i.as_mut_ptr()));
        if src.nrt > 0 {
            c_try(|| ExecIndexEvalRuntimeKeys(u64_p(css_i[3]), src.rtkeys.cast(), src.nrt))?;
        }
        let mut es_info = [0u64; 2];
        let _ = fast_estate(opaque(estate), opaque(es_info.as_mut_ptr()));
        let arm_desc = c_try(|| ExecGetResultType(u64_p(arm_ptr)))?;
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
        let ps = u64_p::<c_void>(fast_plan_state(opaque(css)));
        if c_try(|| {
            f(
                outer_spec.cast(),
                active_group.cast(),
                u64_p(plan_ptr),
                src.spec,
                ps.cast(),
                src.heap.cast(),
                src.index.cast(),
                src.keys.cast(),
                src.nkeys,
                u64_p(es_info[0]),
                ist.star.cast(),
                u64_p(hash_ptr),
                arm_desc.cast(),
                &raw mut delta,
            )
        })? {
            c_try(|| {
                crate::host::sift_agg_fuse_detach(&raw mut ist.arm);
            })?;
            st_p.scope_served = true;
            st_p.scope_dirty |= delta;
            used_scope = true;
        }
        Ok(used_scope)
    }
}
pub(super) unsafe fn projection_raises(arm: *mut u8) -> Result<bool, SiftError> {
    unsafe {
        Ok(c_try(|| {
            crate::two::direct::sift_two_fold_arm_projection_raises(arm.cast())
        })?)
    }
}
pub(super) unsafe fn detach_arm(inner_state: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let ist = agg_state_tail(inner_state.cast());
        c_try(|| {
            crate::host::sift_agg_fuse_detach(&raw mut ist.arm);
        })?;
        Ok(())
    }
}
pub(super) unsafe fn run_stream(
    state: *mut sift_abi::PgCustomScanState,
    remaining: *mut u8,
    ids: *mut sift_abi::PgList,
    dimension: *mut u8,
    hash: *mut u8,
    fold: *mut u8,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(state), opaque(css_i.as_mut_ptr()));
        let mut sl_i = [0u64; 4];
        let _ = fast_tuple(u64_p(css_i[1]), opaque(sl_i.as_mut_ptr()));
        let desc = u64_p::<c_void>(sl_i[2]);
        let (spec, inputs, arms, arm_ids, dim) =
            (st_p.spec, st_p.inputs, remaining, ids, dimension);
        let (fcx, hcx, gcx, hash, cov) = (st_p.fold_cx, st_p.hash_cx, st_p.gcx.cast(), hash, fold);
        let streamed = &raw mut st_p.streamed;
        Ok(c_try(|| {
            if cov.is_null() {
                sift_two_stream(
                    spec,
                    inputs,
                    arms.cast(),
                    arm_ids,
                    dim.cast(),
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
                    arms.cast(),
                    arm_ids,
                    dim.cast(),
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
pub(super) unsafe fn init_groups(
    state: *mut sift_abi::PgCustomScanState,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let old_context: *mut u8;
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(state), opaque(css_i.as_mut_ptr()));
        let qcx = u64_p::<sift_abi::HostMemCtx>(css_i[5]);
        old_context = mcxt_switch(qcx).cast();
        st_p.gcx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg two groups".as_ptr()))?.cast();
        let na = list_len(st_p.arms).max(0) as usize;
        st_p.arm_groups = mcxt_alloc(st_p.gcx, na * size_of::<*mut u8>())?.cast();
        Ok(old_context)
    }
}
pub(super) unsafe fn stream_fallback(
    state: *mut sift_abi::PgCustomScanState,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(state), opaque(css_i.as_mut_ptr()));
        let mut sl_i = [0u64; 4];
        let _ = fast_tuple(u64_p(css_i[1]), opaque(sl_i.as_mut_ptr()));
        let desc = u64_p::<c_void>(sl_i[2]);
        let (dim, dim_ps) = if st_p.ndims != 0 {
            (
                list_nth_ptr(st_p.dims, 0),
                list_nth_ptr(two_custom_ps(state)?.cast(), 0),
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
pub(super) unsafe fn sort_groups(
    state: *mut sift_abi::PgCustomScanState,
    columns: *mut u8,
    operators: *mut u8,
    collations: *mut u8,
    nulls_first: *mut u8,
    key_count: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(state), opaque(css_i.as_mut_ptr()));
        let sl = u64_p::<c_void>(css_i[1]);
        let mut sl_i = [0u64; 4];
        let _ = fast_tuple(u64_p(css_i[1]), opaque(sl_i.as_mut_ptr()));
        let (vals, nulls, td) = (
            u64_p::<u64>(sl_i[0]),
            u64_p::<bool>(sl_i[1]),
            u64_p::<c_void>(sl_i[2]),
        );
        st_p.sorted = c_try(|| {
            tuplesort_begin_heap(
                td.cast(),
                key_count as c_int,
                columns.cast(),
                operators.cast(),
                collations.cast(),
                nulls_first.cast(),
                crate::pg::externs::work_mem,
                ptr::null_mut(),
                0,
            )
        })?;
        for i in 0..(st_p.n_arm_groups as usize) {
            let ag = (*st_p.arm_groups.add(i)).cast::<CSiftAggGroup>();
            loop {
                let _ = fast_clear(u64_p(css_i[1]));
                if !c_try(|| sift_agg_group_next(ag, vals.cast(), nulls))? {
                    break;
                }
                let _ = fast_store(u64_p(css_i[1]));
                c_try(|| tuplesort_puttupleslot(st_p.sorted.cast(), sl.cast()))?;
            }
        }
        loop {
            let _ = fast_clear(u64_p(css_i[1]));
            if !c_try(|| sift_agg_group_next(st_p.group.cast(), vals.cast(), nulls))? {
                break;
            }
            let _ = fast_store(u64_p(css_i[1]));
            c_try(|| tuplesort_puttupleslot(st_p.sorted.cast(), sl.cast()))?;
        }
        c_try(|| tuplesort_performsort(st_p.sorted.cast()))?;
        Ok(())
    }
}
pub(super) unsafe fn end_sort(sort: *mut u8) -> Result<(), SiftError> {
    unsafe {
        c_try(|| tuplesort_end(sort.cast()))?;
        Ok(())
    }
}
fn arm_plan(state: *mut u8) -> Result<*mut u8, SiftError> {
    let (_, plan) = crate::host::arm_state(state.cast())?;
    Ok(plan.cast())
}
fn has_qual(plan: *mut sift_abi::handles::Plan) -> Result<bool, SiftError> {
    let (_, qual) = crate::host::arm_tree(plan.cast())?;
    Ok(!qual.is_null())
}
pub(super) fn inspect_arm(arm: *mut u8) -> Result<Option<(*mut u8, *mut u8)>, SiftError> {
    let plan = arm_plan(arm)?;
    let (scan_kind, child) = crate::host::arm_scan(arm.cast())?;
    let (sub, css, scan_plan) = if scan_kind == 3 {
        if child.is_null() || has_qual(plan.cast())? {
            return Ok(None);
        }
        (arm, child, arm_plan(child.cast())?)
    } else {
        (ptr::null_mut(), arm.cast(), plan)
    };
    let (tag, _, custom) = crate::host::arm_details(scan_plan.cast())?;
    Ok((tag == 15 && custom && !has_qual(scan_plan.cast())?).then_some((sub, css.cast())))
}
pub(super) unsafe fn clear_star(inner_state: *mut u8, run_preagg: bool) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(inner_state.cast());
        if !run_preagg {
            c_try(|| {
                crate::host::sift_agg_scope_route_clear_star(
                    st.spec.cast(),
                    st.sources.cast(),
                    st.nsources,
                );
            })?;
        }
        if run_preagg || !st.star_preopened {
            c_try(|| crate::two::cohorts::sift_two_arm_star_close(inner_state.cast()))?;
        }
        Ok(())
    }
}
pub(super) unsafe fn close_star(inner_state: *mut u8) -> Result<(), SiftError> {
    unsafe {
        c_try(|| crate::two::cohorts::sift_two_arm_star_close(inner_state.cast()))?;
        Ok(())
    }
}
pub(super) unsafe fn compile_grouping(
    plan: *mut crate::two::abi::CTwoPlan,
    grouping: *mut u8,
) -> Result<bool, SiftError> {
    unsafe {
        use crate::abi::pg_leaves::{list_nth_i32, node_fields};
        use sift_abi::agg::SAGG_GROUPING;
        use sift_abi::pg::INT4OID;
        let t = &*plan;
        let gf = grouping;
        #[repr(C)]
        struct CGroupingFunc {
            _tag: c_int,
            args: *mut c_void,
            refs: *mut sift_abi::PgList,
            cols: *mut c_void,
            agglevelsup: u32,
        }
        let gfp = &*gf.cast::<CGroupingFunc>();
        let nargs = list_len(gfp.refs);
        let mut ok = (nargs as usize) <= SIFT_AGG_MAX_KEYS && gfp.agglevelsup == 0;
        let mut keys = [0i32; SIFT_AGG_MAX_KEYS];
        if ok {
            let pgc = u64_p::<c_void>(node_fields(21, t.root.cast())?[0]);
            for ri in 0..nargs {
                let r = list_nth_i32(gfp.refs, ri) as u32;
                let ki = super::ops::group_position(pgc.cast(), r)?;
                if ki < 0 {
                    ok = false;
                    break;
                }
                keys[ri as usize] = ki;
            }
        }
        if ok {
            let sp = &mut *t.spec;
            let fi = sp.nfuncs as usize;
            let func_ptr = sp.func.cast::<crate::abi::agg::CSiftAggFunc>().add(fi);
            (*func_ptr).nargs = nargs;
            (*func_ptr).key = keys;
            let ai = sp.naggs as usize;
            let call = sp.agg.add(ai);
            *call = core::mem::zeroed();
            (*call).kind = SAGG_GROUPING;
            (*call).arg.attno = sp.nfuncs;
            (*call).restype = INT4OID;
            sp.nfuncs += 1;
            sp.naggs += 1;
        }
        Ok(ok)
    }
}
pub(super) unsafe fn dimension_widths(
    state: *mut sift_abi::PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        for d in 0..(st_p.ndims as usize) {
            let td = c_try(|| ExecGetResultType(list_nth_ptr(cps.cast(), d as c_int).cast()))?;
            *st_p.dim_ncols.add(d) = *(td.cast::<c_int>());
        }
        Ok(())
    }
}
pub(super) unsafe fn init_slot(
    state: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    width: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        let td = c_try(|| CreateTemplateTupleDesc((width as c_int).max(1)))?;
        let mut att = 1i16;
        for d in 0..(st_p.ndims as usize) {
            let dt = c_try(|| ExecGetResultType(list_nth_ptr(cps.cast(), d as c_int).cast()))?;
            let natts = *(dt.cast::<c_int>());
            for c in 0..natts {
                c_try(|| TupleDescCopyEntry(td.cast(), att, dt.cast(), (c + 1) as i16))?;
                att += 1;
            }
        }
        let _ = crate::abi::pg_leaves::pg_op(13, &[0, p_u64(td)])?;
        st_p.dim_slot =
            c_try(|| ExecInitExtraTupleSlot(estate.cast(), td.cast(), &raw const TTSOpsVirtual))?;
        Ok(())
    }
}
pub(super) unsafe fn next_row(
    state: *mut sift_abi::PgCustomScanState,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let next_slot: *mut u8;
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(state), opaque(css_i.as_mut_ptr()));
        let sl = u64_p::<c_void>(css_i[1]);
        let mut sl_i = [0u64; 4];
        let _ = fast_tuple(u64_p(css_i[1]), opaque(sl_i.as_mut_ptr()));
        let (vals, nulls) = (u64_p::<u64>(sl_i[0]), u64_p::<bool>(sl_i[1]));
        let _ = fast_clear(u64_p(css_i[1]));
        let context = crate::host::projection_context(u64_p(css_i[2]), sl, u64_p(css_i[3]))?;
        mcxt_switch(context.cast());
        if !st_p.sorted.is_null() {
            let got = c_try(|| {
                tuplesort_gettupleslot(
                    st_p.sorted.cast(),
                    true,
                    false,
                    st_p.sorted_slot.cast(),
                    ptr::null_mut(),
                )
            })?;
            next_slot = if got {
                let _ = crate::abi::pg_leaves::pg_op(6, &[0, p_u64(sl), p_u64(st_p.sorted_slot)])?;
                sl.cast()
            } else {
                ptr::null_mut()
            };
        } else {
            while st_p.arm_group_at < st_p.n_arm_groups {
                let ag = (*st_p.arm_groups.add(st_p.arm_group_at as usize)).cast::<CSiftAggGroup>();
                if c_try(|| sift_agg_group_next(ag, vals.cast(), nulls))? {
                    let _ = fast_store(u64_p(css_i[1]));
                    next_slot = sl.cast();
                    return Ok(next_slot);
                }
                st_p.arm_group_at += 1;
            }
            if c_try(|| sift_agg_group_next(st_p.group.cast(), vals.cast(), nulls))? {
                let _ = fast_store(u64_p(css_i[1]));
                next_slot = sl.cast();
            } else {
                next_slot = ptr::null_mut();
            }
        }
        Ok(next_slot)
    }
}
pub(super) unsafe fn end_arms(state: *mut sift_abi::PgCustomScanState) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        let all = c_try(|| list_concat_copy(st_p.arms, cps.cast()))?;
        for i in 0..list_len(all) {
            let arm = list_nth_ptr(all, i);
            c_try(|| ExecEndNode(arm.cast()))?;
        }
        Ok(())
    }
}
pub(super) unsafe fn shutdown_arms(
    state: *mut sift_abi::PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        for i in 0..list_len(st_p.arms) {
            let arm = list_nth_ptr(st_p.arms, i);
            c_try(|| ExecShutdownNode(arm.cast()))?;
        }
        Ok(())
    }
}
pub(super) unsafe fn rescan_arms(state: *mut sift_abi::PgCustomScanState) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let ps = u64_p::<c_void>(fast_plan_state(opaque(state)));
        for i in 0..list_len(st_p.arms) {
            let arm = list_nth_ptr(st_p.arms, i);
            c_try(|| crate::host::sift_agg_rescan_child(ps.cast(), arm.cast()))?;
        }
        let _ = crate::abi::pg_leaves::pg_op(11, &[p_u64(state)])?;
        Ok(())
    }
}
