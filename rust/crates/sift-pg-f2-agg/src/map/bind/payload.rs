use super::{bind_aggs_rs, bind_bins_rs, bind_dims_rs};
pub(crate) use crate::leaf::ops::{
    sift_pg_map_derived_list_bind_part, sift_pg_map_granule_rows, sift_pg_map_injective, sift_pg_map_part_cube_stats,
    sift_pg_map_record_open, sift_pg_map_vqual_bind, sift_pg_map_where_eq_str,
};
use crate::map::abi::BoundAggs;
use crate::map::abi::{CMapBind, CMapPreagg, CMapPreaggCubeStats, CPreaggPart, CSiftPreaggStored, SiftDerivedListPart};
use crate::map::bound::map_cd_filter_rs;
use crate::map::contract::{map_fallback_work, map_physical_cost};
use crate::map::dim::{sift_agg_map_bind_notnull, sift_agg_map_dim_part_init};
use crate::map::emit::part::{
    map_part_cache_at_rs, part_cache_drop_derived_rs, sift_pg_map_derived_list_release, sift_pg_map_mcxt_reset,
    sift_pg_map_part_open_desc, sift_pg_map_record_covers_offer, sift_pg_map_stored_implied_preds,
};
use crate::map_helpers::{map_bind_same_layout, map_bind_save_layout, map_ensure_part_exc, part_cubes};
use crate::preagg::dist::bind::sift_agg_preagg_elem_bind_cube;
use crate::preagg::dist::verify::{sift_agg_preagg_elem_bind_fdims, sift_agg_preagg_pred_bind_alloc};
use crate::preagg::elem::dicts::{sift_agg_preagg_dim_dicts, sift_agg_preagg_rebind_list_dicts};
use crate::preagg::elem::range::{MatchRows, whole_months};
use crate::preagg::scope::sift_agg_preagg_scope_bind;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL};
use sift_f2_agg::bound_agg::{BoundAgg, dist_score};
use sift_f2_agg::map_preagg::contract_emit::{SIFT_PDIM_DICT32, map_key_eq_dict_bound};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::consts::SIFT_DERIVED_BASE_DICT_REF;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;
#[inline]
unsafe fn sift_preagg_stored_residual(
    stored: *const CSiftPreaggStored,
    spec: *const CSiftAggSpec,
) -> *const CSiftAggSpec {
    unsafe { crate::preagg::core::source_ledger::sift_preagg_stored_residual(stored.cast(), spec) }
}
#[inline]
unsafe fn sift_preagg_record_section(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> u16 {
    unsafe { crate::preagg::core::source_live::sift_preagg_record_section(stored.cast(), record, o) }
}
unsafe fn bind_cubes_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    cubes: *const CPreaggPart,
    derived: *mut SiftDerivedListPart,
    stored: *mut CSiftPreaggStored,
    dict: &GranuleOffer<'_>,
    n_nf_preds: c_int,
    bind_cx: *mut HostMemCtx,
) -> Result<bool, sift_host::SiftError> {
    if cubes.is_null() {
        return Ok(false);
    }
    unsafe {
        let u = mr.run;
        let cr = &*cubes;
        let mr_spec = mr.run.spec();
        let spec = if !stored.is_null() { sift_preagg_stored_residual(stored, mr.run.spec()) } else { mr.run.spec() };
        let rdim = if mr.range_dim >= 0 { ptr::from_ref(u.dim(mr.range_dim).as_raw()).cast() } else { ptr::null() };
        let implied = if !stored.is_null() {
            let imp = sift_pg_map_stored_implied_preds(
                stored,
                or.rel(),
                or.schema_ptr(),
                u.preds().as_ptr().cast(),
                u.npred(),
            )?;
            imp
        } else {
            ptr::null_mut()
        };
        let mut eb = crate::preagg::dist::CSiftPreaggElemBind::new_zeroed();
        if !sift_pg_map_vqual_bind(
            &mut eb,
            spec,
            or,
            rdim,
            mr.range_leaf,
            u.npred(),
            (*u.raw()).vqual_exact,
            bind_cx.cast(),
        )? {
            return Ok(false);
        }
        let gran_rows = f64::from(sift_pg_map_granule_rows());
        let part_rows = f64::from(cr.hdr.ngranules.max(1)) * gran_rows;
        let range_day_only = mr.range_dim >= 0 && !whole_months(u.dim(mr.range_dim));
        let mut best_miss = i32::MAX;
        let mut best = f64::MAX;
        let mut schema_ok = false;
        let mut aggs = vec![BoundAgg::default(); u.aggs().len()];
        let npred_alloc = u.npred().max(1) as usize;
        for (k, cube) in part_cubes(cr).iter().enumerate() {
            let cd = cube;
            let mut st = CMapPreaggCubeStats::default();
            sift_pg_map_part_cube_stats(cubes.cast(), k as i32, &mut st);
            if st.bytes == 0 {
                continue;
            }
            let mut try_pb: CMapBind = FromZeros::new_zeroed();
            try_pb.key_dim = -1;
            try_pb.pp = cubes;
            try_pb.derived = derived;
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
            aggs.fill(BoundAgg::default());
            sift_agg_preagg_pred_bind_alloc(ptr::addr_of_mut!(try_pb.pbind).cast(), u.npred(), false)?;
            try_pb.eb.pred_dim =
                palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), npred_alloc * 4, 4, false)?.cast::<c_int>();
            let Some((nf_covered, mut fb)) = bind_dims_rs(mr, or, cd, &mut try_pb, &mut aggs)? else {
                continue;
            };
            if let Some(weights) = mr_spec.scope_weights.as_ref() {
                let raw = u.scope_leaf();
                if !sift_agg_preagg_scope_bind(Some(weights), or, cd, raw, ptr::addr_of_mut!(try_pb.scope)) {
                    continue;
                }
            }
            try_pb.eb.range_day_only = range_day_only;
            try_pb.eb.cal_stride = mr.cal_stride;
            try_pb.eb.cal_typid = mr.cal_typid;
            try_pb.eb.cal_date_source = mr.cal_date_source;
            sift_agg_preagg_elem_bind_cube(
                or,
                cd,
                u.preds().as_ptr(),
                u.npred(),
                ptr::addr_of_mut!(try_pb.pbind).cast(),
                mr.range_leaf,
                mr.month_leaf,
                ptr::addr_of_mut!(try_pb.eb).cast(),
                &mut fb,
            );
            if !sift_agg_preagg_elem_bind_fdims(
                or,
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
                let section = PreaggSection::new(or.rel(), cubes.cast());
                let sk = section.empty_granules(k as i32)?;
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
                && sift_agg_map_bind_notnull(mr, or, cd, &mut try_pb)
                && bind_aggs_rs(mr, or, cd, &mut try_pb, &mut aggs, dict)?
                && bind_bins_rs(mr, or, cd, &mut try_pb, &mut aggs)?
            {
                schema_ok = true;
                let dicts_ok = sift_agg_preagg_dim_dicts(dict, cd, try_pb.dict.as_mut_ptr(), derived.cast())?;
                let inj_ok = if !dicts_ok {
                    false
                } else if !mr.has_count_rows || mr.dim_ctx.kdim >= 0 {
                    true
                } else {
                    let ok = sift_pg_map_injective(
                        mr.run.spec(),
                        ptr::addr_of!((*u.raw()).em).cast(),
                        (*u.raw()).eev,
                        u.pipe().cast(),
                        ptr::addr_of!(try_pb.dict[try_pb.key_dim as usize].d).cast(),
                        bind_cx.cast(),
                        mr.keep.as_mut_ptr(),
                    )?;
                    ok
                };
                if inj_ok {
                    let cost = base_cost + map_fallback_work(0, false, dist_score(&aggs), part_rows);
                    if cand_miss > best_miss || (cand_miss == best_miss && cost >= best) {
                        continue;
                    }
                    best_miss = cand_miss;
                    best = cost;
                    try_pb.usable = true;
                    try_pb.aggs = BoundAggs::copy_in(McxtRef::from_raw(ptr::null_mut()), &aggs)?;
                    mr.pb = try_pb;
                }
            }
        }
        Ok(schema_ok)
    }
}
pub(crate) unsafe fn map_key_eq_dict_bound_for_dim(
    mr: &CMapPreagg<'_>,
    dim_kind: &[u8],
    kd: i32,
    needle: &[u8],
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
        map_key_eq_dict_bound(kd, dim_kind, loaded, offs, bytes, needle)
    }
}
unsafe fn resolve_key_eq_rs(mr: &mut CMapPreagg<'_>, pp: *const CPreaggPart) -> Result<(), sift_host::SiftError> {
    mr.pb.key_eq_exact = false;
    mr.pb.key_eq_code = -1;
    if !mr.pb.usable || pp.is_null() || mr.eev.is_null() {
        return Ok(());
    }
    let kd = mr.pb.key_dim;
    if !(0..16).contains(&kd) {
        return Ok(());
    }
    unsafe {
        let cd = &(*pp).cube[mr.pb.cube as usize];
        if cd.dim_kind[kd as usize] != SIFT_PDIM_DICT32 {
            return Ok(());
        }
        let Some(text) = sift_pg_map_where_eq_str(mr.eev, 0)? else {
            return Ok(());
        };
        Ok(if let Some((lo, hi)) = map_key_eq_dict_bound_for_dim(mr, &cd.dim_kind, kd, text) {
            if lo == hi {
                if let Ok(code) = i32::try_from(lo) {
                    mr.pb.key_eq_exact = true;
                    mr.pb.key_eq_code = code;
                }
            } else {
                mr.pb.key_eq_exact = true;
                mr.pb.key_eq_code = -1;
            }
        })
    }
}
pub(crate) unsafe fn map_bind_payload_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    stored: *mut CSiftPreaggStored,
    stored_idx: c_int,
    record_in: *const SiftDerivedRecord,
    schema_incompat: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let rec_in = record_in.as_ref();
        let dgen = rec_in.map_or(0, |r| r.link.derived_gen);
        let dict_gen = rec_in.map_or(0, |r| if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF) == 0 { dgen } else { 0 });
        let want_tag = sift_preagg_record_section(stored, record_in, or);
        let mut dict = *or;
        let rel = if !stored.is_null() { (*stored).index } else { or.rel() };
        let ce = if !stored.is_null() && rec_in.is_some() && dgen != 0 {
            map_part_cache_at_rs(mr, stored, stored_idx)?
        } else {
            ptr::null_mut()
        };
        let (pay_cx, bind_cx) =
            if let Some(cer) = ce.as_ref() { (cer.cx, cer.cx) } else { (mr.payload_cx.cast(), mr.bcx.cast()) };
        sift_pg_base::guard::write_opt(schema_incompat, false);
        if let Some(cer) = ce.as_ref()
            && cer.derived_gen == dgen
            && (!mr.list_ext.is_null() || cer.pb.pp.as_ref().is_some_and(|p| p.sec_tag == want_tag))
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
            && (!mr.list_ext.is_null() || mr.pb.pp.as_ref().is_some_and(|p| p.sec_tag == want_tag))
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
                sift_pg_map_part_open_desc(rel, ptr::addr_of!(rec.part).cast())?
            } else {
                or.part().cast()
            };
        }
        let mut derived: *mut SiftDerivedListPart = ptr::null_mut();
        let mut pp: *const CPreaggPart = ptr::null();
        if !mr.list_ext.is_null() {
            derived = sift_pg_map_derived_list_bind_part(
                ptr::addr_of_mut!(mr.list_bind).cast(),
                or,
                rel,
                part.cast(),
                stored,
                record,
            )?;
            if let Some(dr) = derived.as_ref() {
                pp = dr.preagg.cast();
            }
        } else if record.is_null() || sift_pg_map_record_covers_offer(stored, record, or) {
            pp = sift_pg_map_record_open(stored, rel, part.cast(), record, or)?;
        }
        if dict_gen != 0 {
            dict = dict.with_source(rel, part.cast(), &(*record).part);
        }
        drop(_mcxt);
        let need_rebind = !ce.is_null()
            || !mr.bound
            || mr.pb.stored != stored
            || mr.dict_gen != dict_gen
            || mr.layout_mapped != !derived.is_null()
            || derived.as_ref().is_some_and(|dr| mr.layout_outputs != dr.hdr.out_attnum)
            || !map_bind_same_layout(&mr.layout, pp.as_ref());
        if need_rebind {
            if ce.is_null() {
                sift_pg_map_mcxt_reset(mr.bcx, false);
                mr.match_rows = MatchRows::EMPTY;
                mr.pb.aggs = BoundAggs::EMPTY;
            }
            map_ensure_part_exc(mr, or)?;
            let mut _bind_old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(bind_cx.cast()));
            mr.pb = FromZeros::new_zeroed();
            mr.pb.stored = stored;
            mr.pb.stored_idx = stored_idx;
            mr.pb.key_dim = -1;
            mr.pb.pbind = mr.part_preds;
            let naggs = mr.run.spec().calls.len().max(1);
            mr.pb.dist_zones =
                palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), naggs * 8, 8, true)?.cast::<*const SiftZone>();
            mr.pb.dist_zones_done =
                palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), naggs, 1, true)?.cast::<bool>();
            let u = mr.run;
            let npred = u.npred();
            sift_agg_preagg_pred_bind_alloc(ptr::addr_of_mut!(mr.pb.pbind).cast(), npred, true)?;
            sift_agg_map_dim_part_init(mr)?;
            let n_nf_preds = opt_slice(u.preds().as_ptr(), npred.max(0) as usize)
                .iter()
                .filter(|p| p.op == SIFT_COL_CMP_ISNULL || p.op == SIFT_COL_CMP_NOTNULL)
                .count() as i32;
            let schema_ok = bind_cubes_rs(mr, or, pp, derived, stored, &dict, n_nf_preds, bind_cx.cast())?;
            if mr.pb.usable && !stored.is_null() {
                let cd = &(*pp).cube[mr.pb.cube as usize];
                (mr.pb.cd_att_bloom, mr.pb.cd_inputs) = map_cd_filter_rs(mr, or, stored, Some((cd, &mr.pb)))?;
            }
            if !schema_incompat.is_null()
                && pp.as_ref().is_some_and(|p| p.hdr.ncubes > 0)
                && !mr.pb.usable
                && !schema_ok
                && or.gd().is_some()
                && !or.is_remapped()
            {
                let mut all_leaves = true;
                for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                    if or.leaf(mr.dim_ctx.req[i].raw_leaf) < 0 {
                        all_leaves = false;
                        break;
                    }
                }
                if all_leaves {
                    let ext = &*mr.run.spec().ext;
                    let nel = u.nel().max(0) as usize;
                    for c in 0..nel {
                        if ((mr.dims >> c) & 1) != 0 && or.leaf(ext.elem.col_leaf[c]) < 0 {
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
                    map_bind_save_layout(&mut mr.layout, pp.as_ref());
                } else {
                    mr.layout.ncubes = 0;
                }
                mr.dict_gen = dict_gen;
                mr.layout_mapped = !derived.is_null();
                if let Some(dr) = derived.as_ref() {
                    mr.layout_outputs = dr.hdr.out_attnum;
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
            resolve_key_eq_rs(mr, pp)?;
        }
        if !mr.pb.usable && !derived.is_null() {
            let mut dptr = derived.cast();
            sift_pg_map_derived_list_release(&mut dptr);
            derived = dptr.cast();
            pp = ptr::null();
        }
        mr.pb.pp = pp;
        mr.pb.derived = derived;
        mr.pb.record = record;
        mr.bound = true;
        if let Some(cer) = ce.as_mut() {
            cer.derived_gen = dgen;
            cer.rec = *record;
            cer.pb = mr.pb;
            cer.usable = mr.pb.usable;
            cer.derived = derived;
        } else {
            mr.cur_derived = derived;
        }
        Ok(mr.pb.usable)
    }
}
