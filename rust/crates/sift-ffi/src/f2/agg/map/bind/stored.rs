//! Lazy stored materialization, index spec probing, and list-lookup init (`map_preagg_bind.c`).

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_map_list_append, sift_pg_map_probe_preagg_index, sift_pg_map_spec_probe_meta,
    sift_pg_map_stored_candidates, sift_pg_map_stored_open, sift_pg_map_two_filter_dims_ok,
    sift_pg_map_two_finish_dead_lookup,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::SAGG_COUNT;
use sift_abi::{HostMemCtx, SiftErrBuf};

use super::{sift_agg_elem_eval_cols, spec_ring_get_rs, spec_ring_put_rs};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::map_abi::{
    CMapBindLayout, CMapLazyStored, CMapPreagg, CMapPreaggStored, CMapTwoExtPlan, CMapUnRun,
    SIFT_AGG_MAX_KEYS,
};
use crate::f2e_f2agg_ffi::map_contract_ffi::{
    map_layout_req_dims_ok_rs, sift_pg_map_elem_filter_only,
};
use crate::f2e_f2agg_ffi::map_dim_ffi::init::{
    sift_pg_map_cells_month_key_ok, sift_pg_map_host_schema, sift_pg_map_list_nth,
};
use crate::f2e_f2agg_ffi::map_emit_ffi::part::{
    map_plan_layout_preds_ok_rs, map_sort_stored_rs, sift_pg_map_bms_free, sift_pg_map_list_len,
};
use crate::f2e_f2agg_ffi::map_helpers::{map_key_bin, map_preagg_preferred};
use crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_fn_ok;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::preagg_source_preds::sift_preagg_cube_covers_preds;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::unnest_cells::{sift_agg_cells_agg_ok, sift_agg_cells_range_dim};
use crate::r3_aex_ffi::unnest_plan_ffi::sift_agg_elem_int_bits;
use crate::r3_f2as_ffi::err_failed;

use crate::abi::SAGG_SRC_ATTR;
use crate::f2::agg::consts::SAGG_SRC_DIM;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SIFT_AGG_JOINED_DIM;
const SIFT_AGG_ORD_LEAF: c_int = -2;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_GRANULE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_PART;

#[inline]
unsafe fn sift_agg_elem_null_cast_raises(el: *const c_void, kind: c_int) -> bool {
    unsafe { crate::unnest_pg::unnest_a::sift_agg_elem_null_cast_raises(el.cast(), kind) }
}

#[inline]
unsafe fn sift_agg_cells_vqual_ok(spec: *const CSiftAggSpec, rdim: c_int) -> bool {
    unsafe { crate::unnest_pg::cells_vqual::sift_agg_cells_vqual_ok(spec, rdim) }
}

#[inline]
unsafe fn sift_agg_cells_may_raise(spec: *const CSiftAggSpec) -> bool {
    unsafe { crate::unnest_pg::cells_vqual::sift_agg_cells_may_raise(spec) }
}

#[inline]
unsafe fn sift_agg_two_dead_jexpr_elem(
    x: *const c_void,
    mapped_rcol: c_int,
    je: *const c_void,
    eslot_out: *mut c_int,
) -> bool {
    unsafe {
        crate::unnest_pg::cells_two_dead::sift_agg_two_dead_jexpr_elem(
            x.cast(),
            mapped_rcol,
            je,
            eslot_out,
        )
    }
}

#[inline]
unsafe fn sift_agg_type_native(typid: u32) -> bool {
    crate::r3_apv_ffi::core_a::datum::sift_agg_type_native(typid)
}

#[inline]
unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, k: *const CSiftAggCol) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic(spec, k) }
}

#[inline]
unsafe fn sift_agg_raw_elem_cols(spec: *const CSiftAggSpec, eev: *const c_void) -> u64 {
    unsafe { crate::unnest_pg::cells::sift_agg_raw_elem_cols(spec, eev) }
}

/// Pure Rust equivalent of `sift_agg_map_materialize_lazy_stored`.
///
/// # Safety
/// `m`, `o`, and `err` must be valid pointers.
pub(crate) unsafe fn map_materialize_lazy_stored_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `m` and `o` valid.
    unsafe {
        let mr = &mut *m;
        let heap = (*mr.u).vet_heap;
        let base = (*mr.u).host;
        let mut added = false;
        let nlazy = sift_pg_map_list_len(mr.lazy_stored);
        let pgen = (*(*o).desc).part_gen;
        for i in 0..nlazy {
            let cand = &mut *sift_pg_map_list_nth(mr.lazy_stored, i).cast::<CMapLazyStored>();
            if cand.opened || cand.rej_part_gen == pgen {
                continue;
            }
            if !map_plan_layout_preds_ok_rs(m, o, &cand.plan_layout, cand.implied, -1, true, err) {
                if err_failed(err) {
                    return;
                }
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
                st,
                heap,
                base,
                cand.oid,
                (*mr.spec).fact_quals,
                (*(*mr.u).x).elem.group_leaf,
                err,
            );
            if err_failed(err) {
                return;
            }
            if opened {
                mr.stored = sift_pg_map_list_append(mr.stored, st, err);
                if err_failed(err) {
                    return;
                }
                added = true;
            } else {
                crate::f2e_f2agg_ffi::host_free_ptr(st);
            }
        }
        if added {
            map_sort_stored_rs(m, heap, base, err);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn cached_map_preagg_spec_rs(
    heap: *mut c_void,
    base: *mut c_void,
    oid: u32,
    fact_quals: *const c_void,
    schema: *const CSiftColSchema,
    preds: *const SiftColPred,
    npred: c_int,
    group_leaf_out: *mut c_int,
    gran_out: *mut u32,
    layout_out: *mut CMapBindLayout,
    implied_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers validated by caller.
    unsafe {
        *implied_out = ptr::null_mut();
        let mut base_oid = 0u32;
        let mut inval = 0u64;
        let mut cid = 0u32;
        sift_pg_map_spec_probe_meta(base, &mut base_oid, &mut inval, &mut cid);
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
            heap,
            base,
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
            spec_ring_put_rs(
                oid,
                base_oid,
                inval,
                cid,
                ok,
                group_leaf,
                gran_u,
                ptr::addr_of!(layout).cast::<u8>(),
            );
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

/// Pure Rust equivalent of `sift_agg_map_open_stored`.
///
/// # Safety
/// `m` and `err` must be valid pointers.
pub(crate) unsafe fn map_open_stored_rs(m: *mut CMapPreagg, err: *mut SiftErrBuf) {
    // SAFETY: `m` and `m.u` valid.
    unsafe {
        let mr = &mut *m;
        let u = &*mr.u;
        let heap = u.vet_heap;
        let base = u.host;
        let group_leaf = (*u.x).elem.group_leaf;
        let mut first_dummy: *const c_int = ptr::null();
        let schema = sift_pg_map_host_schema(base, u.table, false, &mut first_dummy, err);
        if err_failed(err) {
            return;
        }
        let mut oids = [0u32; 256];
        let noids = sift_pg_map_stored_candidates(
            heap,
            map_preagg_preferred(mr.spec),
            (*mr.spec).derived_list_veto,
            oids.as_mut_ptr(),
            oids.len() as c_int,
            err,
        );
        if err_failed(err) || noids <= 0 {
            if !err_failed(err) {
                map_sort_stored_rs(m, heap, base, err);
            }
            return;
        }
        for &oid in &oids[..noids as usize] {
            let mut cand_group_leaf = -1;
            let mut gran = SIFT_PREAGG_PART;
            let mut layout: CMapBindLayout = core::mem::zeroed();
            let mut implied: *mut c_void = ptr::null_mut();
            if !cached_map_preagg_spec_rs(
                heap,
                base,
                oid,
                (*mr.spec).fact_quals,
                schema,
                u.ps.pred,
                u.ps.npred,
                &mut cand_group_leaf,
                &mut gran,
                &mut layout,
                &mut implied,
                err,
            ) {
                if err_failed(err) {
                    return;
                }
                continue;
            }
            if (group_leaf >= 0 && cand_group_leaf != group_leaf)
                || !map_layout_req_dims_ok_rs(mr.spec, base, schema, &layout, err)
            {
                sift_pg_map_bms_free(implied);
                if err_failed(err) {
                    return;
                }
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
                mr.lazy_stored = sift_pg_map_list_append(mr.lazy_stored, cand.cast(), err);
                if err_failed(err) {
                    return;
                }
                mr.stored_granules = true;
                continue;
            }
            if u.ps.npred > 0 && !schema.is_null() {
                let mut any_ok = false;
                for c in 0..(layout.ncubes.clamp(0, 48) as usize) {
                    if sift_preagg_cube_covers_preds(
                        &layout.cube[c],
                        ptr::null(),
                        schema.cast(),
                        u.ps.pred,
                        u.ps.npred,
                        implied,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ) {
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
                heap,
                base,
                oid,
                (*mr.spec).fact_quals,
                group_leaf,
                err,
            );
            if err_failed(err) {
                return;
            }
            if opened {
                mr.stored = sift_pg_map_list_append(mr.stored, st.cast(), err);
                if err_failed(err) {
                    return;
                }
                if (*st).granularity == SIFT_PREAGG_GRANULE {
                    mr.stored_granules = true;
                }
            } else {
                crate::f2e_f2agg_ffi::host_free_ptr(st.cast());
            }
        }
        map_sort_stored_rs(m, heap, base, err);
    }
}

/// Pure Rust equivalent of `sift_agg_map_list_lookup_init`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_list_lookup_init_rs(
    u: *mut CMapUnRun,
    spec: *const CSiftAggSpec,
    eev: *const c_void,
    dims_out: *mut u64,
    ext_out: *mut CMapTwoExtPlan,
    err: *mut SiftErrBuf,
) -> bool {
    if spec.is_null() {
        return false;
    }
    // SAFETY: `u`, `spec`, `dims_out`, `ext_out` valid.
    unsafe {
        let sr = &*spec;
        let x = sr.ext;
        if x.is_null() {
            return false;
        }
        let xr = &*x;
        let ur = &*u;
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
            || (!sr.vqual.is_null() && !sift_agg_cells_vqual_ok(spec, rdim))
            || sift_agg_cells_may_raise(spec)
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
        ext.njexpr = sift_pg_map_list_len(xr.jexpr);
        if ext.njexpr > SIFT_AGG_MAX_KEYS as c_int {
            return false;
        }
        let mut lookup_dims = 0u32;
        let mut dead_left = -1;
        let mut mapped_rcol = -1;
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
                let je = sift_pg_map_list_nth(xr.jexpr, ji);
                let mut eslot = -1;
                if sift_agg_two_dead_jexpr_elem(x.cast(), mapped_rcol, je, &mut eslot) {
                    *slots.add(ji as usize) = eslot as i8;
                    dims |= 1u64 << (eslot as u32);
                }
            }
        }
        for j in 0..(sr.naggs.max(0) as usize) {
            let a = &*sr.agg.add(j);
            let eslot = if a.kind == SAGG_COUNT && a.arg.derive == 0 {
                if a.arg.src == SAGG_SRC_ELEM {
                    a.arg.slot
                } else if a.arg.src == SAGG_SRC_DIM
                    && a.arg.dim == SIFT_AGG_JOINED_DIM
                    && a.arg.slot >= 0
                    && a.arg.slot < ext.njexpr
                    && !ext.jexpr_elem_slot.is_null()
                {
                    c_int::from(*ext.jexpr_elem_slot.add(a.arg.slot as usize))
                } else {
                    -1
                }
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
        let mut key_lookup_dims = 0u32;
        let mut has_month = false;
        for i in 0..(sr.nkeys.max(0) as usize) {
            let k = &*sr.key.add(i);
            let no_bin = map_key_bin(spec, i as c_int).is_null();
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
        ext.dead_lookup_raw_elem_cols |= sift_agg_raw_elem_cols(spec, eev);
        if sr.nbins > 0 && !has_month {
            return false;
        }
        dims |= sift_pg_map_elem_filter_only(spec, eev);
        sift_pg_map_two_finish_dead_lookup(u, spec, dead_left, key_lookup_dims, &mut ext, err);
        if err_failed(err) || ext.dead_lookup_relid == 0 {
            return false;
        }
        *dims_out = dims;
        *ext_out = ext;
        true
    }
}
