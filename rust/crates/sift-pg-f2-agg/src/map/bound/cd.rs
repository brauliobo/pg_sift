use crate::common::err_failed;
use crate::consts::{DIST_SRC_ZONE_CONST, MAP_DIST_ONLY, SIFT_PSCOPE_NONE};
pub(crate) use crate::leaf::ops::{sift_pg_map_filter_inputs_bms, sift_pg_map_pull_quals_attnos};
use crate::map::abi::{CMapBind, CMapF2Store, CMapPreagg, CMapPreaggStored};
use crate::map::fold::DIST_SRC_DIM;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use core::ffi::c_int;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_PCUBE_ELEM_ENUM;
pub(crate) unsafe fn cd_mark_eb_dims(
    eb: &crate::preagg::dist::CSiftPreaggElemBind,
    npred: c_int,
    mark: &mut impl FnMut(c_int),
) {
    unsafe {
        if !eb.pred_dim.is_null() {
            for p in 0..(npred.max(0) as usize) {
                mark(*eb.pred_dim.add(p));
            }
        }
        if !eb.vq.is_null() {
            let vq = &*eb.vq;
            for k in 0..(vq.nexcl.max(0) as usize).min(eb.excl_dim.len()) {
                mark(eb.excl_dim[k]);
            }
            for k in 0..(vq.ndpred.max(0) as usize).min(eb.dpred_dim.len()) {
                mark(eb.dpred_dim[k]);
            }
        }
        mark(eb.vq_month_dim);
        mark(eb.range_month_dim);
        mark(eb.month_key_dim);
        for k in 0..(eb.nfdims.max(0) as usize).min(eb.fdim_cube.len()) {
            mark(eb.fdim_cube[k]);
        }
    }
}
pub(crate) unsafe fn used_dim_mask_rs(m: *const CMapPreagg, pb: *const CMapBind) -> u32 {
    if m.is_null() || pb.is_null() {
        return 0;
    }
    let mut dmask = 0u32;
    unsafe {
        let (mr, pbr) = (&*m, &*pb);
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
        cd_mark_eb_dims(
            &*ptr::from_ref(&pbr.eb).cast::<crate::preagg::dist::CSiftPreaggElemBind>(),
            (*mr.u).ps.npred,
            &mut mark,
        );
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
pub(crate) fn mark_leaf(used: &mut [u64], store: &CMapF2Store, leaf: c_int) {
    if leaf < 0 || leaf >= store.ncols {
        return;
    }
    unsafe {
        let attno = *store.leaf_attno.add(leaf as usize);
        let first = *store.att_first.add(attno as usize);
        let n = crate::source::store_schema::sift_f2_store_attr_leaves(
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
pub(crate) fn mark_cube(
    used: &mut [u64],
    store: &CMapF2Store,
    cd: &CSiftPreaggCubeDesc,
    bail: &mut bool,
) {
    if cd.nsketches > 0 {
        *bail = true;
        return;
    }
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cd_mark_quals_and_filter<L: Copy + Into<c_int>>(
    index: *mut sift_abi::HostRel,
    fact_quals: *mut sift_abi::PgList,
    stored_inputs: *const sift_abi::PgBitmapset,
    stored_att_bloom: u64,
    binding_leaf: *const L,
    store: &CMapF2Store,
    used: &mut [u64],
    att_bloom_out: &mut u64,
    inputs_out: &mut *const sift_abi::PgBitmapset,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mut attnos = [0i32; 256];
        let natt = crate::common::or_err(
            err,
            sift_pg_map_pull_quals_attnos(
                index,
                fact_quals.cast(),
                attnos.as_mut_ptr(),
                attnos.len() as i32,
            ),
            -1,
        );
        if err_failed(err) || natt < 0 {
            return;
        }
        if natt > 0 {
            if binding_leaf.is_null() {
                return;
            }
            for &att in &attnos[..natt as usize] {
                if att <= 0 {
                    return;
                }
                let lf: c_int = (*binding_leaf.add(att as usize)).into();
                if lf >= 0 {
                    mark_leaf(used, store, lf);
                }
            }
        }
        let mut new_bloom = stored_att_bloom;
        let filtered = crate::common::or_err(
            err,
            sift_pg_map_filter_inputs_bms(
                stored_inputs,
                store,
                used.as_ptr(),
                used.len() as i32,
                &mut new_bloom,
            ),
            stored_inputs,
        );
        return_on_error!(err);
        *att_bloom_out = new_bloom;
        *inputs_out = filtered;
    }
}
pub(crate) unsafe fn map_cd_filter_rs(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    stored: *const CMapPreaggStored,
    cd: *const CSiftPreaggCubeDesc,
    pb: *const CMapBind,
    att_bloom_out: &mut u64,
    inputs_out: &mut *const sift_abi::PgBitmapset,
    err: *mut SiftErrBuf,
) {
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
        let (st, mr) = (&*stored, &*m);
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
        if !pb.is_null() && !cd.is_null() {
            let (pbr, cdr) = (&*pb, &*cd);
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
        cd_mark_quals_and_filter(
            st.index,
            (*mr.spec).fact_quals.cast(),
            st.inputs,
            st.att_bloom,
            st.binding.leaf,
            store,
            &mut used,
            att_bloom_out,
            inputs_out,
            err,
        );
    }
}
