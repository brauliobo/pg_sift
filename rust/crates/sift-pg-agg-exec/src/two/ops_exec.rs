//! Two-level aggregate execution.

use crate::abi::entry::sift_two_run_raw;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::abi::pg_leaves::{
    c_try, fast, list_len, list_nth_ptr, mcxt_alloc, mcxt_switch, p_u64, u64_p,
};
use crate::abi::pg_sys::{
    CreateTemplateTupleDesc, ExecShutdownNode, TTSOpsVirtual, list_concat_copy,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::state::agg_state_tail;
use crate::abi::win_topn::CSiftAggScanSrc;
use crate::group::abi::CSiftAggGroup;
use crate::host::{
    sift_agg_group_free, sift_agg_group_next, sift_agg_star_scan_keys, sift_mem_allocset_create,
};
use crate::shared::externs::{
    ExecEndNode, tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot,
    tuplesort_performsort, tuplesort_puttupleslot,
};
use crate::shared::pg_host::CTgvIo;
use crate::two::abi::state_tail;
use sift_pg_base::abi::externs::MemoryContextDelete;

unsafe extern "C" {
    pub fn ExecIndexEvalRuntimeKeys(econtext: *mut c_void, rtkeys: *mut c_void, nrt: c_int);
    pub fn ExecGetResultType(ps: *mut c_void) -> *mut c_void;
    pub fn TupleDescCopyEntry(dst: *mut c_void, dst_att: i16, src: *mut c_void, src_att: i16);
    fn ExecInitExtraTupleSlot(es: *mut c_void, td: *mut c_void, ops: *const c_void) -> *mut c_void;
    fn sift_two_stream(
        spec: *const CSiftAggSpec,
        inputs: *mut c_void,
        arms: *mut c_void,
        arm_ids: *mut c_void,
        dim: *mut c_void,
        dim_ps: *mut c_void,
        fold_cx: *mut c_void,
        hash_cx: *mut c_void,
        gcx: *mut c_void,
        desc: *mut c_void,
        hash: *mut c_void,
        streamed: *mut c_int,
    ) -> *mut c_void;
    fn sift_two_stream_cov(
        spec: *const CSiftAggSpec,
        inputs: *mut c_void,
        arms: *mut c_void,
        arm_ids: *mut c_void,
        dim: *mut c_void,
        dim_ps: *mut c_void,
        fold_cx: *mut c_void,
        hash_cx: *mut c_void,
        gcx: *mut c_void,
        desc: *mut c_void,
        hash: *mut c_void,
        fold: *mut c_void,
        cov: *mut c_void,
        streamed: *mut c_int,
    ) -> *mut c_void;
    fn sift_two_stream_can_add(
        arms: *mut c_void,
        ids: *mut c_void,
        arm: *mut c_void,
        id: c_int,
        gcx: *mut c_void,
    ) -> bool;
}

pub(super) unsafe fn find_arm_agg_st(mut p: *mut c_void) -> Result<*mut c_void, SiftError> {
    while !p.is_null() {
        let info = crate::host::ca_call(23, 1, 0, p, ptr::null_mut())?;
        if info.w[1] == 3 {
            let [_, child, ..] = info.p;
            p = child;
            continue;
        }
        let [_, _, outer, _, plan, ..] = crate::host::ca_call(23, 0, 0, p, ptr::null_mut())?.p;
        let meta = crate::host::ca_call(24, 1, 0, plan, ptr::null_mut())?;
        let [_, _, _, tag, kind, ..] = meta.w;
        let [_, _, custom, ..] = meta.b;
        if tag == 7
            || (tag == 8
                && (kind == 3
                    || (kind == 0 && {
                        let [_, _, _, sort, ..] =
                            crate::host::ca_call(24, 0, 0, plan, ptr::null_mut())?.b;
                        sort
                    })))
        {
            p = outer;
            continue;
        }
        if tag == 15 && custom {
            return Ok(p);
        }
        break;
    }
    Ok(ptr::null_mut())
}

pub(super) unsafe fn state_op(io: &mut CTgvIo) -> Result<(), SiftError> {
    // SAFETY: The custom-scan state operation executes under the C host error boundary.
    crate::guard::host_try(|err| unsafe {
        crate::shared::externs::sift_tgv_two_op(crate::shared::pg_host::TWO_OP_STATE_CSS, io, err)
    })
}

unsafe fn two_custom_ps(st_ptr: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut io_q = CTgvIo::default().ptrs((st_ptr,));
    unsafe { state_op(&mut io_q)? };
    let [_, custom_plans, ..] = io_q.p;
    Ok(custom_plans)
}

pub(super) unsafe fn store_dimension(
    slot: *mut c_void,
    source: *mut c_void,
    offset: i64,
    count: i64,
) -> Result<(), SiftError> {
    unsafe {
        let mut ds_i = [0u64; 4];
        let _ = fast(17, p_u64(slot), p_u64(ds_i.as_mut_ptr()), 0);
        let dv = u64_p::<u64>(ds_i[0]);
        let dn = u64_p::<bool>(ds_i[1]);
        let off = offset as usize;
        let nc = count as usize;
        if !source.is_null() {
            let _ = crate::abi::pg_leaves::pg_op(6, &[3, p_u64(source)])?;
            let mut sp_i = [0u64; 4];
            let _ = fast(17, p_u64(source), p_u64(sp_i.as_mut_ptr()), 0);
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
    hash: *mut c_void,
    expressions: *mut c_void,
    collations: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        Ok(c_try(|| {
            crate::two::direct::sift_two_hash_unique_for_exprs(
                hash.cast(),
                expressions,
                collations.cast(),
            )
        })?)
    }
}

pub(super) unsafe fn preaggregate(
    state: *mut c_void,
    estate: *mut c_void,
    subplan: *mut c_void,
    custom_scan: *mut c_void,
    inner_state: *mut c_void,
    outer_spec: *mut c_void,
    plan_ptr: u64,
    hash_ptr: u64,
    fold_ptr: u64,
    allow_bail: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mut completed: bool;
        let st_p = state_tail(state);
        let mut es_info = [0u64; 2];
        let _ = fast(24, p_u64(estate), p_u64(es_info.as_mut_ptr()), 0);
        let snap = u64_p::<c_void>(es_info[0]);
        let (sub, css) = (subplan, custom_scan);
        let ist = agg_state_tail(inner_state);
        let os = outer_spec.cast::<CSiftAggSpec>();
        let (pl, hash, fold) = (
            u64_p::<c_void>(plan_ptr),
            u64_p::<c_void>(hash_ptr),
            u64_p::<c_void>(fold_ptr),
        );
        let gr0 = ist.stats.grans_preagg;
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(css), p_u64(css_i.as_mut_ptr()), 0);
        let mut sl_i = [0u64; 4];
        let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
        let (desc, ectx) = (u64_p::<c_void>(sl_i[2]), u64_p::<c_void>(css_i[3]));
        completed = true;
        for k in 0..(ist.nsources as usize) {
            let src = &mut *ist.sources.add(k);
            let icx = c_try(|| {
                sift_mem_allocset_create(st_p.gcx.cast(), c"sift agg two inner fallback".as_ptr())
            })?;
            let old = mcxt_switch(icx.cast());
            let ig = match c_try(|| {
                crate::host::sift_agg_group_new(src.spec.cast(), icx.cast(), desc)
            }) {
                Ok(g) => g.cast::<CSiftAggGroup>(),
                Err(e) => {
                    mcxt_switch(old);
                    let _ = c_try(|| MemoryContextDelete(icx.cast()));
                    return Err(e);
                }
            };
            let mut uf = false;
            let mut keys = src.keys;
            let mut nk = src.nkeys;
            let mut bi = false;
            let body_res = (|| -> Result<(), SiftError> {
                if src.nrt > 0 {
                    c_try(|| ExecIndexEvalRuntimeKeys(ectx, src.rtkeys, src.nrt))?;
                }
                if !ist.star.is_null() && !src.index.is_null() {
                    let in_max = (*(*src.ops).zone).in_keys_max;
                    keys = c_try(|| {
                        sift_agg_star_scan_keys(
                            ist.star,
                            src.index.cast(),
                            src.keys,
                            0,
                            in_max,
                            (&raw mut nk).cast(),
                        )
                    })?;
                }
                let f: unsafe extern "C" fn(
                    *const CSiftAggSpec,
                    *mut c_void,
                    *const c_void,
                    *const CSiftAggSpec,
                    *mut CSiftAggGroup,
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    c_int,
                    *mut c_void,
                    *const c_void,
                    *mut CSiftAggScanStats,
                    *mut c_void,
                    *mut bool,
                ) -> bool = crate::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_two_level);
                let fg = crate::two::fold::sift_two_fold_group(fold.cast());
                let ok = c_try(|| {
                    f(
                        os,
                        fg,
                        pl,
                        src.spec,
                        ig,
                        src.heap.cast(),
                        src.index.cast(),
                        keys,
                        nk,
                        snap,
                        src.router,
                        &raw mut ist.stats,
                        ist.star,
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
                                inner_state,
                                (src as *mut CSiftAggScanSrc).cast(),
                                ig.cast(),
                                keys,
                                nk,
                                snap,
                            );
                        })?;
                        uf = true;
                    }
                }
                if uf {
                    c_try(|| {
                        crate::two::exec::sift_two_drain_inner_group(
                            state,
                            sub,
                            css,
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

pub(super) unsafe fn run_cohorts(
    state: *mut c_void,
    estate: *mut c_void,
    order: *mut c_void,
    eligible: *mut c_void,
    subs: *mut c_void,
    scans: *mut c_void,
    states: u64,
    specs: u64,
    plans: u64,
    hashes: u64,
    folds: u64,
    groups: u64,
    first: i64,
    last: i64,
    start: i64,
    end: i64,
    allow_bail: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let ists = u64_p::<*mut c_void>(states);
        let ord = order.cast::<c_int>();
        c_try(|| {
            crate::two::cohorts::sift_two_run_preagg_cohorts(
                state,
                estate,
                ord,
                first as c_int,
                last as c_int,
                eligible,
                subs.cast(),
                scans.cast(),
                ists,
                u64_p(specs),
                allow_bail,
                start as c_int,
                end as c_int,
                u64_p(plans),
                u64_p(hashes),
                u64_p(folds),
                u64_p(groups),
            );
        })?;
        Ok(agg_state_tail(*ists.add((*ord) as usize)).star_preopened)
    }
}

pub(super) unsafe fn stream_can_add(
    remaining: *mut c_void,
    ids: *mut c_void,
    arm: *mut c_void,
    group_context: *mut c_void,
    arm_id: i64,
) -> Result<bool, SiftError> {
    unsafe {
        let raises = c_try(|| crate::two::direct::sift_two_fold_arm_projection_raises(arm))?;
        Ok(!raises
            && c_try(|| {
                sift_two_stream_can_add(remaining, ids, arm, arm_id as c_int, group_context)
            })?)
    }
}

pub(super) unsafe fn scope_level(
    state: *mut c_void,
    estate: *mut c_void,
    inner_state: *mut c_void,
    custom_scan: *mut c_void,
    outer_spec: *mut c_void,
    active_group: *mut c_void,
    plan_ptr: u64,
    hash_ptr: u64,
    arm_ptr: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut used_scope: bool;
        let st_p = state_tail(state);
        let ist = agg_state_tail(inner_state);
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
        let _ = fast(18, p_u64(css), p_u64(css_i.as_mut_ptr()), 0);
        if src.nrt > 0 {
            c_try(|| ExecIndexEvalRuntimeKeys(u64_p(css_i[3]), src.rtkeys, src.nrt))?;
        }
        let mut es_info = [0u64; 2];
        let _ = fast(24, p_u64(estate), p_u64(es_info.as_mut_ptr()), 0);
        let arm_desc = c_try(|| ExecGetResultType(u64_p(arm_ptr)))?;
        let mut delta = false;
        let f: unsafe extern "C" fn(
            *const CSiftAggSpec,
            *mut CSiftAggGroup,
            *const c_void,
            *const CSiftAggSpec,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            c_int,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut bool,
        ) -> bool = crate::abi::pg_leaves::fn_ptr(f_ptr);
        let ps = u64_p::<c_void>(fast(15, 4, p_u64(css), 0));
        if c_try(|| {
            f(
                outer_spec.cast(),
                active_group.cast(),
                u64_p(plan_ptr),
                src.spec,
                ps,
                src.heap.cast(),
                src.index.cast(),
                src.keys,
                src.nkeys,
                u64_p(es_info[0]),
                ist.star,
                u64_p(hash_ptr),
                arm_desc,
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

pub(super) unsafe fn projection_raises(arm: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        Ok(c_try(|| {
            crate::two::direct::sift_two_fold_arm_projection_raises(arm)
        })?)
    }
}

pub(super) unsafe fn detach_arm(inner_state: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let ist = agg_state_tail(inner_state);
        c_try(|| {
            crate::host::sift_agg_fuse_detach(&raw mut ist.arm);
        })?;

        Ok(())
    }
}

pub(super) unsafe fn run_stream(
    state: *mut c_void,
    remaining: *mut c_void,
    ids: *mut c_void,
    dimension: *mut c_void,
    hash: *mut c_void,
    fold: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(state), p_u64(css_i.as_mut_ptr()), 0);
        let mut sl_i = [0u64; 4];
        let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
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
                    arms,
                    arm_ids,
                    dim,
                    ptr::null_mut(),
                    fcx,
                    hcx,
                    gcx,
                    desc,
                    hash,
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
                    desc,
                    hash,
                    cov,
                    ptr::null_mut(),
                    streamed,
                )
            }
        })?)
    }
}

pub(super) unsafe fn init_groups(state: *mut c_void) -> Result<*mut c_void, SiftError> {
    unsafe {
        let old_context: *mut c_void;

        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(state), p_u64(css_i.as_mut_ptr()), 0);
        let qcx = u64_p::<sift_abi::HostMemCtx>(css_i[5]);
        old_context = mcxt_switch(qcx).cast();
        st_p.gcx =
            c_try(|| sift_mem_allocset_create(qcx.cast(), c"sift agg two groups".as_ptr()))?.cast();
        let na = list_len(st_p.arms).max(0) as usize;
        st_p.arm_groups = mcxt_alloc(st_p.gcx, na * size_of::<*mut c_void>())?.cast();

        Ok(old_context)
    }
}

pub(super) unsafe fn stream_fallback(state: *mut c_void) -> Result<*mut c_void, SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(state), p_u64(css_i.as_mut_ptr()), 0);
        let mut sl_i = [0u64; 4];
        let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
        let desc = u64_p::<c_void>(sl_i[2]);
        let (dim, dim_ps) = if st_p.ndims != 0 {
            (
                list_nth_ptr(st_p.dims, 0),
                list_nth_ptr(two_custom_ps(state)?, 0),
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
                dim,
                dim_ps,
                st_p.fold_cx,
                st_p.hash_cx,
                st_p.gcx.cast(),
                desc,
                ptr::null_mut(),
                &raw mut st_p.streamed,
            )
        })?)
    }
}

pub(super) unsafe fn sort_groups(
    state: *mut c_void,
    columns: *mut c_void,
    operators: *mut c_void,
    collations: *mut c_void,
    nulls_first: *mut c_void,
    key_count: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(state), p_u64(css_i.as_mut_ptr()), 0);
        let sl = u64_p::<c_void>(css_i[1]);
        let mut sl_i = [0u64; 4];
        let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
        let (vals, nulls, td) = (
            u64_p::<u64>(sl_i[0]),
            u64_p::<bool>(sl_i[1]),
            u64_p::<c_void>(sl_i[2]),
        );
        st_p.sorted = c_try(|| {
            tuplesort_begin_heap(
                td,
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
                let _ = fast(6, css_i[1], 0, 0);
                if !c_try(|| sift_agg_group_next(ag, vals.cast(), nulls))? {
                    break;
                }
                let _ = fast(6, css_i[1], 1, 0);
                c_try(|| tuplesort_puttupleslot(st_p.sorted, sl))?;
            }
        }
        loop {
            let _ = fast(6, css_i[1], 0, 0);
            if !c_try(|| sift_agg_group_next(st_p.group.cast(), vals.cast(), nulls))? {
                break;
            }
            let _ = fast(6, css_i[1], 1, 0);
            c_try(|| tuplesort_puttupleslot(st_p.sorted, sl))?;
        }
        c_try(|| tuplesort_performsort(st_p.sorted))?;

        Ok(())
    }
}

pub(super) unsafe fn end_sort(sort: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        c_try(|| tuplesort_end(sort))?;
        Ok(())
    }
}

fn arm_plan(state: *mut c_void) -> Result<*mut c_void, SiftError> {
    let [_, _, _, _, plan, ..] = crate::host::ca_call(23, 0, 0, state, ptr::null_mut())?.p;
    Ok(plan)
}
fn has_qual(plan: *mut c_void) -> Result<bool, SiftError> {
    let [_, _, _, _, _, qual, ..] = crate::host::ca_call(24, 0, 0, plan, ptr::null_mut())?.p;
    Ok(!qual.is_null())
}

pub(super) fn inspect_arm(
    arm: *mut c_void,
) -> Result<Option<(*mut c_void, *mut c_void)>, SiftError> {
    let plan = arm_plan(arm)?;
    let info = crate::host::ca_call(23, 1, 0, arm, ptr::null_mut())?;
    let (sub, css, scan_plan) = if info.w[1] == 3 {
        let [_, child, ..] = info.p;
        if child.is_null() || has_qual(plan)? {
            return Ok(None);
        }
        (arm, child, arm_plan(child)?)
    } else {
        (ptr::null_mut(), arm, plan)
    };
    let meta = crate::host::ca_call(24, 1, 0, scan_plan, ptr::null_mut())?;
    let [_, _, custom, ..] = meta.b;
    Ok((meta.w[3] == 15 && custom && !has_qual(scan_plan)?).then_some((sub, css)))
}

pub(super) unsafe fn clear_star(
    inner_state: *mut c_void,
    run_preagg: bool,
) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(inner_state);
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
            c_try(|| crate::two::cohorts::sift_two_arm_star_close(inner_state))?;
        }

        Ok(())
    }
}

pub(super) unsafe fn close_star(inner_state: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        c_try(|| crate::two::cohorts::sift_two_arm_star_close(inner_state))?;

        Ok(())
    }
}

pub(super) unsafe fn compile_grouping(
    plan: *mut c_void,
    grouping: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        use crate::abi::pg_leaves::{list_nth_i32, node_fields};
        use crate::two::abi::CTwoPlan;
        use sift_abi::agg::SAGG_GROUPING;
        use sift_abi::pg::INT4OID;
        let t = &*plan.cast::<CTwoPlan>();
        let gf = grouping;
        // Read GroupingFunc refs & agglevelsup via ast_bridge? Actually GroupingFunc has simple layout: Expr(4)+pad(4)+args(8)+refs(8)+cols(8)+agglevelsup(4).
        #[repr(C)]
        struct CGroupingFunc {
            _tag: c_int,
            args: *mut c_void,
            refs: *mut c_void,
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
                let ki = super::ops::group_position(pgc, r)?;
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

pub(super) unsafe fn dimension_widths(state: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        for d in 0..(st_p.ndims as usize) {
            let td = c_try(|| ExecGetResultType(list_nth_ptr(cps, d as c_int)))?;
            *st_p.dim_ncols.add(d) = *(td.cast::<c_int>());
        }

        Ok(())
    }
}

pub(super) unsafe fn init_slot(
    state: *mut c_void,
    estate: *mut c_void,
    width: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        let td = c_try(|| CreateTemplateTupleDesc((width as c_int).max(1)))?;
        let mut att: i16 = 1;
        for d in 0..(st_p.ndims as usize) {
            let dt = c_try(|| ExecGetResultType(list_nth_ptr(cps, d as c_int)))?;
            let natts = *(dt.cast::<c_int>());
            for c in 0..natts {
                c_try(|| TupleDescCopyEntry(td, att, dt, (c + 1) as i16))?;
                att += 1;
            }
        }
        let _ = crate::abi::pg_leaves::pg_op(13, &[0, p_u64(td)])?;
        st_p.dim_slot = c_try(|| ExecInitExtraTupleSlot(estate, td, &raw const TTSOpsVirtual))?;

        Ok(())
    }
}

pub(super) unsafe fn next_row(state: *mut c_void) -> Result<*mut c_void, SiftError> {
    unsafe {
        let next_slot: *mut c_void;
        let st_p = state_tail(state);
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(state), p_u64(css_i.as_mut_ptr()), 0);
        let sl = u64_p::<c_void>(css_i[1]);
        let mut sl_i = [0u64; 4];
        let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
        let (vals, nulls) = (u64_p::<u64>(sl_i[0]), u64_p::<bool>(sl_i[1]));
        let _ = fast(6, css_i[1], 0, 0);
        let mut ca_ec = crate::shared::plan_node::CoreAArgs::default();
        ca_ec.w[0] = 8;
        ca_ec.s[0] = 2;
        let [_, expr_context, slot, projection, ..] = &mut ca_ec.p;
        *expr_context = u64_p(css_i[2]);
        *slot = sl;
        *projection = u64_p(css_i[3]);
        crate::host::ca_op(32, &mut ca_ec)?;
        let [_, _, _, _, _, _, context, ..] = ca_ec.p;
        mcxt_switch(context.cast());
        if !st_p.sorted.is_null() {
            let got = c_try(|| {
                tuplesort_gettupleslot(st_p.sorted, true, false, st_p.sorted_slot, ptr::null_mut())
            })?;
            next_slot = if got {
                let _ = crate::abi::pg_leaves::pg_op(6, &[0, p_u64(sl), p_u64(st_p.sorted_slot)])?;
                sl
            } else {
                ptr::null_mut()
            };
        } else {
            while st_p.arm_group_at < st_p.n_arm_groups {
                let ag = (*st_p.arm_groups.add(st_p.arm_group_at as usize)).cast::<CSiftAggGroup>();
                if c_try(|| sift_agg_group_next(ag, vals.cast(), nulls))? {
                    let _ = fast(6, css_i[1], 1, 0);
                    next_slot = sl;
                    return Ok(next_slot);
                }
                st_p.arm_group_at += 1;
            }
            if c_try(|| sift_agg_group_next(st_p.group.cast(), vals.cast(), nulls))? {
                let _ = fast(6, css_i[1], 1, 0);
                next_slot = sl;
            } else {
                next_slot = ptr::null_mut();
            }
        }

        Ok(next_slot)
    }
}

pub(super) unsafe fn end_arms(state: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let cps = two_custom_ps(state)?;
        let all = c_try(|| list_concat_copy(st_p.arms, cps))?;
        for i in 0..list_len(all) {
            let arm = list_nth_ptr(all, i);
            c_try(|| ExecEndNode(arm))?;
        }

        Ok(())
    }
}

pub(super) unsafe fn shutdown_arms(state: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        for i in 0..list_len(st_p.arms) {
            let arm = list_nth_ptr(st_p.arms, i);
            c_try(|| ExecShutdownNode(arm))?;
        }

        Ok(())
    }
}

pub(super) unsafe fn rescan_arms(state: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let ps = u64_p::<c_void>(fast(15, 4, p_u64(state), 0));
        for i in 0..list_len(st_p.arms) {
            let arm = list_nth_ptr(st_p.arms, i);
            c_try(|| crate::host::sift_agg_rescan_child(ps, arm))?;
        }
        let _ = crate::abi::pg_leaves::pg_op(11, &[p_u64(state)])?;

        Ok(())
    }
}
