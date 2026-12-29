use super::{bind_aggs_rs, bind_bins_rs, bind_dims_rs};
use crate::common::{err_failed, host_alloc_in};
pub(crate) use crate::leaf::ops::{
    SiftPgMapInjectiveArgs, sift_pg_map_cube_skipped_grans, sift_pg_map_derived_list_bind_part,
    sift_pg_map_granule_rows, sift_pg_map_injective, sift_pg_map_part_cube_stats,
    sift_pg_map_record_open, sift_pg_map_vqual_bind,
};
use crate::map::abi::{
    CMapBind, CMapDerivedListPart, CMapElemBind, CMapPreagg, CMapPreaggCubeStats, CMapPreaggPart,
    CMapPreaggStored,
};
use crate::map::bound::{MapCdFilterRsArgs, map_cd_filter_rs};
use crate::map::contract::{map_fallback_work, map_physical_cost};
use crate::map::dim::{sift_agg_map_bind_notnull, sift_agg_map_dim_part_init};
use crate::map::emit::part::{
    map_part_cache_at_rs, part_cache_drop_derived_rs, sift_pg_map_derived_list_release,
    sift_pg_map_mcxt_reset, sift_pg_map_part_open_desc, sift_pg_map_record_covers_offer,
    sift_pg_map_stored_implied_preds, sift_r3_pg_mcxt_switch,
};
use crate::map_helpers::{map_bind_same_layout, map_bind_save_layout, map_ensure_part_exc};
use crate::preagg::dist::bind::{SiftAggPreaggElemBindCubeArgs, sift_agg_preagg_elem_bind_cube};
use crate::preagg::dist::sift_agg_preagg_dist_score;
use crate::preagg::dist::verify::{
    sift_agg_preagg_elem_bind_fdims, sift_agg_preagg_pred_bind_alloc,
};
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
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::abi::consts::SIFT_DERIVED_BASE_DICT_REF;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
#[inline]
unsafe fn sift_preagg_stored_residual(
    stored: *const c_void,
    spec: *const CSiftAggSpec,
) -> *const CSiftAggSpec {
    unsafe { crate::preagg::core::source_ledger::sift_preagg_stored_residual(stored.cast(), spec) }
}
#[inline]
unsafe fn sift_preagg_record_section(
    stored: *const c_void,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> u16 {
    unsafe {
        crate::preagg::core::source_live::sift_preagg_record_section(stored.cast(), record, o)
    }
}
struct BindCubesRsArgs {
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cubes: *const CMapPreaggPart,
    derived: *mut CMapDerivedListPart,
    stored: *mut c_void,
    dict: *const CSiftF2GranOffer,
    n_nf_preds: c_int,
    bind_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
}
unsafe fn bind_cubes_rs(
    BindCubesRsArgs {
        m,
        o,
        cubes,
        derived,
        stored,
        dict,
        n_nf_preds,
        bind_cx,
        err,
    }: BindCubesRsArgs,
) -> bool {
    if cubes.is_null() {
        return false;
    }
    unsafe {
        let mr = &mut *m;
        let u = &*mr.u;
        let spec = if !stored.is_null() {
            sift_preagg_stored_residual(stored, mr.spec)
        } else {
            mr.spec
        };
        let rdim = if mr.range_dim >= 0 {
            (*u.pipe).dim[mr.range_dim as usize]
        } else {
            ptr::null()
        };
        let implied = if !stored.is_null() {
            let imp = sift_pg_map_stored_implied_preds(
                stored,
                (*o).rel,
                (*o).schema.cast(),
                u.ps.pred.cast(),
                u.ps.npred,
                err,
            );
            return_on_error!(err, false);
            imp
        } else {
            ptr::null_mut()
        };
        let mut eb = CMapElemBind::default();
        if !sift_pg_map_vqual_bind(
            &mut eb,
            spec,
            o,
            rdim,
            mr.range_leaf,
            u.ps.npred,
            u.vqual_exact,
            bind_cx.cast(),
            err,
        ) || err_failed(err)
        {
            return false;
        }
        let gran_rows = f64::from(sift_pg_map_granule_rows());
        let part_rows = f64::from((*cubes).ngranules.max(1)) * gran_rows;
        let range_day_only = mr.range_dim >= 0 && !sift_agg_preagg_range_month_aligned(rdim.cast());
        let mut best_miss = i32::MAX;
        let mut best = f64::MAX;
        let mut schema_ok = false;
        let ncubes = usize::from((*cubes).ncubes).min(48);
        let naggs = (*mr.spec).naggs.max(1) as usize;
        let npred_alloc = u.ps.npred.max(1) as usize;
        for k in 0..ncubes {
            let cd = ptr::addr_of!((*cubes).cube[k]);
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
            try_pb.meas = crate::common::host_alloc_typed::<c_int>(cur_cx, naggs, 4, false);
            try_pb.dist_mode = crate::common::host_alloc_typed::<u8>(cur_cx, naggs, 1, false);
            try_pb.dist = crate::common::host_alloc_typed::<c_int>(cur_cx, naggs, 4, false);
            try_pb.dist_str = crate::common::host_alloc_typed::<bool>(cur_cx, naggs, 1, false);
            try_pb.dist_nn_meas = crate::common::host_alloc_typed::<c_int>(cur_cx, naggs, 4, false);
            sift_agg_preagg_pred_bind_alloc(
                ptr::addr_of_mut!(try_pb.pbind).cast(),
                u.ps.npred,
                false,
            );
            try_pb.eb.pred_dim =
                host_alloc_in(ptr::null_mut::<HostMemCtx>(), npred_alloc * 4, 4, false)
                    .cast::<c_int>();
            let (mut nf_covered, mut fb) = (0, 0);
            if !bind_dims_rs(m, o, cd, &mut try_pb, &mut nf_covered, &mut fb, err)
                || err_failed(err)
            {
                return_on_error!(err, false);
                continue;
            }
            if !(*mr.spec).scope_weights.is_null() {
                let raw = if u.scope_col >= 0 {
                    (*u.cols.add(u.scope_col as usize)).leaf
                } else {
                    -1
                };
                if !sift_agg_preagg_scope_bind(
                    (*mr.spec).scope_weights,
                    o,
                    cd,
                    raw,
                    ptr::addr_of_mut!(try_pb.scope),
                ) {
                    continue;
                }
            }
            try_pb.eb.range_day_only = range_day_only;
            try_pb.eb.cal_stride = mr.cal_stride;
            try_pb.eb.cal_typid = mr.cal_typid;
            try_pb.eb.cal_date_source = mr.cal_date_source;
            sift_agg_preagg_elem_bind_cube(SiftAggPreaggElemBindCubeArgs {
                o,
                cd,
                preds: u.ps.pred,
                npred: u.ps.npred,
                pbind: ptr::addr_of_mut!(try_pb.pbind).cast(),
                range_leaf: mr.range_leaf,
                month_leaf: mr.month_leaf,
                eb: ptr::addr_of_mut!(try_pb.eb).cast(),
                score_io: &mut fb,
            });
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
                let sk = sift_pg_map_cube_skipped_grans((*o).rel, cubes.cast(), k as i32, err);
                return_on_error!(err, false);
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
                && bind_aggs_rs(m, o, cd, &mut try_pb, dict)
                && bind_bins_rs(m, o, cd, &mut try_pb, err)
            {
                return_on_error!(err, false);
                schema_ok = true;
                let dicts_ok =
                    sift_agg_preagg_dim_dicts(dict, cd, try_pb.dict.as_mut_ptr(), derived.cast());
                let inj_ok = if !dicts_ok {
                    false
                } else if !mr.has_count_rows || mr.dim_ctx.kdim >= 0 {
                    true
                } else {
                    let ok = sift_pg_map_injective(SiftPgMapInjectiveArgs {
                        spec: mr.spec,
                        em: ptr::addr_of!(u.em).cast(),
                        eev: u.eev,
                        pipe: u.pipe.cast(),
                        dict: ptr::addr_of!(try_pb.dict[try_pb.key_dim as usize].d).cast(),
                        bcx: bind_cx.cast(),
                        keep: mr.keep.as_mut_ptr(),
                        err,
                    });
                    return_on_error!(err, false);
                    ok
                };
                if inj_ok {
                    let df = sift_agg_preagg_dist_score(
                        opt_slice(try_pb.dist_mode, (*mr.spec).naggs as usize),
                        (*mr.spec).naggs,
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
            return_on_error!(err, false);
        }
        schema_ok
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
            if offs.len() == nd + 1 && bytes.len() == blen {
                (offs, bytes, true)
            } else {
                (&[][..], &[][..], false)
            }
        } else {
            (&[][..], &[][..], dict.part)
        };
        let needle = opt_slice(sp_bytes, slen as usize);
        map_key_eq_dict_bound(kd, dim_kind, loaded, offs, bytes, needle)
    }
}
unsafe fn resolve_key_eq_rs(
    mr: &mut CMapPreagg,
    pp: *const CMapPreaggPart,
    err: *mut SiftErrBuf,
) {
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
            crate::map::contract::sift_pg_map_where_eq_str(mr.eev, 0, &mut sp_bytes, &mut slen, err);
        if err_failed(err) || !has_eq {
            return;
        }
        if let Some((lo, hi)) =
            map_key_eq_dict_bound_for_dim(mr, &cd.dim_kind, kd, sp_bytes, slen)
        {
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
        let mr = &mut *m;
        let or = &*o;
        let dgen = if !record_in.is_null() {
            (*record_in).link.derived_gen
        } else {
            0
        };
        let dict_gen = if !record_in.is_null()
            && ((*record_in).link.flags & SIFT_DERIVED_BASE_DICT_REF) == 0
        {
            dgen
        } else {
            0
        };
        let want_tag = sift_preagg_record_section(stored, record_in, o);
        let mut dict = *or;
        let rel = if !stored.is_null() {
            (*stored.cast::<CMapPreaggStored>()).index
        } else {
            or.rel
        };
        let ce = if !stored.is_null() && !record_in.is_null() && dgen != 0 {
            let c = map_part_cache_at_rs(m, stored, stored_idx, err);
            return_on_error!(err, false);
            c
        } else {
            ptr::null_mut()
        };
        let pay_cx = if !ce.is_null() {
            (*ce).cx
        } else {
            mr.payload_cx.cast()
        };
        let bind_cx = if !ce.is_null() {
            (*ce).cx
        } else {
            mr.bcx.cast()
        };
        sift_pg_base::guard::write_opt(schema_incompat, false);
        if !ce.is_null()
            && (*ce).derived_gen == dgen
            && (!mr.list_ext.is_null()
                || (!(*ce).pb.pp.is_null()
                    && (*(*ce).pb.pp.cast::<CMapPreaggPart>()).sec_tag == want_tag))
        {
            mr.pb = (*ce).pb;
            mr.bound_record = (*ce).rec;
            mr.pb.record = ptr::addr_of!(mr.bound_record);
            mr.bound = true;
            mr.cur_cache = ce;
            return (*ce).usable;
        }
        let prev_gen = if !mr.pb.record.is_null() {
            (*mr.pb.record).link.derived_gen
        } else {
            0
        };
        if ce.is_null()
            && mr.bound
            && prev_gen == dgen
            && mr.pb.stored == stored
            && (!mr.list_ext.is_null()
                || (!mr.pb.pp.is_null()
                    && (*mr.pb.pp.cast::<CMapPreaggPart>()).sec_tag == want_tag))
        {
            mr.cur_cache = ptr::null_mut();
            return mr.pb.usable;
        }
        mr.cur_cache = ce;
        let record: *const SiftDerivedRecord = if !record_in.is_null() {
            mr.bound_record = *record_in;
            ptr::addr_of!(mr.bound_record)
        } else {
            ptr::null()
        };
        let old;
        let part;
        if !ce.is_null() && !(*ce).part.is_null() && (*ce).part_gen_cached == dgen {
            old = sift_r3_pg_mcxt_switch(pay_cx.cast());
            part = (*ce).part;
            part_cache_drop_derived_rs(ce);
        } else {
            if !ce.is_null() {
                part_cache_drop_derived_rs(ce);
            } else {
                sift_pg_map_derived_list_release(&mut mr.cur_derived);
            }
            sift_pg_map_mcxt_reset(pay_cx.cast(), false);
            if !ce.is_null() {
                (*ce).part = ptr::null();
                (*ce).counts = ptr::null_mut();
                (*ce).part_gen_cached = 0;
            }
            old = sift_r3_pg_mcxt_switch(pay_cx.cast());
            part = if !record.is_null() {
                let p = sift_pg_map_part_open_desc(rel, ptr::addr_of!((*record).part).cast(), err);
                if err_failed(err) {
                    sift_r3_pg_mcxt_switch(old);
                    return false;
                }
                p
            } else {
                or.part.cast()
            };
        }
        let mut derived: *mut CMapDerivedListPart = ptr::null_mut();
        let mut pp: *const CMapPreaggPart = ptr::null();
        if !mr.list_ext.is_null() {
            derived = sift_pg_map_derived_list_bind_part(
                ptr::addr_of_mut!(mr.list_bind).cast(),
                o,
                rel,
                part.cast(),
                stored,
                record,
                err,
            );
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return false;
            }
            if !derived.is_null() {
                pp = (*derived).preagg;
            }
        } else if record.is_null() || sift_pg_map_record_covers_offer(stored, record, o) {
            pp = sift_pg_map_record_open(stored, rel, part.cast(), record, o, err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return false;
            }
        }
        if dict_gen != 0 {
            dict.rel = rel;
            dict.part = part.cast();
            dict.desc = ptr::addr_of!((*record).part).cast();
        }
        sift_r3_pg_mcxt_switch(old);
        let need_rebind = !ce.is_null()
            || !mr.bound
            || mr.pb.stored != stored
            || mr.dict_gen != dict_gen
            || mr.layout_mapped != !derived.is_null()
            || (!derived.is_null() && mr.layout_outputs != (*derived).out_attnum)
            || !map_bind_same_layout(&mr.layout, pp);
        if need_rebind {
            if ce.is_null() {
                sift_pg_map_mcxt_reset(mr.bcx, false);
                mr.match_rows = ptr::null_mut();
                mr.match_cap = 0;
            }
            map_ensure_part_exc(&mut *m, o, err);
            return_on_error!(err, false);
            let bind_old = sift_r3_pg_mcxt_switch(bind_cx.cast());
            mr.pb = FromZeros::new_zeroed();
            mr.pb.stored = stored;
            mr.pb.stored_idx = stored_idx;
            mr.pb.key_dim = -1;
            mr.pb.pbind = mr.part_preds;
            let naggs = (*mr.spec).naggs.max(1) as usize;
            mr.pb.dist_zones = host_alloc_in(ptr::null_mut::<HostMemCtx>(), naggs * 8, 8, true)
                .cast::<*const SiftZone>();
            mr.pb.dist_zones_done =
                host_alloc_in(ptr::null_mut::<HostMemCtx>(), naggs, 1, true).cast::<bool>();
            let npred = (*mr.u).ps.npred;
            sift_agg_preagg_pred_bind_alloc(ptr::addr_of_mut!(mr.pb.pbind).cast(), npred, true);
            sift_agg_map_dim_part_init(m, &mut mr.pb.db);
            let mut n_nf_preds = 0;
            for k in 0..(npred.max(0) as usize) {
                let op = (*(*mr.u).ps.pred.add(k)).op;
                if op == SIFT_COL_CMP_ISNULL || op == SIFT_COL_CMP_NOTNULL {
                    n_nf_preds += 1;
                }
            }
            let schema_ok = bind_cubes_rs(BindCubesRsArgs {
                m,
                o,
                cubes: pp,
                derived,
                stored,
                dict: &dict,
                n_nf_preds,
                bind_cx: bind_cx.cast(),
                err,
            });
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(bind_old);
                return false;
            }
            if mr.pb.usable && !stored.is_null() {
                let cd = ptr::addr_of!((*pp).cube[mr.pb.cube as usize]);
                let pb_ptr = ptr::addr_of!(mr.pb);
                map_cd_filter_rs(MapCdFilterRsArgs {
                    m,
                    o,
                    stored: stored.cast::<CMapPreaggStored>(),
                    cd,
                    pb: pb_ptr,
                    att_bloom_out: &mut mr.pb.cd_att_bloom,
                    inputs_out: &mut mr.pb.cd_inputs,
                    err,
                });
                if err_failed(err) {
                    sift_r3_pg_mcxt_switch(bind_old);
                    return false;
                }
            }
            if !schema_incompat.is_null()
                && !pp.is_null()
                && (*pp).ncubes > 0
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
                    let nel = (*mr.u).nel.max(0) as usize;
                    for c in 0..nel {
                        if ((mr.dims >> c) & 1) != 0
                            && or.offer_leaf((*(*mr.spec).ext).elem.col_leaf[c]) < 0
                        {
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
                if !derived.is_null() {
                    mr.layout_outputs = (*derived).out_attnum;
                }
            }
            sift_r3_pg_mcxt_switch(bind_old);
        } else if !derived.is_null() && mr.pb.usable {
            sift_agg_preagg_rebind_list_dicts(
                ptr::addr_of!((*pp).cube[mr.pb.cube as usize]),
                mr.pb.dict.as_mut_ptr(),
                derived.cast(),
            );
        }
        if mr.pb.usable && !pp.is_null() {
            resolve_key_eq_rs(mr, pp, err);
            return_on_error!(err, false);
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
        if !ce.is_null() {
            (*ce).derived_gen = dgen;
            (*ce).rec = *record;
            (*ce).pb = mr.pb;
            (*ce).usable = mr.pb.usable;
            (*ce).derived = derived.cast();
        } else {
            mr.cur_derived = derived.cast();
        }
        mr.pb.usable
    }
}
