use super::{SpecRingPutRsArgs, sift_agg_elem_eval_cols, spec_ring_get_rs, spec_ring_put_rs};
use crate::common::{err_failed, host_alloc_in};
use crate::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JOINED_DIM};
pub(crate) use crate::leaf::ops::{
    sift_pg_map_list_append, sift_pg_map_probe_preagg_index, sift_pg_map_spec_probe_meta,
    sift_pg_map_stored_candidates, sift_pg_map_stored_open, sift_pg_map_two_filter_dims_ok,
    sift_pg_map_two_finish_dead_lookup,
};
use crate::map::abi::{
    CMapBindLayout, CMapLazyStored, CMapPreagg, CMapPreaggStored, CMapTwoExtPlan, CMapUnRun,
    SIFT_AGG_MAX_KEYS,
};
use crate::map::contract::{map_layout_req_dims_ok_rs, sift_pg_map_elem_filter_only};
use crate::map::dim::init::{
    sift_pg_map_cells_month_key_ok, sift_pg_map_host_schema, sift_pg_map_list_nth,
};
use crate::map::emit::part::{
    map_plan_layout_preds_ok_rs, map_sort_stored_rs, sift_pg_map_bms_free, sift_pg_map_list_len,
};
use crate::map_helpers::{map_key_bin, map_preagg_preferred};
use crate::preagg::elem::dicts::sift_agg_preagg_fn_ok;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::source_preds::{SiftPreaggCubeCoversPredsArgs, sift_preagg_cube_covers_preds};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SAGG_COUNT;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::unnest_cells::{
    sift_agg_cells_agg_ok, sift_agg_cells_range_dim,
};
use sift_pg_agg_exec::compat::execution_kernels::unnest_plan_ffi::sift_agg_elem_int_bits;
use sift_pg_agg_exec::consts::SIFT_AGG_ORD_LEAF;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::abi::SAGG_SRC_ATTR;
use sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM;
use sift_pg_f2_storage::consts::{SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
pub(super) unsafe fn lookup_elem_slot(ext: *const CMapTwoExtPlan, arg: &CSiftAggCol) -> c_int {
    if arg.derive != 0 {
        return -1;
    }
    if arg.src == SAGG_SRC_ELEM {
        return arg.slot;
    }
    unsafe {
        if !ext.is_null()
            && arg.src == SAGG_SRC_DIM
            && arg.dim == SIFT_AGG_JOINED_DIM
            && arg.slot >= 0
            && arg.slot < (*ext).njexpr
            && !(*ext).jexpr_elem_slot.is_null()
        {
            return c_int::from(*(*ext).jexpr_elem_slot.add(arg.slot as usize));
        }
    }
    -1
}
#[inline]
unsafe fn sift_agg_elem_null_cast_raises(el: *const c_void, kind: c_int) -> bool {
    unsafe {
        sift_pg_agg_plan::plan::unnest::elements::sift_agg_elem_null_cast_raises(el.cast(), kind)
    }
}
use sift_pg_agg_plan::plan::unnest::cells::vqual::sift_agg_cells_may_raise;
use sift_pg_agg_plan::plan::unnest::cells::vqual::sift_agg_cells_vqual_ok;
#[inline]
unsafe fn sift_agg_two_dead_jexpr_elem(
    x: *const c_void,
    mapped_rcol: c_int,
    je: *const sift_abi::PgNode,
    eslot_out: *mut c_int,
) -> bool {
    unsafe {
        sift_pg_agg_plan::plan::unnest::cells::two_dead::sift_agg_two_dead_jexpr_elem(
            x.cast(),
            mapped_rcol,
            je.cast(),
            eslot_out,
        )
    }
}
use sift_pg_agg_plan::plan::node::datum::sift_agg_key_generic;
use sift_pg_agg_plan::plan::node::datum::sift_agg_type_native;
use sift_pg_agg_plan::plan::unnest::cells::sift_agg_raw_elem_cols;
pub(crate) unsafe fn map_materialize_lazy_stored_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mr = &mut *m;
        let heap = (*mr.u).vet_heap;
        let base = (*mr.u).host;
        let mut added = false;
        let nlazy = sift_pg_map_list_len(mr.lazy_stored.cast());
        let pgen = (*(*o).desc).part_gen;
        for i in 0..nlazy {
            let cand =
                &mut *sift_pg_map_list_nth(mr.lazy_stored.cast(), i).cast::<CMapLazyStored>();
            if cand.opened || cand.rej_part_gen == pgen {
                continue;
            }
            if !map_plan_layout_preds_ok_rs(m, o, &cand.plan_layout, cand.implied, -1, true, err) {
                return_on_error!(err);
                continue;
            }
            cand.opened = true;
            let st = host_alloc_in(
                ptr::null_mut::<HostMemCtx>(),
                size_of::<CMapPreaggStored>(),
                8,
                true,
            );
            if st.is_null() {
                return;
            }
            let opened = sift_pg_map_stored_open(
                st.cast(),
                heap.cast(),
                base.cast(),
                cand.oid,
                (*mr.spec).fact_quals,
                (*(*mr.u).x).elem.group_leaf,
                err,
            );
            return_on_error!(err);
            if opened {
                mr.stored = sift_pg_map_list_append(mr.stored.cast(), st.cast(), err).cast();
                return_on_error!(err);
                added = true;
            } else {
                crate::common::host_free_ptr(st);
            }
        }
        if added {
            map_sort_stored_rs(m, heap.cast(), base.cast(), err);
        }
    }
}
struct CachedMapPreaggSpecRsArgs<'a0, 'a1, 'a2> {
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    oid: u32,
    fact_quals: *const c_void,
    schema: *const CSiftColSchema,
    preds: *const SiftColPred,
    npred: c_int,
    group_leaf_out: &'a0 mut c_int,
    gran_out: &'a1 mut u32,
    layout_out: *mut CMapBindLayout,
    implied_out: &'a2 mut *mut sift_abi::PgBitmapset,
    err: *mut SiftErrBuf,
}
unsafe fn cached_map_preagg_spec_rs(
    CachedMapPreaggSpecRsArgs {
        heap,
        base,
        oid,
        fact_quals,
        schema,
        preds,
        npred,
        group_leaf_out,
        gran_out,
        layout_out,
        implied_out,
        err,
    }: CachedMapPreaggSpecRsArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        *implied_out = ptr::null_mut();
        let mut base_oid = 0u32;
        let mut inval = 0u64;
        let mut cid = 0u32;
        sift_pg_map_spec_probe_meta(base.cast(), &mut base_oid, &mut inval, &mut cid);
        let mut gran_u = SIFT_PREAGG_PART;
        let hit = spec_ring_get_rs(
            oid,
            base_oid,
            inval,
            cid,
            group_leaf_out,
            &mut gran_u,
            layout_out.cast::<u8>(),
        );
        if hit != 0 {
            if hit > 0 {
                *gran_out = gran_u;
            }
            return hit > 0;
        }
        let mut busy = false;
        let mut has_pred = false;
        let mut group_leaf = -1;
        let mut layout: CMapBindLayout = core::mem::zeroed();
        let mut implied = ptr::null_mut();
        let ok = sift_pg_map_probe_preagg_index(
            heap.cast(),
            base.cast(),
            oid,
            base_oid,
            fact_quals,
            schema,
            preds,
            npred,
            &mut busy,
            &mut has_pred,
            &mut group_leaf,
            &mut gran_u,
            &mut layout,
            &mut implied,
            err,
        );
        if err_failed(err) || busy {
            return false;
        }
        if !has_pred {
            spec_ring_put_rs(SpecRingPutRsArgs {
                oid,
                base_oid,
                inval,
                cid,
                ok,
                group_leaf,
                gran: gran_u,
                layout: ptr::addr_of!(layout).cast::<u8>(),
            });
        }
        if !ok {
            return false;
        }
        *group_leaf_out = group_leaf;
        *gran_out = gran_u;
        *layout_out = layout;
        *implied_out = implied;
        true
    }
}
pub(crate) unsafe fn map_preagg_oid_matches_group_leaf(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    oid: u32,
    fact_quals: *const c_void,
    schema: *const CSiftColSchema,
    want_group_leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut cand_group_leaf = -1;
        let mut gran = SIFT_PREAGG_PART;
        let mut layout: CMapBindLayout = core::mem::zeroed();
        let mut implied = ptr::null_mut();
        let ok = cached_map_preagg_spec_rs(CachedMapPreaggSpecRsArgs {
            heap,
            base,
            oid,
            fact_quals,
            schema,
            preds: ptr::null(),
            npred: 0,
            group_leaf_out: &mut cand_group_leaf,
            gran_out: &mut gran,
            layout_out: &mut layout,
            implied_out: &mut implied,
            err,
        });
        sift_pg_map_bms_free(implied);
        ok && !err_failed(err) && cand_group_leaf == want_group_leaf
    }
}
pub(crate) unsafe fn map_open_stored_rs(m: *mut CMapPreagg, err: *mut SiftErrBuf) {
    unsafe {
        let mr = &mut *m;
        let u = &*mr.u;
        let heap = u.vet_heap;
        let base = u.host;
        let group_leaf = (*u.x).elem.group_leaf;
        let mut first_dummy = ptr::null();
        let schema = sift_pg_map_host_schema(base, u.table, false, &mut first_dummy, err);
        return_on_error!(err);
        let mut oids = [0u32; 256];
        let noids = sift_pg_map_stored_candidates(
            heap.cast(),
            map_preagg_preferred(mr.spec),
            (*mr.spec).derived_list_veto,
            oids.as_mut_ptr(),
            oids.len() as c_int,
            err,
        );
        if err_failed(err) || noids <= 0 {
            if !err_failed(err) {
                map_sort_stored_rs(m, heap.cast(), base.cast(), err);
            }
            return;
        }
        for &oid in &oids[..noids as usize] {
            let mut cand_group_leaf = -1;
            let mut gran = SIFT_PREAGG_PART;
            let mut layout: CMapBindLayout = core::mem::zeroed();
            let mut implied = ptr::null_mut();
            if !cached_map_preagg_spec_rs(CachedMapPreaggSpecRsArgs {
                heap: heap.cast(),
                base: base.cast(),
                oid,
                fact_quals: (*mr.spec).fact_quals,
                schema,
                preds: u.ps.pred,
                npred: u.ps.npred,
                group_leaf_out: &mut cand_group_leaf,
                gran_out: &mut gran,
                layout_out: &mut layout,
                implied_out: &mut implied,
                err,
            }) {
                return_on_error!(err);
                continue;
            }
            if (group_leaf >= 0 && cand_group_leaf != group_leaf)
                || !map_layout_req_dims_ok_rs(mr.spec, base.cast(), schema, &layout, err)
            {
                sift_pg_map_bms_free(implied);
                return_on_error!(err);
                continue;
            }
            if gran == SIFT_PREAGG_GRANULE {
                let cand = host_alloc_in(
                    ptr::null_mut::<HostMemCtx>(),
                    size_of::<CMapLazyStored>(),
                    8,
                    true,
                )
                .cast::<CMapLazyStored>();
                if cand.is_null() {
                    sift_pg_map_bms_free(implied);
                    return;
                }
                (*cand).oid = oid;
                (*cand).plan_layout = layout;
                (*cand).implied = implied;
                mr.lazy_stored =
                    sift_pg_map_list_append(mr.lazy_stored.cast(), cand.cast(), err).cast();
                return_on_error!(err);
                mr.stored_granules = true;
                continue;
            }
            if u.ps.npred > 0 && !schema.is_null() {
                let mut any_ok = false;
                for c in 0..(layout.ncubes.clamp(0, 48) as usize) {
                    if sift_preagg_cube_covers_preds(SiftPreaggCubeCoversPredsArgs {
                        cd: &layout.cube[c],
                        o: ptr::null(),
                        schema: schema.cast(),
                        preds: u.ps.pred,
                        npred: u.ps.npred,
                        implied,
                        psets: ptr::null_mut(),
                        uncovered_out: ptr::null_mut(),
                        decided_ok_out: ptr::null_mut(),
                    }) {
                        any_ok = true;
                        break;
                    }
                }
                sift_pg_map_bms_free(implied);
                if !any_ok {
                    continue;
                }
            } else {
                sift_pg_map_bms_free(implied);
            }
            let st = host_alloc_in(
                ptr::null_mut::<HostMemCtx>(),
                size_of::<CMapPreaggStored>(),
                8,
                true,
            )
            .cast::<CMapPreaggStored>();
            if st.is_null() {
                return;
            }
            let opened = sift_pg_map_stored_open(
                st.cast(),
                heap.cast(),
                base.cast(),
                oid,
                (*mr.spec).fact_quals,
                group_leaf,
                err,
            );
            return_on_error!(err);
            if opened {
                mr.stored = sift_pg_map_list_append(mr.stored.cast(), st.cast(), err).cast();
                return_on_error!(err);
                if (*st).granularity == SIFT_PREAGG_GRANULE {
                    mr.stored_granules = true;
                }
            } else {
                crate::common::host_free_ptr(st);
            }
        }
        map_sort_stored_rs(m, heap.cast(), base.cast(), err);
    }
}
pub(crate) unsafe fn map_list_lookup_init_rs(
    u: *mut CMapUnRun,
    spec: *const CSiftAggSpec,
    eev: *const sift_abi::handles::SiftAggElemEval,
    dims_out: *mut u64,
    ext_out: *mut CMapTwoExtPlan,
    err: *mut SiftErrBuf,
) -> bool {
    if spec.is_null() {
        return false;
    }
    unsafe {
        let sr = &*spec;
        let x = sr.ext;
        if x.is_null() {
            return false;
        }
        let (xr, ur) = (&*x, &*u);
        if !xr.unnest
            || xr.elem.group_leaf < 0
            || xr.elem.image != 0
            || sr.derived_list_preagg == 0
            || ur.star.is_null()
            || !sift_agg_preagg_fn_ok(xr.elem.r#fn)
        {
            return false;
        }
        let rdim = sift_agg_cells_range_dim(x);
        if sr.nbins > 1
            || !sr.text_queries.is_null()
            || !sr.jsonqual.is_null()
            || !sr.genref.is_null()
            || sr.constant_groups
            || sr.lock_k != 0
            || sr.rows
            || sr.affine
            || sr.tid_range
            || !sr.indexqual.is_null()
            || (sr.naggs == 0 && sr.nkeys == 0)
            || xr.ntests != 0
            || xr.elem.left
            || xr.elem.semi
            || sift_agg_elem_null_cast_raises(ptr::addr_of!(xr.elem).cast(), 1)
            || (!sr.vqual.is_null() && !sift_agg_cells_vqual_ok(&*spec, rdim))
            || sift_agg_cells_may_raise(&*spec)
        {
            return false;
        }
        for c in 0..(xr.elem.ncols.clamp(0, 16) as usize) {
            if xr.elem.col_leaf[c] == SIFT_AGG_ORD_LEAF
                || xr.elem.col_kind[c]
                || sift_agg_elem_int_bits(&xr.elem, c as c_int) > 0
            {
                return false;
            }
        }
        let mut ext: CMapTwoExtPlan = core::mem::zeroed();
        ext.dead_left_dim = -1;
        ext.mapping_entity_dim = -1;
        ext.mapped_raw_leaf = -1;
        ext.njexpr = sift_pg_map_list_len(xr.jexpr.cast());
        if ext.njexpr > SIFT_AGG_MAX_KEYS as c_int {
            return false;
        }
        let (mut lookup_dims, mut dead_left, mut mapped_rcol) = (0u32, -1, -1);
        if !sift_pg_map_two_filter_dims_ok(
            spec,
            &mut ext,
            &mut lookup_dims,
            &mut dead_left,
            &mut mapped_rcol,
            err,
        ) || err_failed(err)
            || dead_left < 0
            || mapped_rcol < 0
        {
            return false;
        }
        ext.lookup_dims = lookup_dims;
        ext.mapped_raw_leaf = xr.rcol[mapped_rcol as usize].jleaf - 1;
        if ext.mapped_raw_leaf < 0 {
            return false;
        }
        let mut dims = if !eev.is_null() {
            sift_agg_elem_eval_cols(eev)
        } else {
            0
        };
        if ext.njexpr > 0 {
            let slots = host_alloc_in(ptr::null_mut::<HostMemCtx>(), ext.njexpr as usize, 1, false)
                .cast::<i8>();
            if slots.is_null() {
                return false;
            }
            ptr::write_bytes(slots, 0xFF, ext.njexpr as usize);
            ext.jexpr_elem_slot = slots;
            for ji in 0..ext.njexpr {
                let je = sift_pg_map_list_nth(xr.jexpr.cast(), ji);
                let mut eslot = -1;
                if sift_agg_two_dead_jexpr_elem(x.cast(), mapped_rcol, je.cast(), &mut eslot) {
                    *slots.add(ji as usize) = eslot as i8;
                    dims |= 1u64 << (eslot as u32);
                }
            }
        }
        for j in 0..(sr.naggs.max(0) as usize) {
            let a = &*sr.agg.add(j);
            let eslot = if a.kind == SAGG_COUNT {
                lookup_elem_slot(&ext, &a.arg)
            } else {
                -1
            };
            if a.nxcols == 0 && eslot >= 0 && a.arg.src == SAGG_SRC_DIM {
                dims |= 1u64 << (eslot as u32);
            } else if !sift_agg_cells_agg_ok(spec, a, true) {
                return false;
            }
        }
        dims |=
            ext.mapped_notnull_elem_mask | ext.mapped_null_elem_mask | ext.mapped_elem_where_cols;
        let (mut key_lookup_dims, mut has_month) = (0u32, false);
        for i in 0..(sr.nkeys.max(0) as usize) {
            let k = &*sr.key.add(i);
            let no_bin = map_key_bin(&*spec, i as c_int).is_null();
            if rdim >= 0
                && k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim == rdim
                && k.scale == 0
                && sift_agg_type_native(k.typid)
                && !sift_agg_key_generic(spec, k)
                && no_bin
            {
                continue;
            }
            if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM && no_bin {
                if k.slot < 0
                    || k.slot >= ext.njexpr
                    || ext.jexpr_elem_slot.is_null()
                    || *ext.jexpr_elem_slot.add(k.slot as usize) < 0
                {
                    return false;
                }
                continue;
            }
            if k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim >= 0
                && k.dim < xr.ndims
                && ((lookup_dims >> (k.dim as u32)) & 1) != 0
                && (k.scale == 0 || k.scale == SIFT_AGG_SCALE_DATUM)
                && no_bin
            {
                key_lookup_dims |= 1u32 << (k.dim as u32);
                continue;
            }
            if sift_pg_map_cells_month_key_ok(spec, i as c_int) {
                if has_month {
                    return false;
                }
                has_month = true;
                continue;
            }
            if k.derive == 0
                && k.src == SAGG_SRC_ATTR
                && !k.jtype
                && k.jmember == 0
                && !k.jint
                && k.scale == 0
                && no_bin
            {
                continue;
            }
            if k.derive == 0 && k.src == SAGG_SRC_ELEM {
                dims |= 1u64 << (k.slot as u32);
                continue;
            }
            return false;
        }
        ext.dead_lookup_raw_elem_cols |= sift_agg_raw_elem_cols(&*spec, eev);
        if sr.nbins > 0 && !has_month {
            return false;
        }
        dims |= sift_pg_map_elem_filter_only(&*spec, eev);
        sift_pg_map_two_finish_dead_lookup(u, spec, dead_left, key_lookup_dims, &mut ext, err);
        if err_failed(err) || ext.dead_lookup_relid == 0 {
            return false;
        }
        *dims_out = dims;
        *ext_out = ext;
        true
    }
}
