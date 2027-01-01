use super::{bind_aggs_rs, bind_bins_rs, bind_dims_rs};
use crate::common::{err_failed, or_err};
pub(crate) use crate::leaf::ops::{
    sift_pg_map_cube_skipped_grans, sift_pg_map_derived_list_bind_part, sift_pg_map_granule_rows,
    sift_pg_map_injective, sift_pg_map_part_cube_stats, sift_pg_map_record_open, sift_pg_map_vqual_bind,
};
use crate::map::abi::{
    CMapBind, CMapDerivedListPart, CMapElemBind, CMapPreagg, CMapPreaggCubeStats, CMapPreaggPart, CMapPreaggStored,
};
use crate::map::bound::map_cd_filter_rs;
use crate::map::contract::{map_fallback_work, map_physical_cost};
use crate::map::dim::{sift_agg_map_bind_notnull, sift_agg_map_dim_part_init};
use crate::map::emit::part::{
    map_part_cache_at_rs, part_cache_drop_derived_rs, sift_pg_map_derived_list_release, sift_pg_map_mcxt_reset,
    sift_pg_map_part_open_desc, sift_pg_map_record_covers_offer, sift_pg_map_stored_implied_preds,
};
use crate::map_helpers::{map_bind_same_layout, map_bind_save_layout, map_ensure_part_exc};
use crate::preagg::dist::bind::sift_agg_preagg_elem_bind_cube;
use crate::preagg::dist::sift_agg_preagg_dist_score;
use crate::preagg::dist::verify::{sift_agg_preagg_elem_bind_fdims, sift_agg_preagg_pred_bind_alloc};
use crate::preagg::elem::dicts::{sift_agg_preagg_dim_dicts, sift_agg_preagg_rebind_list_dicts};
use crate::preagg::elem::range::sift_agg_preagg_range_month_aligned;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::scope::sift_agg_preagg_scope_bind;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::map_preagg::contract_emit::{SIFT_PDIM_DICT32, map_key_eq_dict_bound};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::abi::consts::SIFT_DERIVED_BASE_DICT_REF;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
#[inline]
unsafe fn sift_preagg_stored_residual(stored: *const c_void, spec: *const CSiftAggSpec) -> *const CSiftAggSpec {
    unsafe { crate::preagg::core::source_ledger::sift_preagg_stored_residual(stored.cast(), spec) }
}
#[inline]
unsafe fn sift_preagg_record_section(
    stored: *const c_void,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> u16 {
    unsafe { crate::preagg::core::source_live::sift_preagg_record_section(stored.cast(), record, o) }
}
unsafe fn bind_cubes_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cubes: *const CMapPreaggPart,
    derived: *mut CMapDerivedListPart,
    stored: *mut c_void,
    dict: *const CSiftF2GranOffer,
    n_nf_preds: c_int,
    bind_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let result = (|| -> Result<bool, sift_host::SiftError> {
            if cubes.is_null() {
                return Ok(false);
            }

            let mr = &mut *m;
            let u = &*mr.u;
            let or = &*o;
            let cr = &*cubes;
            let mr_spec = &*mr.spec;
            let spec = if !stored.is_null() { sift_preagg_stored_residual(stored, mr.spec) } else { mr.spec };
            let rdim = if mr.range_dim >= 0 { (*u.pipe).dim[mr.range_dim as usize] } else { ptr::null() };
            let implied = if !stored.is_null() {
                let imp = or_err(
                    err,
                    sift_pg_map_stored_implied_preds(stored, or.rel, or.schema.cast(), u.ps.pred.cast(), u.ps.npred),
                    ptr::null_mut(),
                );
                return_on_error!(err, Ok(false));
                imp
            } else {
                ptr::null_mut()
            };
            let mut eb = CMapElemBind::default();
            if !or_err(
                err,
                sift_pg_map_vqual_bind(
                    &mut eb,
                    spec,
                    o,
                    rdim,
                    mr.range_leaf,
                    u.ps.npred,
                    u.vqual_exact,
                    bind_cx.cast(),
                ),
                false,
            ) || err_failed(err)
            {
                return Ok(false);
            }
            let gran_rows = f64::from(sift_pg_map_granule_rows());
            let part_rows = f64::from(cr.ngranules.max(1)) * gran_rows;
            let range_day_only = mr.range_dim >= 0 && !sift_agg_preagg_range_month_aligned(rdim.cast());
            let mut best_miss = i32::MAX;
            let mut best = f64::MAX;
            let mut schema_ok = false;
            let ncubes = usize::from(cr.ncubes).min(48);
            let naggs = mr_spec.calls.len().max(1);
            let npred_alloc = u.ps.npred.max(1) as usize;
            for k in 0..ncubes {
                let cd = ptr::addr_of!(cr.cube[k]);
                let mut st = CMapPreaggCubeStats::default();
                sift_pg_map_part_cube_stats(cubes.cast(), k as i32, &mut st);
                if st.bytes == 0 {
                    continue;
                }
                let mut try_pb: CMapBind = FromZeros::new_zeroed();
                try_pb.key_dim = -1;
                try_pb.pp = cubes.cast::<u8>();
                try_pb.derived = derived.cast();
                try_pb.cube = k as i32;
                try_pb.stored = stored;
                try_pb.stored_idx = mr.pb.stored_idx;
                try_pb.dist_zones = mr.pb.dist_zones;
                try_pb.dist_zones_done = mr.pb.dist_zones_done;
                try_pb.pbind.implied = implied.cast();
                try_pb.pbind.nf_dim = -1;
                try_pb.pbind.nf_want = 2;
                try_pb.pbind.pred_zones = mr.pb.pbind.pred_zones;
                try_pb.pbind.pred_zones_done = mr.pb.pbind.pred_zones_done;
                try_pb.pbind.exc = mr.pb.pbind.exc;
                try_pb.pbind.nexc = mr.pb.pbind.nexc;
                try_pb.eb = eb;
                try_pb.db = mr.pb.db;
                let cur_cx = ptr::null_mut::<HostMemCtx>();
                try_pb.meas = alloc_typed_in::<c_int>(cur_cx, naggs, false)?;
                try_pb.dist_mode = alloc_typed_in::<u8>(cur_cx, naggs, false)?;
                try_pb.dist = alloc_typed_in::<c_int>(cur_cx, naggs, false)?;
                try_pb.dist_str = alloc_typed_in::<bool>(cur_cx, naggs, false)?;
                try_pb.dist_nn_meas = alloc_typed_in::<c_int>(cur_cx, naggs, false)?;
                sift_agg_preagg_pred_bind_alloc(ptr::addr_of_mut!(try_pb.pbind).cast(), u.ps.npred, false)?;
                try_pb.eb.pred_dim =
                    palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), npred_alloc * 4, 4, false)?
                        .cast::<c_int>();
                let (mut nf_covered, mut fb) = (0, 0);
                if !bind_dims_rs(m, o, cd, &mut try_pb, &mut nf_covered, &mut fb, err) || err_failed(err) {
                    return_on_error!(err, Ok(false));
                    continue;
                }
                if !mr_spec.scope_weights.is_null() {
                    let raw = if u.scope_col >= 0 { (*u.cols.add(u.scope_col as usize)).leaf } else { -1 };
                    if !sift_agg_preagg_scope_bind(mr_spec.scope_weights, o, cd, raw, ptr::addr_of_mut!(try_pb.scope)) {
                        continue;
                    }
                }
                try_pb.eb.range_day_only = range_day_only;
                try_pb.eb.cal_stride = mr.cal_stride;
                try_pb.eb.cal_typid = mr.cal_typid;
                try_pb.eb.cal_date_source = mr.cal_date_source;
                sift_agg_preagg_elem_bind_cube(
                    o,
                    cd,
                    u.ps.pred,
                    u.ps.npred,
                    ptr::addr_of_mut!(try_pb.pbind).cast(),
                    mr.range_leaf,
                    mr.month_leaf,
                    ptr::addr_of_mut!(try_pb.eb).cast(),
                    &mut fb,
                );
                if !sift_agg_preagg_elem_bind_fdims(
                    o,
                    cd,
                    mr.fdims.as_ptr().cast(),
                    mr.nfdims,
                    ptr::addr_of_mut!(try_pb.eb).cast(),
                ) {
                    continue;
                }
                let cand_miss = (n_nf_preds - nf_covered) + fb;
                let uncov = if !stored.is_null() {
                    0.0
                } else {
                    let sk = or_err(err, sift_pg_map_cube_skipped_grans(or.rel, cubes.cast(), k as i32), 0);
                    return_on_error!(err, Ok(false));
                    f64::from(sk) * gran_rows
                };
                let base_cost = map_physical_cost(
                    st.bytes as f64,
                    st.est_cells,
                    uncov,
                    map_fallback_work(n_nf_preds - nf_covered, false, fb, part_rows),
                    st.cell_size,
                    st.ndims,
                );
                if (cand_miss < best_miss || (cand_miss == best_miss && base_cost < best))
                    && sift_agg_map_bind_notnull(m, o, cd, &mut try_pb)
                    && or_err(err, bind_aggs_rs(m, o, cd, &mut try_pb, dict), false)
                    && bind_bins_rs(m, o, cd, &mut try_pb, err)
                {
                    return_on_error!(err, Ok(false));
                    schema_ok = true;
                    let dicts_ok = or_err(
                        err,
                        sift_agg_preagg_dim_dicts(dict, cd, try_pb.dict.as_mut_ptr(), derived.cast()),
                        false,
                    );
                    return_on_error!(err, Ok(false));
                    let inj_ok = if !dicts_ok {
                        false
                    } else if !mr.has_count_rows || mr.dim_ctx.kdim >= 0 {
                        true
                    } else {
                        let ok = or_err(
                            err,
                            sift_pg_map_injective(
                                mr.spec,
                                ptr::addr_of!(u.em).cast(),
                                u.eev,
                                u.pipe.cast(),
                                ptr::addr_of!(try_pb.dict[try_pb.key_dim as usize].d).cast(),
                                bind_cx.cast(),
                                mr.keep.as_mut_ptr(),
                            ),
                            false,
                        );
                        return_on_error!(err, Ok(false));
                        ok
                    };
                    if inj_ok {
                        let df = sift_agg_preagg_dist_score(
                            opt_slice(try_pb.dist_mode, mr_spec.calls.len()),
                            mr_spec.calls.count(),
                        );
                        let cost = base_cost + map_fallback_work(0, false, df, part_rows);
                        if cand_miss > best_miss || (cand_miss == best_miss && cost >= best) {
                            continue;
                        }
                        best_miss = cand_miss;
                        best = cost;
                        try_pb.usable = true;
                        mr.pb = try_pb;
                    }
                }
                return_on_error!(err, Ok(false));
            }
            Ok(schema_ok)
        })();
        crate::common::or_err(err, result, false)
    }
}
pub(crate) unsafe fn map_key_eq_dict_bound_for_dim(
    mr: &CMapPreagg,
    dim_kind: &[u8],
    kd: i32,
    sp_bytes: *const u8,
    slen: u32,
) -> Option<(i64, i64)> {
    unsafe {
        let dict = &mr.pb.dict[kd as usize].d;
        let nd = dict.n as usize;
        let (offs, bytes, loaded) = if nd > 0 {
            let offs = opt_slice(dict.off, nd + 1);
            let blen = offs.get(nd).copied().unwrap_or(0) as usize;
            let bytes = opt_slice(dict.bytes.cast::<u8>(), blen);
            if offs.len() == nd + 1 && bytes.len() == blen { (offs, bytes, true) } else { (&[][..], &[][..], false) }
        } else {
            (&[][..], &[][..], dict.part)
        };
        let needle = opt_slice(sp_bytes, slen as usize);
        map_key_eq_dict_bound(kd, dim_kind, loaded, offs, bytes, needle)
    }
}
unsafe fn resolve_key_eq_rs(mr: &mut CMapPreagg, pp: *const CMapPreaggPart, err: *mut SiftErrBuf) {
    mr.pb.key_eq_exact = false;
    mr.pb.key_eq_code = -1;
    if !mr.pb.usable || pp.is_null() || mr.eev.is_null() {
        return;
    }
    let kd = mr.pb.key_dim;
    if !(0..16).contains(&kd) {
        return;
    }
    unsafe {
        let cd = &(*pp).cube[mr.pb.cube as usize];
        if cd.dim_kind[kd as usize] != SIFT_PDIM_DICT32 {
            return;
        }
        let (mut sp_bytes, mut slen) = (ptr::null(), 0u32);
        let has_eq =
            or_err(err, crate::map::contract::sift_pg_map_where_eq_str(mr.eev, 0, &mut sp_bytes, &mut slen), false);
        if err_failed(err) || !has_eq {
            return;
        }
        if let Some((lo, hi)) = map_key_eq_dict_bound_for_dim(mr, &cd.dim_kind, kd, sp_bytes, slen) {
            if lo == hi {
                if let Ok(code) = i32::try_from(lo) {
                    mr.pb.key_eq_exact = true;
                    mr.pb.key_eq_code = code;
                }
            } else {
                mr.pb.key_eq_exact = true;
                mr.pb.key_eq_code = -1;
            }
        }
    }
}
pub(crate) unsafe fn map_bind_payload_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    stored: *mut c_void,
    stored_idx: c_int,
    record_in: *const SiftDerivedRecord,
    schema_incompat: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let result = (|| -> Result<bool, sift_host::SiftError> {
            let mr = &mut *m;
            let or = &*o;
            let rec_in = record_in.as_ref();
            let dgen = rec_in.map_or(0, |r| r.link.derived_gen);
            let dict_gen =
                rec_in.map_or(0, |r| if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF) == 0 { dgen } else { 0 });
            let want_tag = sift_preagg_record_section(stored, record_in, o);
            let mut dict = *or;
            let rel = if !stored.is_null() { (*stored.cast::<CMapPreaggStored>()).index } else { or.rel };
            let ce = if !stored.is_null() && rec_in.is_some() && dgen != 0 {
                let c = map_part_cache_at_rs(m, stored, stored_idx, err);
                return_on_error!(err, Ok(false));
                c
            } else {
                ptr::null_mut()
            };
            let (pay_cx, bind_cx) =
                if let Some(cer) = ce.as_ref() { (cer.cx, cer.cx) } else { (mr.payload_cx.cast(), mr.bcx.cast()) };
            sift_pg_base::guard::write_opt(schema_incompat, false);
            if let Some(cer) = ce.as_ref()
                && cer.derived_gen == dgen
                && (!mr.list_ext.is_null()
                    || cer.pb.pp.cast::<CMapPreaggPart>().as_ref().is_some_and(|p| p.sec_tag == want_tag))
            {
                mr.pb = cer.pb;
                mr.bound_record = cer.rec;
                mr.pb.record = ptr::addr_of!(mr.bound_record);
                mr.bound = true;
                mr.cur_cache = ce;
                return Ok(cer.usable);
            }
            let prev_gen = mr.pb.record.as_ref().map_or(0, |r| r.link.derived_gen);
            if ce.is_null()
                && mr.bound
                && prev_gen == dgen
                && mr.pb.stored == stored
                && (!mr.list_ext.is_null()
                    || mr.pb.pp.cast::<CMapPreaggPart>().as_ref().is_some_and(|p| p.sec_tag == want_tag))
            {
                mr.cur_cache = ptr::null_mut();
                return Ok(mr.pb.usable);
            }
            mr.cur_cache = ce;
            let record: *const SiftDerivedRecord = if let Some(r) = rec_in {
                mr.bound_record = *r;
                ptr::addr_of!(mr.bound_record)
            } else {
                ptr::null()
            };
            let _mcxt;
            let part;
            if let Some(cer) = ce.as_ref()
                && !cer.part.is_null()
                && cer.part_gen_cached == dgen
            {
                _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pay_cx.cast());
                part = cer.part;
                part_cache_drop_derived_rs(ce);
            } else {
                if !ce.is_null() {
                    part_cache_drop_derived_rs(ce);
                } else {
                    sift_pg_map_derived_list_release(&mut mr.cur_derived);
                }
                sift_pg_map_mcxt_reset(pay_cx.cast(), false);
                if let Some(cer) = ce.as_mut() {
                    cer.part = ptr::null();
                    cer.counts = ptr::null_mut();
                    cer.part_gen_cached = 0;
                    cer.derived_gen = 0;
                    cer.usable = false;
                    cer.pb.pp = ptr::null();
                }
                _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pay_cx.cast());
                part = if let Some(rec) = record.as_ref() {
                    let p = or_err(err, sift_pg_map_part_open_desc(rel, ptr::addr_of!(rec.part).cast()), ptr::null());
                    if err_failed(err) {
                        return Ok(false);
                    }
                    p
                } else {
                    or.part.cast()
                };
            }
            let mut derived: *mut CMapDerivedListPart = ptr::null_mut();
            let mut pp: *const CMapPreaggPart = ptr::null();
            if !mr.list_ext.is_null() {
                derived = or_err(
                    err,
                    sift_pg_map_derived_list_bind_part(
                        ptr::addr_of_mut!(mr.list_bind).cast(),
                        o,
                        rel,
                        part.cast(),
                        stored,
                        record,
                    ),
                    ptr::null_mut(),
                );
                if err_failed(err) {
                    return Ok(false);
                }
                if let Some(dr) = derived.as_ref() {
                    pp = dr.preagg;
                }
            } else if record.is_null() || sift_pg_map_record_covers_offer(stored, record, o) {
                pp = or_err(err, sift_pg_map_record_open(stored, rel, part.cast(), record, o), ptr::null());
                if err_failed(err) {
                    return Ok(false);
                }
            }
            if dict_gen != 0 {
                dict.rel = rel;
                dict.part = part.cast();
                dict.desc = ptr::addr_of!((*record).part).cast();
            }
            drop(_mcxt);
            let need_rebind = !ce.is_null()
                || !mr.bound
                || mr.pb.stored != stored
                || mr.dict_gen != dict_gen
                || mr.layout_mapped != !derived.is_null()
                || derived.as_ref().is_some_and(|dr| mr.layout_outputs != dr.out_attnum)
                || !map_bind_same_layout(&mr.layout, pp);
            if need_rebind {
                if ce.is_null() {
                    sift_pg_map_mcxt_reset(mr.bcx, false);
                    mr.match_rows = ptr::null_mut();
                    mr.match_cap = 0;
                }
                map_ensure_part_exc(&mut *m, o, err);
                return_on_error!(err, Ok(false));
                let mut _bind_old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(bind_cx.cast()));
                mr.pb = FromZeros::new_zeroed();
                mr.pb.stored = stored;
                mr.pb.stored_idx = stored_idx;
                mr.pb.key_dim = -1;
                mr.pb.pbind = mr.part_preds;
                let naggs = (&*mr.spec).calls.len().max(1);
                mr.pb.dist_zones = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), naggs * 8, 8, true)?
                    .cast::<*const SiftZone>();
                mr.pb.dist_zones_done =
                    palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), naggs, 1, true)?.cast::<bool>();
                let u = &*mr.u;
                let npred = u.ps.npred;
                sift_agg_preagg_pred_bind_alloc(ptr::addr_of_mut!(mr.pb.pbind).cast(), npred, true)?;
                sift_agg_map_dim_part_init(m, &mut mr.pb.db)?;
                let n_nf_preds = opt_slice(u.ps.pred, npred.max(0) as usize)
                    .iter()
                    .filter(|p| p.op == SIFT_COL_CMP_ISNULL || p.op == SIFT_COL_CMP_NOTNULL)
                    .count() as i32;
                let schema_ok = bind_cubes_rs(m, o, pp, derived, stored, &dict, n_nf_preds, bind_cx.cast(), err);
                if err_failed(err) {
                    drop(_bind_old_mcxt.take());
                    return Ok(false);
                }
                if mr.pb.usable && !stored.is_null() {
                    let cd = ptr::addr_of!((*pp).cube[mr.pb.cube as usize]);
                    let pb_ptr = ptr::addr_of!(mr.pb);
                    map_cd_filter_rs(
                        m,
                        o,
                        stored.cast::<CMapPreaggStored>(),
                        cd,
                        pb_ptr,
                        &mut mr.pb.cd_att_bloom,
                        &mut mr.pb.cd_inputs,
                        err,
                    );
                    if err_failed(err) {
                        drop(_bind_old_mcxt.take());
                        return Ok(false);
                    }
                }
                if !schema_incompat.is_null()
                    && pp.as_ref().is_some_and(|p| p.ncubes > 0)
                    && !mr.pb.usable
                    && !schema_ok
                    && !or.gd.is_null()
                    && or.phys.is_null()
                {
                    let mut all_leaves = true;
                    for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                        if or.offer_leaf(mr.dim_ctx.req[i].raw_leaf) < 0 {
                            all_leaves = false;
                            break;
                        }
                    }
                    if all_leaves {
                        let ext = &*(*mr.spec).ext;
                        let nel = u.nel.max(0) as usize;
                        for c in 0..nel {
                            if ((mr.dims >> c) & 1) != 0 && or.offer_leaf(ext.elem.col_leaf[c]) < 0 {
                                all_leaves = false;
                                break;
                            }
                        }
                    }
                    if all_leaves {
                        *schema_incompat = true;
                    }
                }
                if ce.is_null() {
                    if mr.pb.usable || (!schema_incompat.is_null() && *schema_incompat) {
                        map_bind_save_layout(&mut mr.layout, pp);
                    } else {
                        mr.layout.ncubes = 0;
                    }
                    mr.dict_gen = dict_gen;
                    mr.layout_mapped = !derived.is_null();
                    if let Some(dr) = derived.as_ref() {
                        mr.layout_outputs = dr.out_attnum;
                    }
                }
                drop(_bind_old_mcxt.take());
            } else if !derived.is_null() && mr.pb.usable {
                sift_agg_preagg_rebind_list_dicts(
                    ptr::addr_of!((*pp).cube[mr.pb.cube as usize]),
                    mr.pb.dict.as_mut_ptr(),
                    derived.cast(),
                );
            }
            if mr.pb.usable && !pp.is_null() {
                resolve_key_eq_rs(mr, pp, err);
                return_on_error!(err, Ok(false));
            }
            if !mr.pb.usable && !derived.is_null() {
                let mut dptr = derived.cast();
                sift_pg_map_derived_list_release(&mut dptr);
                derived = dptr.cast();
                pp = ptr::null();
            }
            mr.pb.pp = pp.cast::<u8>();
            mr.pb.derived = derived.cast();
            mr.pb.record = record;
            mr.bound = true;
            if let Some(cer) = ce.as_mut() {
                cer.derived_gen = dgen;
                cer.rec = *record;
                cer.pb = mr.pb;
                cer.usable = mr.pb.usable;
                cer.derived = derived.cast();
            } else {
                mr.cur_derived = derived.cast();
            }
            Ok(mr.pb.usable)
        })();
        crate::common::or_err(err, result, false)
    }
}
