use crate::consts::{MAP_DIST_ONLY, SIFT_PSCOPE_NONE};
pub(crate) use crate::leaf::ops::{sift_pg_map_filter_inputs_bms, sift_pg_map_pull_quals_attnos};
use crate::map::abi::{CMapBind, CMapPreagg, CSiftF2Store, CSiftPreaggStored};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_PCUBE_ELEM_ENUM;
use sift_f2_agg::bound_agg::DistSource;
use sift_pg_f2_storage::host::GranuleOffer;
pub(crate) fn cd_mark_eb_dims(
    eb: &crate::preagg::dist::CSiftPreaggElemBind,
    npred: c_int,
    mark: &mut impl FnMut(c_int),
) {
    unsafe {
        if !eb.pred_dim.is_null() {
            for p in 0..(npred.max(0) as usize) {
                mark(sift_pg_base::guard::opt_slice(eb.pred_dim, p + 1)[p]);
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
pub(crate) fn used_dim_mask_rs(mr: &CMapPreagg<'_>, pb: &CMapBind) -> u32 {
    let mut dmask = 0u32;
    let mut mark = |d: c_int| {
        if (0..32).contains(&d) {
            dmask |= 1u32 << (d as u32);
        }
    };
    mark(pb.key_dim);
    mark(pb.nn_dim);
    for c in 0..(mr.run.nel().max(0) as usize).min(pb.cdim.len()) {
        mark(pb.cdim[c]);
    }
    mark(pb.pbind.nf_dim);
    if pb.scope.mode != SIFT_PSCOPE_NONE {
        mark(pb.scope.scope_dim);
    }
    cd_mark_eb_dims(&pb.eb, mr.run.npred(), &mut mark);
    for i in 0..(mr.dim_ctx.nreq.max(0) as usize).min(pb.db.req.len()) {
        mark(pb.db.req[i].dim);
    }
    for agg in pb.aggs.as_slice() {
        if agg.meas <= -2 && agg.meas > MAP_DIST_ONLY {
            mark(-2 - agg.meas);
        }
        if let DistSource::Dim(d) = agg.dist {
            mark(d);
        }
    }
    dmask
}
#[inline]
pub(crate) fn mark_leaf(used: &mut [u64], store: &CSiftF2Store, leaf: c_int) {
    if leaf < 0 || leaf >= store.ncols {
        return;
    }
    unsafe {
        let attno = sift_pg_base::guard::opt_slice(store.leaf_attno, leaf as usize + 1)[leaf as usize];
        let first = sift_pg_base::guard::opt_slice(store.att_first, attno as usize + 1)[attno as usize];
        let n =
            crate::source::store_schema::sift_f2_store_attr_leaves(ptr::addr_of!(*store).cast(), c_int::from(attno));
        for l in first..(first + n) {
            if l >= 0 && (l as usize) < store.ncols as usize {
                let lu = l as usize;
                used[lu >> 6] |= 1u64 << (lu & 63);
            }
        }
    }
}
#[inline]
pub(crate) fn mark_cube(used: &mut [u64], store: &CSiftF2Store, cd: &CSiftPreaggCubeDesc, bail: &mut bool) {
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
pub(crate) fn cd_mark_quals_and_filter(
    index: &sift_abi::HostRel,
    fact_quals: Option<&sift_abi::PgList>,
    stored_inputs: Option<&sift_abi::PgBitmapset>,
    stored_att_bloom: u64,
    binding_leaf: Option<&i16>,
    store: &CSiftF2Store,
    used: &mut [u64],
    att_bloom_out: &mut u64,
    inputs_out: &mut *const sift_abi::PgBitmapset,
) -> Result<(), sift_host::SiftError> {
    let Some(stored_inputs) = stored_inputs else { return Ok(()) };
    let mut attnos = [0i32; 256];
    let natt = sift_pg_map_pull_quals_attnos(index, fact_quals, &mut attnos)?;
    if natt < 0 {
        return Ok(());
    }
    if natt > 0 {
        let Some(binding_leaf) = binding_leaf.map(ptr::from_ref) else {
            return Ok(());
        };
        for &att in &attnos[..natt as usize] {
            if att <= 0 {
                return Ok(());
            }
            let lf =
                c_int::from(unsafe { sift_pg_base::guard::opt_slice(binding_leaf, att as usize + 1)[att as usize] });
            if lf >= 0 {
                mark_leaf(used, store, lf);
            }
        }
    }
    let mut new_bloom = stored_att_bloom;
    let filtered = sift_pg_map_filter_inputs_bms(stored_inputs, store, used, &mut new_bloom)?;
    *att_bloom_out = new_bloom;
    *inputs_out = filtered;
    Ok(())
}
pub(crate) fn mark_vq_leaves(
    used: &mut [u64],
    store: &CSiftF2Store,
    vq: Option<&crate::preagg::dist::CSiftPreaggVqual>,
) {
    if let Some(vq) = vq {
        mark_leaf(used, store, vq.leaf);
        for k in 0..(vq.nexcl.clamp(0, 32) as usize) {
            mark_leaf(used, store, vq.excl[k].col);
        }
        for k in 0..(vq.ndpred.clamp(0, 32) as usize) {
            mark_leaf(used, store, vq.dpred[k].leaf);
        }
    }
}

pub(crate) fn mark_used_dims(used: &mut [u64], store: &CSiftF2Store, cdr: &CSiftPreaggCubeDesc, dmask: u32) {
    for d in 0..(cdr.ndims as usize) {
        if ((dmask >> d) & 1) != 0 {
            mark_leaf(used, store, c_int::from(cdr.dim_leaf[d]));
        }
    }
}

pub(crate) fn cd_filter_with_leaves(
    st: &CSiftPreaggStored,
    fact_quals: Option<ptr::NonNull<sift_abi::PgList>>,
    cubes: &[CSiftPreaggCubeDesc],
    mark_extra: impl FnOnce(&mut [u64], &CSiftF2Store),
) -> Result<(u64, Option<ptr::NonNull<sift_abi::PgBitmapset>>), sift_host::SiftError> {
    unsafe {
        let unfiltered = (st.att_bloom, ptr::NonNull::new(st.inputs.cast_mut()));
        let store = &*st.binding.store.cast::<CSiftF2Store>();
        if store.ncols <= 0 {
            return Ok(unfiltered);
        }
        let mut used = vec![0u64; (store.ncols as usize).div_ceil(64)];
        let mut bail = false;
        for cd in cubes {
            if bail {
                break;
            }
            mark_cube(&mut used, store, cd, &mut bail);
        }
        if bail {
            return Ok(unfiltered);
        }
        mark_extra(&mut used, store);
        let (mut att_bloom, mut inputs) = (st.att_bloom, st.inputs);
        cd_mark_quals_and_filter(
            &*st.index,
            fact_quals.map(|p| p.as_ref()),
            st.inputs.as_ref(),
            st.att_bloom,
            st.binding.leaf.as_ref(),
            store,
            &mut used,
            &mut att_bloom,
            &mut inputs,
        )?;
        Ok((att_bloom, ptr::NonNull::new(inputs.cast_mut())))
    }
}

pub(crate) fn map_cd_filter_rs(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    st: &CSiftPreaggStored,
    bound: Option<(&CSiftPreaggCubeDesc, &CMapBind)>,
) -> Result<(u64, *const sift_abi::PgBitmapset), sift_host::SiftError> {
    unsafe {
        let unfiltered = (st.att_bloom, st.inputs);
        let u = mr.run;
        if st.inputs.is_null()
            || st.binding.store.is_null()
            || st.has_lookup
            || u.table()
            || o.is_remapped()
            || (bound.is_none() && !mr.run.spec().vqual.is_null())
        {
            return Ok(unfiltered);
        }
        let cubes = match bound {
            Some((cd, _)) => core::slice::from_ref(cd),
            None => &st.plan_layout.cube[..(st.plan_layout.ncubes.clamp(0, 48) as usize)],
        };
        let (bloom, inputs) =
            cd_filter_with_leaves(st, ptr::NonNull::new(mr.run.spec().fact_quals.cast()), cubes, |used, store| {
                for col in u.cols() {
                    mark_leaf(used, store, col.leaf);
                }
                for p in 0..(u.npred().max(0) as usize) {
                    mark_leaf(used, store, u.preds()[p].col);
                }
                mark_leaf(used, store, mr.range_leaf);
                mark_leaf(used, store, mr.month_leaf);
                mark_leaf(used, store, mr.dim_ctx.mem_leaf);
                for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                    mark_leaf(used, store, mr.dim_ctx.req[i].raw_leaf);
                }
                for k in 0..(mr.nfdims.clamp(0, 16) as usize) {
                    mark_leaf(used, store, mr.fdims[k].raw_leaf);
                }
                if !mr.run.spec().scope_weights.is_null() {
                    mark_leaf(used, store, u.scope_leaf());
                }
                if let Some((cdr, pbr)) = bound {
                    let dmask = used_dim_mask_rs(mr, pbr);
                    mark_vq_leaves(used, store, pbr.eb.vq.as_ref());
                    for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                        if pbr.db.req[i].dim < 0 {
                            mark_leaf(used, store, pbr.db.req[i].phys_leaf);
                        }
                    }
                    for agg in pbr.aggs.as_slice() {
                        if let DistSource::ZoneConst(leaf) = agg.dist {
                            mark_leaf(used, store, leaf);
                        }
                    }
                    mark_used_dims(used, store, cdr, dmask);
                }
            })?;
        Ok((bloom, inputs.map_or(ptr::null(), |p| p.as_ptr().cast_const())))
    }
}
