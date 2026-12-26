//! Column-delta input bitmap filtering for `map_preagg` (replacing `sift_agg_map_cd_filter` in
//! `src/col/f2/agg/map_preagg_bound.c`).

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_map_filter_inputs_bms, sift_pg_map_pull_quals_attnos,
};
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_PCUBE_ELEM_ENUM;

use crate::f2e_f2agg_ffi::map_abi::{CMapBind, CMapF2Store, CMapPreagg, CMapPreaggStored};
use crate::f2e_f2agg_ffi::map_fold_ffi::DIST_SRC_DIM;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::r3_f2as_ffi::err_failed;

use crate::f2::agg::consts::DIST_SRC_ZONE_CONST;
use crate::f2::agg::consts::MAP_DIST_ONLY;
use crate::f2::agg::consts::SIFT_PSCOPE_NONE;

/// Computes the cube dimension usage bitmask for `map_cd_filter_rs`.
///
/// # Safety
/// `m` and `pb` must be valid pointers.
pub(crate) unsafe fn used_dim_mask_rs(m: *const CMapPreagg, pb: *const CMapBind) -> u32 {
    if m.is_null() || pb.is_null() {
        return 0;
    }
    let mut dmask = 0u32;
    // SAFETY: `m` and `pb` checked non-null.
    unsafe {
        let mr = &*m;
        let pbr = &*pb;
        let mut mark = |d: c_int| {
            if (0..32).contains(&d) {
                dmask |= 1u32 << (d as u32);
            }
        };
        mark(pbr.key_dim);
        mark(pbr.nn_dim);
        for c in 0..((*mr.u).nel.max(0) as usize).min(pbr.cdim.len()) {
            mark(pbr.cdim[c]);
        }
        mark(pbr.pbind.nf_dim);
        if pbr.scope.mode != SIFT_PSCOPE_NONE {
            mark(pbr.scope.scope_dim);
        }
        if !pbr.eb.pred_dim.is_null() {
            for p in 0..((*mr.u).ps.npred.max(0) as usize) {
                mark(*pbr.eb.pred_dim.add(p));
            }
        }
        if !pbr.eb.vq.is_null() {
            let vq = &*pbr.eb.vq;
            for k in 0..(vq.nexcl.max(0) as usize).min(pbr.eb.excl_dim.len()) {
                mark(pbr.eb.excl_dim[k]);
            }
            for k in 0..(vq.ndpred.max(0) as usize).min(pbr.eb.dpred_dim.len()) {
                mark(pbr.eb.dpred_dim[k]);
            }
        }
        mark(pbr.eb.vq_month_dim);
        mark(pbr.eb.range_month_dim);
        mark(pbr.eb.month_key_dim);
        for k in 0..(pbr.eb.nfdims.max(0) as usize).min(pbr.eb.fdim_cube.len()) {
            mark(pbr.eb.fdim_cube[k]);
        }
        for i in 0..(mr.dim_ctx.nreq.max(0) as usize).min(pbr.db.req.len()) {
            mark(pbr.db.req[i].dim);
        }
        for j in 0..((*mr.spec).naggs.max(0) as usize) {
            let meas = *pbr.meas.add(j);
            if meas <= -2 && meas > MAP_DIST_ONLY {
                mark(-2 - meas);
            }
            if *pbr.dist_mode.add(j) == DIST_SRC_DIM {
                mark(*pbr.dist.add(j));
            }
        }
    }
    dmask
}

#[inline]
unsafe fn mark_leaf(used: &mut [u64], store: &CMapF2Store, leaf: c_int) {
    if leaf < 0 || leaf >= store.ncols {
        return;
    }
    // SAFETY: `leaf < store.ncols`; `leaf_attno` and `att_first` valid for store.
    unsafe {
        let attno = *store.leaf_attno.add(leaf as usize);
        let first = *store.att_first.add(attno as usize);
        let n = crate::r3_f2as_ffi::store_schema_ops::sift_f2_store_attr_leaves(
            ptr::addr_of!(*store).cast(),
            c_int::from(attno),
        );
        for l in first..(first + n) {
            if l >= 0 && (l as usize) < store.ncols as usize {
                let lu = l as usize;
                used[lu >> 6] |= 1u64 << (lu & 63);
            }
        }
    }
}

#[inline]
unsafe fn mark_cube(
    used: &mut [u64],
    store: &CMapF2Store,
    cd: &CSiftPreaggCubeDesc,
    bail: &mut bool,
) {
    if cd.nsketches > 0 {
        *bail = true;
        return;
    }
    // SAFETY: `cd` counts are within fixed array bounds.
    unsafe {
        for i in 0..(cd.nmeasures as usize) {
            mark_leaf(used, store, c_int::from(cd.meas_leaf[i]));
        }
        for i in 0..(cd.ndistinct as usize) {
            mark_leaf(used, store, c_int::from(cd.dist_leaf[i]));
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            mark_leaf(used, store, c_int::from(cd.enum_leaf));
        }
    }
}

/// Pure Rust equivalent of `sift_agg_map_cd_filter` (`map_preagg_bound.c`).
///
/// # Safety
/// `m`, `att_bloom_out`, `inputs_out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn map_cd_filter_rs(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    stored: *const CMapPreaggStored,
    cd: *const CSiftPreaggCubeDesc,
    pb: *const CMapBind,
    att_bloom_out: *mut u64,
    inputs_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: pointers checked non-null before deref.
    unsafe {
        *att_bloom_out = if !stored.is_null() {
            (*stored).att_bloom
        } else {
            0
        };
        *inputs_out = if !stored.is_null() {
            (*stored).inputs
        } else {
            ptr::null()
        };
        if stored.is_null() {
            return;
        }
        let st = &*stored;
        let mr = &*m;
        let u = &*mr.u;
        if st.inputs.is_null()
            || st.binding.store.is_null()
            || st.has_lookup
            || u.table
            || (!o.is_null() && !(*o).phys.is_null())
            || (pb.is_null() && !(*mr.spec).vqual.is_null())
        {
            return;
        }
        let store = &*st.binding.store;
        if store.ncols <= 0 {
            return;
        }
        let nwords = (store.ncols as usize).div_ceil(64);
        let mut used = vec![0u64; nwords];
        let mut bail = false;
        if !cd.is_null() {
            mark_cube(&mut used, store, &*cd, &mut bail);
        } else {
            for k in 0..(st.plan_layout.ncubes.clamp(0, 48) as usize) {
                if bail {
                    break;
                }
                mark_cube(&mut used, store, &st.plan_layout.cube[k], &mut bail);
            }
        }
        if bail {
            return;
        }
        for i in 0..(u.ncols.max(0) as usize) {
            mark_leaf(&mut used, store, (*u.cols.add(i)).leaf);
        }
        for p in 0..(u.ps.npred.max(0) as usize) {
            mark_leaf(&mut used, store, (*u.ps.pred.add(p)).col);
        }
        mark_leaf(&mut used, store, mr.range_leaf);
        mark_leaf(&mut used, store, mr.month_leaf);
        mark_leaf(&mut used, store, mr.dim_ctx.mem_leaf);
        for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
            mark_leaf(&mut used, store, mr.dim_ctx.req[i].raw_leaf);
        }
        for k in 0..(mr.nfdims.clamp(0, 16) as usize) {
            mark_leaf(&mut used, store, mr.fdims[k].raw_leaf);
        }
        if !(*mr.spec).scope_weights.is_null() && u.scope_col >= 0 && u.scope_col < u.ncols {
            mark_leaf(&mut used, store, (*u.cols.add(u.scope_col as usize)).leaf);
        }

        let mut attnos = [0i32; 256];
        let natt = sift_pg_map_pull_quals_attnos(
            st.index,
            (*mr.spec).fact_quals,
            attnos.as_mut_ptr(),
            attnos.len() as c_int,
            err,
        );
        if err_failed(err) || natt < 0 {
            return;
        }
        if natt > 0 {
            if st.binding.leaf.is_null() {
                return;
            }
            for &att in &attnos[..natt as usize] {
                if att <= 0 {
                    return;
                }
                let lf = *st.binding.leaf.add(att as usize);
                if lf >= 0 {
                    mark_leaf(&mut used, store, lf);
                }
            }
        }

        if !pb.is_null() && !cd.is_null() {
            let pbr = &*pb;
            let cdr = &*cd;
            let dmask = used_dim_mask_rs(m, pb);
            if !pbr.eb.vq.is_null() {
                let vq = &*pbr.eb.vq;
                mark_leaf(&mut used, store, vq.leaf);
                for k in 0..(vq.nexcl.clamp(0, 32) as usize) {
                    mark_leaf(&mut used, store, vq.excl[k].col);
                }
                for k in 0..(vq.ndpred.clamp(0, 32) as usize) {
                    mark_leaf(&mut used, store, vq.dpred[k].col);
                }
            }
            for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                if pbr.db.req[i].dim < 0 {
                    mark_leaf(&mut used, store, pbr.db.req[i].phys_leaf);
                }
            }
            for j in 0..((*mr.spec).naggs.max(0) as usize) {
                if *pbr.dist_mode.add(j) == DIST_SRC_ZONE_CONST && *pbr.dist.add(j) >= 0 {
                    mark_leaf(&mut used, store, *pbr.dist.add(j));
                }
            }
            for d in 0..(cdr.ndims as usize) {
                if ((dmask >> d) & 1) != 0 {
                    mark_leaf(&mut used, store, c_int::from(cdr.dim_leaf[d]));
                }
            }
        }

        let mut new_bloom = st.att_bloom;
        let filtered = sift_pg_map_filter_inputs_bms(
            st.inputs,
            store,
            used.as_ptr(),
            nwords as c_int,
            &mut new_bloom,
            err,
        );
        if err_failed(err) {
            return;
        }
        *att_bloom_out = new_bloom;
        *inputs_out = filtered;
    }
}
