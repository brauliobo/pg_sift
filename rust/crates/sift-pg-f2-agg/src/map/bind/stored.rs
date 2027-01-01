use super::{sift_agg_elem_eval_cols, spec_ring_get_rs, spec_ring_put_rs};
use crate::common::err_failed;
use crate::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JOINED_DIM};
pub(crate) use crate::leaf::ops::{
    sift_pg_map_list_append, sift_pg_map_probe_preagg_index, sift_pg_map_spec_probe_meta,
    sift_pg_map_stored_candidates, sift_pg_map_stored_open, sift_pg_map_two_filter_dims_ok,
    sift_pg_map_two_finish_dead_lookup,
};
use crate::map::abi::{
    CMapBindLayout, CMapLazyStored, CMapPreagg, CMapPreaggStored, CMapTwoExtPlan, CMapUnRun, SIFT_AGG_MAX_KEYS,
};
use crate::map::contract::{map_layout_req_dims_ok_rs, sift_pg_map_elem_filter_only};
use crate::map::dim::init::{sift_pg_map_cells_month_key_ok, sift_pg_map_host_schema};
use crate::map::emit::part::{
    map_plan_layout_preds_ok_rs, map_sort_stored_rs, sift_pg_map_bms_free, sift_pg_map_list_len,
};
use crate::map_helpers::{map_key_bin, map_preagg_preferred};
use crate::preagg::elem::dicts::sift_agg_preagg_fn_ok;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::source_preds::sift_preagg_cube_covers_preds;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SAGG_COUNT;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::unnest_cells::{sift_agg_cells_agg_ok, sift_agg_cells_range_dim};
use sift_pg_agg_exec::compat::execution_kernels::unnest_plan_ffi::sift_agg_elem_int_bits;
use sift_pg_agg_exec::consts::SIFT_AGG_ORD_LEAF;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::abi::SAGG_SRC_ATTR;
use sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::mem::{alloc_typed, palloc_aligned_in_checked};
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
    unsafe { sift_pg_agg_plan::plan::unnest::elements::sift_agg_elem_null_cast_raises(el.cast(), kind) }
}
use sift_pg_agg_plan::plan::unnest::cells::vqual::{sift_agg_cells_may_raise, sift_agg_cells_vqual_ok};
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
            PgRef::from_raw(je.cast()),
            eslot_out,
        )
    }
}
use sift_pg_agg_plan::plan::node::datum::{sift_agg_key_generic, sift_agg_type_native};
use sift_pg_agg_plan::plan::unnest::cells::sift_agg_raw_elem_cols;
unsafe fn open_and_append_stored<H, B, S>(
    mr: &mut CMapPreagg,
    st: *mut S,
    heap: *mut H,
    base: *mut B,
    oid: u32,
    group_leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let opened = crate::common::or_err(
            err,
            sift_pg_map_stored_open(st.cast(), heap.cast(), base.cast(), oid, (&*mr.spec).fact_quals, group_leaf),
            false,
        );
        if err_failed(err) {
            return false;
        }
        if opened {
            mr.stored =
                crate::common::or_err(err, sift_pg_map_list_append(mr.stored.cast(), st.cast()), mr.stored.cast())
                    .cast();
            !err_failed(err)
        } else {
            crate::common::host_free_ptr(st);
            false
        }
    }
}
pub(crate) unsafe fn map_materialize_lazy_stored_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let result = (|| -> Result<(), sift_host::SiftError> {
            {
                let mr = &mut *m;
                let heap = (*mr.u).vet_heap;
                let base = (*mr.u).host;
                let mut added = false;
                let pgen = (*(*o).desc).part_gen;
                for cand_ptr in sift_pg_base::pg::ast::list_iter_ptr::<CMapLazyStored>(mr.lazy_stored.cast()) {
                    let cand = &mut *cand_ptr;
                    if cand.opened || cand.rej_part_gen == pgen {
                        continue;
                    }
                    if !map_plan_layout_preds_ok_rs(m, o, &cand.plan_layout, cand.implied, -1, true, err) {
                        return_on_error!(err, Ok(()));
                        continue;
                    }
                    cand.opened = true;
                    let st = alloc_typed::<CMapPreaggStored>(1, true)?;
                    if open_and_append_stored(mr, st, heap, base, cand.oid, (&*(&*mr.u).x).elem.group_leaf, err) {
                        added = true;
                    }
                    return_on_error!(err, Ok(()));
                }
                if added {
                    map_sort_stored_rs(m, heap.cast(), base.cast(), err);
                }
            }
            Ok(())
        })();
        crate::common::or_err(err, result, ())
    }
}
unsafe fn cached_map_preagg_spec_rs(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    oid: u32,
    fact_quals: *const c_void,
    schema: *const CSiftColSchema,
    preds: *const SiftColPred,
    npred: c_int,
    group_leaf_out: &mut c_int,
    gran_out: &mut u32,
    layout_out: *mut CMapBindLayout,
    implied_out: &mut *mut sift_abi::PgBitmapset,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        *implied_out = ptr::null_mut();
        let mut base_oid = 0u32;
        let mut inval = 0u64;
        let mut cid = 0u32;
        sift_pg_map_spec_probe_meta(base.cast(), &mut base_oid, &mut inval, &mut cid);
        let mut gran_u = SIFT_PREAGG_PART;
        let hit = spec_ring_get_rs(oid, base_oid, inval, cid, group_leaf_out, &mut gran_u, layout_out.cast::<u8>());
        if hit != 0 {
            if hit > 0 {
                *gran_out = gran_u;
            }
            return hit > 0;
        }
        let mut busy = false;
        let mut has_pred = false;
        let mut group_leaf = -1;
        let mut layout: CMapBindLayout = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut implied = ptr::null_mut();
        let ok = crate::common::or_err(
            err,
            sift_pg_map_probe_preagg_index(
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
            ),
            false,
        );
        if err_failed(err) || busy {
            return false;
        }
        if !has_pred {
            spec_ring_put_rs(oid, base_oid, inval, cid, ok, group_leaf, gran_u, ptr::addr_of!(layout).cast::<u8>());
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
        let mut layout: CMapBindLayout = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut implied = ptr::null_mut();
        let ok = cached_map_preagg_spec_rs(
            heap,
            base,
            oid,
            fact_quals,
            schema,
            ptr::null(),
            0,
            &mut cand_group_leaf,
            &mut gran,
            &mut layout,
            &mut implied,
            err,
        );
        sift_pg_map_bms_free(implied);
        ok && !err_failed(err) && cand_group_leaf == want_group_leaf
    }
}
pub(crate) unsafe fn map_open_stored_rs(m: *mut CMapPreagg, err: *mut SiftErrBuf) {
    unsafe {
        let result = (|| -> Result<(), sift_host::SiftError> {
            {
                let mr = &mut *m;
                let u = &*mr.u;
                let heap = u.vet_heap;
                let base = u.host;
                let group_leaf = (*u.x).elem.group_leaf;
                let mut first_dummy = ptr::null();
                let schema = crate::common::or_err(
                    err,
                    sift_pg_map_host_schema(base, u.table, false, &mut first_dummy),
                    ptr::null(),
                );
                return_on_error!(err, Ok(()));
                let mut oids = [0u32; 256];
                let noids = crate::common::or_err(
                    err,
                    sift_pg_map_stored_candidates(
                        heap.cast(),
                        map_preagg_preferred(mr.spec),
                        (*mr.spec).derived_list_veto,
                        oids.as_mut_ptr(),
                        oids.len() as c_int,
                    ),
                    0,
                );
                if err_failed(err) || noids <= 0 {
                    if !err_failed(err) {
                        map_sort_stored_rs(m, heap.cast(), base.cast(), err);
                    }
                    return Ok(());
                }
                for &oid in &oids[..noids as usize] {
                    let mut cand_group_leaf = -1;
                    let mut gran = SIFT_PREAGG_PART;
                    let mut layout: CMapBindLayout = sift_pg_base::zero::FromZeros::new_zeroed();
                    let mut implied = ptr::null_mut();
                    if !cached_map_preagg_spec_rs(
                        heap.cast(),
                        base.cast(),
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
                        return_on_error!(err, Ok(()));
                        continue;
                    }
                    if (group_leaf >= 0 && cand_group_leaf != group_leaf)
                        || !map_layout_req_dims_ok_rs(mr.spec, base.cast(), schema, &layout, err)
                    {
                        sift_pg_map_bms_free(implied);
                        return_on_error!(err, Ok(()));
                        continue;
                    }
                    if gran == SIFT_PREAGG_GRANULE {
                        let cand = palloc_aligned_in_checked(
                            ptr::null_mut::<HostMemCtx>(),
                            size_of::<CMapLazyStored>(),
                            8,
                            true,
                        )
                        .inspect_err(|_| sift_pg_map_bms_free(implied))?
                        .cast::<CMapLazyStored>();
                        (*cand).oid = oid;
                        (*cand).plan_layout = layout;
                        (*cand).implied = implied;
                        mr.lazy_stored = crate::common::or_err(
                            err,
                            sift_pg_map_list_append(mr.lazy_stored.cast(), cand.cast()),
                            mr.lazy_stored.cast(),
                        )
                        .cast();
                        return_on_error!(err, Ok(()));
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
                    let st = alloc_typed::<CMapPreaggStored>(1, true)?;
                    if open_and_append_stored(mr, st, heap, base, oid, group_leaf, err)
                        && (&*st).granularity == SIFT_PREAGG_GRANULE
                    {
                        mr.stored_granules = true;
                    }
                    return_on_error!(err, Ok(()));
                }
                map_sort_stored_rs(m, heap.cast(), base.cast(), err);
            }
            Ok(())
        })();
        crate::common::or_err(err, result, ())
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
    unsafe {
        let result = (|| -> Result<bool, sift_host::SiftError> {
            if spec.is_null() {
                return Ok(false);
            }

            let sr = &*spec;
            let x = sr.ext;
            if x.is_null() {
                return Ok(false);
            }
            let (xr, ur) = (&*x, &*u);
            if !xr.unnest
                || xr.elem.group_leaf < 0
                || xr.elem.image != 0
                || sr.derived_list_preagg == 0
                || ur.star.is_null()
                || !sift_agg_preagg_fn_ok(xr.elem.r#fn)
            {
                return Ok(false);
            }
            let rdim = sift_agg_cells_range_dim(&*x);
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
                || (sr.calls.count() == 0 && sr.keys.count() == 0)
                || xr.ntests != 0
                || xr.elem.left
                || xr.elem.semi
                || sift_agg_elem_null_cast_raises(ptr::addr_of!(xr.elem).cast(), 1)
                || (!sr.vqual.is_null() && !sift_agg_cells_vqual_ok(&*spec, rdim))
                || sift_agg_cells_may_raise(&*spec)
            {
                return Ok(false);
            }
            for c in 0..(xr.elem.ncols.clamp(0, 16) as usize) {
                if xr.elem.col_leaf[c] == SIFT_AGG_ORD_LEAF
                    || xr.elem.col_kind[c]
                    || sift_agg_elem_int_bits(&xr.elem, c as c_int) > 0
                {
                    return Ok(false);
                }
            }
            let mut ext: CMapTwoExtPlan = sift_pg_base::zero::FromZeros::new_zeroed();
            ext.dead_left_dim = -1;
            ext.mapping_entity_dim = -1;
            ext.mapped_raw_leaf = -1;
            ext.njexpr = sift_pg_map_list_len(xr.jexpr.cast());
            if ext.njexpr > SIFT_AGG_MAX_KEYS as c_int {
                return Ok(false);
            }
            let (mut lookup_dims, mut dead_left, mut mapped_rcol) = (0u32, -1, -1);
            if !sift_pg_map_two_filter_dims_ok(spec, &mut ext, &mut lookup_dims, &mut dead_left, &mut mapped_rcol)
                || err_failed(err)
                || dead_left < 0
                || mapped_rcol < 0
            {
                return Ok(false);
            }
            ext.lookup_dims = lookup_dims;
            ext.mapped_raw_leaf = xr.rcol[mapped_rcol as usize].jleaf - 1;
            if ext.mapped_raw_leaf < 0 {
                return Ok(false);
            }
            let mut dims = if !eev.is_null() { sift_agg_elem_eval_cols(eev) } else { 0 };
            if ext.njexpr > 0 {
                let slots = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), ext.njexpr as usize, 1, false)?
                    .cast::<i8>();
                sift_pg_base::guard::opt_slice_mut(slots, ext.njexpr as usize).fill(-1);
                ext.jexpr_elem_slot = slots;
                for (ji, je) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(xr.jexpr.cast())
                    .take(ext.njexpr as usize)
                    .enumerate()
                {
                    let mut eslot = -1;
                    if sift_agg_two_dead_jexpr_elem(x.cast(), mapped_rcol, je.cast(), &mut eslot) {
                        *slots.add(ji) = eslot as i8;
                        dims |= 1u64 << (eslot as u32);
                    }
                }
            }
            for j in 0..sr.calls.len() {
                let a = &sr.calls[j];
                let eslot = if a.kind == SAGG_COUNT { lookup_elem_slot(&ext, &a.arg) } else { -1 };
                if a.nxcols == 0 && eslot >= 0 && a.arg.src == SAGG_SRC_DIM {
                    dims |= 1u64 << (eslot as u32);
                } else if !sift_agg_cells_agg_ok(xr, a, true) {
                    return Ok(false);
                }
            }
            dims |= ext.mapped_notnull_elem_mask | ext.mapped_null_elem_mask | ext.mapped_elem_where_cols;
            let (mut key_lookup_dims, mut has_month) = (0u32, false);
            for i in 0..sr.keys.len() {
                let k = &sr.keys[i];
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
                        return Ok(false);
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
                        return Ok(false);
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
                return Ok(false);
            }
            ext.dead_lookup_raw_elem_cols |= sift_agg_raw_elem_cols(&*spec, eev);
            if sr.nbins > 0 && !has_month {
                return Ok(false);
            }
            dims |= sift_pg_map_elem_filter_only(&*spec, eev);
            crate::common::or_err(
                err,
                sift_pg_map_two_finish_dead_lookup(u, spec, dead_left, key_lookup_dims, &mut ext),
                (),
            );
            if err_failed(err) || ext.dead_lookup_relid == 0 {
                return Ok(false);
            }
            *dims_out = dims;
            *ext_out = ext;
            Ok(true)
        })();
        crate::common::or_err(err, result, false)
    }
}
