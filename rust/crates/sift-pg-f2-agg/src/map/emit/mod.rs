pub(crate) use crate::leaf::ops::{
    sift_pg_map_cell_count_get, sift_pg_map_eval_jexpr, sift_pg_map_gran_wire_len,
};
use sift_pg_base::zero::FromZeros;
pub(crate) mod budget;
pub(crate) mod part;
use crate::common::{err_failed, err_status};
pub(crate) use crate::map::abi::cube_info;
use crate::map::abi::{CMapBind, CMapPreagg, SIFT_PREAGG_VQUAL_MAX_SPANS};
pub(crate) use crate::map::dim::sift_agg_map_apply_exact_spans;
use crate::map::dim::sift_agg_map_mem_exact_keys;
use crate::preagg::elem_month::plan::sift_agg_preagg_date_span_to_dim;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::soa::sift_agg_preagg_apply_pred_bound;
pub(crate) use crate::preagg::soa::{SiftAggPreaggTightenBoundArgs, sift_agg_preagg_tighten_bound};
use crate::two::star_read::CSiftPreaggReadSpec;
pub use budget::*;
use core::ffi::c_int;
use core::ptr;
pub(crate) use part::*;
use sift_abi::col::SIFT_COL_CMP_IN;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::contract_emit::{
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, elem_cube_per_cell_masked, elem_raw_budget,
};
use sift_f2_agg::map_preagg::emit_cost::{
    MapMatchFractionArgs, MapReadSpecAggMasksArgs, map_match_fraction, map_read_spec_agg_masks,
    map_time_fraction,
};
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
pub(crate) use sift_pg_agg_plan::plan::star::push::sift_star_dim_range;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_vec::VEC_WORDS;
const SIFT_PREAGG_FILTERED_CELL_SHARE: f64 = 0.28;
pub(crate) use crate::consts::SIFT_GVIS_PER_ROW;
use crate::consts::{
    MJ_SRC_ATTR, MJ_SRC_KDIM, MJ_SRC_LDIM, SAGG_SRC_DIM, SIFT_AGG_JOINED_DIM, SIFT_PSCOPE_NONE,
};
pub(super) unsafe fn map_where_eq_str(
    eev: *const sift_abi::handles::SiftAggElemEval,
    err: *mut SiftErrBuf,
) -> Option<(*const u8, u32)> {
    let (mut sp_bytes, mut slen) = (ptr::null(), 0u32);
    let has_eq = unsafe {
        crate::map::contract::sift_pg_map_where_eq_str(eev, 0, &mut sp_bytes, &mut slen, err)
    };
    if !err_failed(err) && has_eq {
        Some((sp_bytes, slen))
    } else {
        None
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggGranCount {
    pub ncells: u32,
    pub min_block_cells: u16,
    pub prunable_dim_mask: u16,
}
use crate::map::cover::combine::zone_has_int_range;
pub(crate) unsafe fn sift_agg_map_dim_emit_prep(m: *mut CMapPreagg, n: u32) {
    if m.is_null() {
        return;
    }
    unsafe {
        let mr = &mut *m;
        let em = &(*mr.u).em;
        let dc = &mut mr.dim_ctx;
        for i in 0..(dc.nattr.max(0) as usize) {
            (**em.out.add(dc.attr[i].slot as usize)).len = n as u16;
        }
        if dc.month_shifted {
            if dc.month_in_jexpr {
                dc.shift_vec.len = n as u16;
            } else {
                (**em.out.add(dc.month_date_slot as usize)).len = n as u16;
            }
        }
        let mut mask = dc.ldim_pay_used;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            dc.lvec[p].len = n as u16;
        }
        let mut mask = dc.kdim_pay_used;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            dc.kvec[p].len = n as u16;
        }
    }
}
pub(crate) unsafe fn sift_agg_map_dim_build_keys(m: *mut CMapPreagg, n: u32) {
    if m.is_null() {
        return;
    }
    unsafe {
        let mr = &mut *m;
        let em = &(*mr.u).em;
        let p = &*em.pipe;
        let nkeys = (*mr.spec).nkeys.max(0) as usize;
        for i in 0..nkeys {
            let k = &*(*mr.spec).key.add(i);
            let slot_vec = if mr.rpay[i] >= 0 {
                mr.rvec[i].len = n as u16;
                ptr::addr_of_mut!(mr.rvec[i])
            } else if mr.dim_ctx.month_shifted
                && mr.dim_ctx.month_in_jexpr
                && i as i32 == mr.month_key_idx
            {
                ptr::addr_of_mut!(mr.dim_ctx.shift_vec)
            } else if mr.dim_ctx.key_jexpr[i] >= 0 {
                ptr::addr_of_mut!(mr.dim_ctx.jexpr[mr.dim_ctx.key_jexpr[i] as usize].out_vec)
            } else if k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim == SIFT_AGG_JOINED_DIM
                && !mr.list_ext.is_null()
            {
                let le = &*mr.list_ext;
                let es = if k.slot >= 0 && k.slot < le.njexpr && !le.jexpr_elem_slot.is_null() {
                    c_int::from(*le.jexpr_elem_slot.add(k.slot as usize))
                } else {
                    -1
                };
                if es >= 0 {
                    ptr::addr_of_mut!(mr.ev[es as usize])
                } else {
                    *em.out.add(*p.key_slot.add(i) as usize)
                }
            } else if mr.dim_ctx.ldim >= 0
                && k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim == mr.dim_ctx.ldim
            {
                ptr::addr_of_mut!(mr.dim_ctx.lvec[k.slot as usize])
            } else if mr.dim_ctx.kdim >= 0
                && k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim == mr.dim_ctx.kdim
            {
                ptr::addr_of_mut!(mr.dim_ctx.kvec[k.slot as usize])
            } else {
                *em.out.add(*p.key_slot.add(i) as usize)
            };
            *mr.keyvec.add(i) = slot_vec;
        }
    }
}
pub unsafe fn sift_agg_map_dim_batch_reset(m: *mut CMapPreagg) {
    if m.is_null() {
        return;
    }
    unsafe {
        let mr = &mut *m;
        let em = &(*mr.u).em;
        let dc = &mr.dim_ctx;
        for i in 0..(dc.nattr.max(0) as usize) {
            ptr::write_bytes(*em.out_valid.add(dc.attr[i].slot as usize), 0, VEC_WORDS);
        }
        if dc.month_shifted {
            let vp = if dc.month_in_jexpr {
                dc.shift_valid
            } else {
                *em.out_valid.add(dc.month_date_slot as usize)
            };
            ptr::write_bytes(vp, 0, VEC_WORDS);
        }
        let mut mask = dc.ldim_pay_used;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            ptr::write_bytes(dc.lvalid[p], 0, VEC_WORDS);
        }
        let mut mask = dc.kdim_pay_used;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            ptr::write_bytes(dc.kvalid[p], 0, VEC_WORDS);
        }
    }
}
pub(crate) unsafe fn map_dim_eval_jexpr_rs(
    m: *mut CMapPreagg,
    bs: *const CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                if m.is_null() {
                    return Ok(());
                }
                {
                    let mr = &mut *m;
                    let em = &(*mr.u).em;
                    let dc = &mut mr.dim_ctx;
                    for j in 0..(dc.njexpr.max(0) as usize) {
                        let mj = &mut dc.jexpr[j];
                        let mut ins: [*const CSiftVec; 256] = [ptr::null(); 256];
                        for (c, islot) in ins
                            .iter_mut()
                            .enumerate()
                            .take(mj.nin.clamp(0, 256) as usize)
                        {
                            *islot = match mj.src_kind[c] {
                                MJ_SRC_ATTR => *em.out.add(mj.pay[c] as usize),
                                MJ_SRC_LDIM => ptr::addr_of!(dc.lvec[mj.pay[c] as usize]),
                                MJ_SRC_KDIM => ptr::addr_of!(dc.kvec[mj.pay[c] as usize]),
                                _ => ptr::addr_of!(mr.ev[0]),
                            };
                        }
                        sift_pg_map_eval_jexpr(
                            mj.pg,
                            ins.as_ptr(),
                            bs,
                            ptr::addr_of_mut!(mj.out_vec).cast::<u8>(),
                            err,
                        );
                        return_on_error!(err, Ok(()));
                        if !mj.is_jexpr {
                            let dst_idx = (em.ncols + em.nel + mj.idx) as usize;
                            *em.out.add(dst_idx) = ptr::addr_of_mut!(mj.out_vec);
                        }
                    }
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
fn apply_time_spans_impl(
    m: &mut CMapPreagg,
    cd: &CSiftPreaggCubeDesc,
    d: c_int,
    src_lo: &[i64],
    src_hi: &[i64],
    spec: &mut CSiftPreaggReadSpec,
) {
    let ns = src_lo.len().min(src_hi.len());
    if d < 0 || ns == 0 || ns > SIFT_PREAGG_VQUAL_MAX_SPANS {
        return;
    }
    let kind = u32::from(cd.dim_kind[d as usize]);
    let mut all_lo = i64::MAX;
    let mut all_hi = i64::MIN;
    unsafe {
        for s in 0..ns {
            let (mut lo, mut hi) = (0i64, 0i64);
            if !sift_agg_preagg_date_span_to_dim(kind, src_lo[s], src_hi[s], &mut lo, &mut hi) {
                return;
            }
            m.span_lo[s] = lo;
            m.span_hi[s] = hi;
            all_lo = all_lo.min(lo);
            all_hi = all_hi.max(hi);
        }
        sift_agg_preagg_tighten_bound(SiftAggPreaggTightenBoundArgs {
            spec,
            d,
            uns: false,
            require_nonnull: true,
            set_lo: true,
            lo: all_lo,
            set_hi: true,
            hi: all_hi,
        });
        let db = &mut spec.dim_bound[d as usize];
        if ns > 1 && db.nspans == 0 {
            db.nspans = ns as u16;
            db.span_lo = m.span_lo.as_ptr();
            db.span_hi = m.span_hi.as_ptr();
        }
    }
}
pub(crate) unsafe fn map_time_frac_impl(
    m: *mut CMapPreagg,
    pb: *const CMapBind,
    o: &CSiftF2GranOffer,
    use_gran_zone: bool,
    err: *mut SiftErrBuf,
) -> (f64, bool) {
    unsafe {
        let vq = if !pb.is_null() {
            (*pb).eb.vq
        } else {
            ptr::null()
        };
        let mut slo = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
        let mut shi = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
        let mut nspans = 0usize;
        if !vq.is_null() && !(*vq).always_true && (*vq).nspans > 0 {
            let vqr = &*vq;
            nspans = (vqr.nspans as usize).min(SIFT_PREAGG_VQUAL_MAX_SPANS);
            slo[..nspans].copy_from_slice(&vqr.lo[..nspans]);
            shi[..nspans].copy_from_slice(&vqr.hi[..nspans]);
        } else if (*m).range_dim >= 0 {
            let rdim = (*(*(*m).u).pipe).dim[(*m).range_dim as usize];
            if rdim.is_null() {
                return (1.0, false);
            }
            let nrng = crate::abi_readers::rdim_nrng(rdim.cast());
            if nrng == 0 {
                return (1.0, false);
            }
            for r in 0..(nrng as usize).min(SIFT_PREAGG_VQUAL_MAX_SPANS) {
                if !sift_star_dim_range(rdim.cast(), r as u32, &mut slo[nspans], &mut shi[nspans]) {
                    return (1.0, false);
                }
                nspans += 1;
            }
        } else {
            return (1.0, false);
        }
        let (mut z, mut has_z) = (SiftZone::default(), false);
        if !o.gd.is_null() && !pb.is_null() && !(*pb).eb.vq_zones.is_null() {
            let vz = &*(*pb).eb.vq_zones.add(o.g as usize);
            if zone_has_int_range(vz) {
                z = *vz;
                has_z = true;
            }
        }
        if !has_z && use_gran_zone && !o.gd.is_null() && (*m).range_leaf >= 0 {
            has_z = crate::map_helpers::map_offer_int_zone_at(
                m,
                o,
                o.offer_leaf((*m).range_leaf),
                o.g,
                &mut z,
            );
            return_on_error!(err, (1.0, false));
        }
        map_time_fraction(
            &slo[..nspans],
            &shi[..nspans],
            has_z,
            z.min_bits as i64,
            z.max_bits as i64,
            z.nnull,
        )
    }
}
pub(crate) unsafe fn map_match_frac_impl(
    m: *mut CMapPreagg,
    pb: *const CMapBind,
    o: &CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> f64 {
    unsafe {
        let (tf, _) = map_time_frac_impl(m, pb, o, true, err);
        return_on_error!(err, 1.0);
        let dc = &(*m).dim_ctx;
        let mut z = SiftZone::default();
        let has_mz = if dc.has_mem_filter && dc.mem_has_bounds && dc.mem_leaf >= 0 {
            let lphys = o.offer_leaf(dc.mem_leaf);
            lphys >= 0 && crate::map_helpers::map_offer_int_zone_at(m, o, lphys, o.g, &mut z)
        } else {
            false
        };
        return_on_error!(err, 1.0);
        let in_zone_keys = if has_mz {
            let mut nexact = 0u32;
            let exact = sift_agg_map_mem_exact_keys(m, &mut nexact);
            if !exact.is_null() && nexact > 0 {
                let (_, cnt) = sift_f2_agg::map_preagg::kmap::i64_zone_slice(
                    opt_slice(exact, nexact as usize),
                    z.min_bits as i64,
                    z.max_bits as i64,
                );
                Some(cnt)
            } else {
                None
            }
        } else {
            None
        };
        map_match_fraction(MapMatchFractionArgs {
            time_frac: tf,
            has_mem_bounds: dc.has_mem_filter && dc.mem_has_bounds,
            mem_min: dc.mem_min,
            mem_max: dc.mem_max,
            mem_nkeys: u64::from(dc.mem_nkeys),
            has_mem_zone: has_mz,
            mz_min: z.min_bits as i64,
            mz_max: z.max_bits as i64,
            in_zone_keys,
        })
    }
}
pub(crate) unsafe fn map_build_read_spec_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    spec: *mut CSiftPreaggReadSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            if m.is_null() || o.is_null() || cd.is_null() || spec.is_null() {
                return Ok(());
            }
            unsafe {
                let mr = &mut *m;
                let or = &*o;
                let cdr = &*cd;
                let sp = &mut *spec;
                *sp = FromZeros::new_zeroed();
                let nel = (*mr.u).nel.max(0) as usize;
                for c in 0..nel {
                    if ((mr.dims >> c) & 1) != 0 && mr.pb.cdim[c] >= 0 {
                        sp.dim_mask |= 1u16 << (mr.pb.cdim[c] as u32);
                    }
                }
                let nf_dim = mr.pb.pbind.nf_dim;
                let fixed = [
                    mr.pb.key_dim,
                    mr.pb.nn_dim,
                    mr.pb.eb.vq_month_dim,
                    mr.pb.eb.range_month_dim,
                    mr.pb.eb.month_key_dim,
                    nf_dim,
                    if mr.pb.scope.mode != SIFT_PSCOPE_NONE {
                        mr.pb.scope.scope_dim
                    } else {
                        -1
                    },
                ];
                for d in fixed {
                    if (0..16).contains(&d) {
                        sp.dim_mask |= 1u16 << (d as u32);
                    }
                }
                for i in 0..(mr.dim_ctx.nreq.max(0) as usize) {
                    let d = mr.pb.db.req[i].dim;
                    if (0..16).contains(&d) {
                        sp.dim_mask |= 1u16 << (d as u32);
                    }
                }
                let offer_zone = |leaf: u16| -> Option<SiftZone> {
                    let mut z = SiftZone::default();
                    let ok = crate::map_helpers::map_offer_int_zone_at(
                        m,
                        o,
                        c_int::from(leaf),
                        if (o).is_null() { 0 } else { (*(o)).g },
                        &mut z,
                    );
                    if ok && !err_failed(err) {
                        Some(z)
                    } else {
                        None
                    }
                };
                let npred = (*mr.u).ps.npred.max(0) as usize;
                for (k, &d) in sift_pg_base::guard::opt_slice(mr.pb.eb.pred_dim, npred)
                    .iter()
                    .enumerate()
                {
                    if !(0..16).contains(&d) {
                        continue;
                    }
                    sp.dim_mask |= 1u16 << (d as u32);
                    if !or.rows_pass {
                        let p = (*mr.u).ps.pred.add(k);
                        sift_agg_preagg_apply_pred_bound(cd, mr.pb.dict.as_ptr(), d, p, spec);
                        if (*p).op == SIFT_COL_CMP_IN && cdr.dim_kind[d as usize] == SIFT_PDIM_INT64
                        {
                            let z_opt = offer_zone(cdr.dim_leaf[d as usize]);
                            return_on_error!(err, Ok(()));
                            if k as i32 == mr.dim_ctx.mem_in_pred
                                && !mr.dim_ctx.mem_in_vals.is_null()
                                && mr.dim_ctx.mem_in_nvals > 0
                            {
                                sift_agg_map_apply_exact_spans(
                                    spec,
                                    d,
                                    mr.dim_ctx.mem_in_vals,
                                    mr.dim_ctx.mem_in_nvals,
                                    z_opt.as_ref().map_or(ptr::null(), |z| z),
                                );
                            } else if d == 0
                                && let Some(z) = z_opt
                            {
                                let mut lo = 0i64;
                                let mut hi = 0i64;
                                if crate::map::dim::sift_agg_map_in_zone_bounds(
                                    (*(*(m)).u).ps.pred.add((k as i32) as usize),
                                    &z,
                                    &mut lo,
                                    &mut hi,
                                ) && !err_failed(err)
                                {
                                    sift_agg_preagg_tighten_bound(SiftAggPreaggTightenBoundArgs {
                                        spec,
                                        d,
                                        uns: false,
                                        require_nonnull: true,
                                        set_lo: true,
                                        lo,
                                        set_hi: true,
                                        hi,
                                    });
                                }
                                return_on_error!(err, Ok(()));
                            }
                        }
                    }
                }
                if !mr.pb.eb.vq.is_null() {
                    let vq = &*mr.pb.eb.vq;
                    for k in 0..(vq.nexcl.clamp(0, 32) as usize) {
                        let d = mr.pb.eb.excl_dim[k];
                        if (0..16).contains(&d) {
                            sp.dim_mask |= 1u16 << (d as u32);
                        }
                    }
                    for k in 0..(vq.ndpred.clamp(0, 32) as usize) {
                        let d = mr.pb.eb.dpred_dim[k];
                        if (0..16).contains(&d) {
                            sp.dim_mask |= 1u16 << (d as u32);
                        }
                    }
                }
                if !mr.pb.eb.vq.is_null()
                    && !(*mr.pb.eb.vq).always_true
                    && (*mr.pb.eb.vq).nspans > 0
                    && mr.pb.eb.vq_month_dim >= 0
                {
                    let vq = &*mr.pb.eb.vq;
                    let ns = (vq.nspans as usize).min(SIFT_PREAGG_VQUAL_MAX_SPANS);
                    apply_time_spans_impl(
                        &mut *(m),
                        cdr,
                        mr.pb.eb.vq_month_dim,
                        &vq.lo[..ns],
                        &vq.hi[..ns],
                        sp,
                    );
                } else if mr.range_dim >= 0 && mr.pb.eb.range_month_dim >= 0 {
                    let rdim = (*(*mr.u).pipe).dim[mr.range_dim as usize];
                    if !rdim.is_null() {
                        let nrng = crate::abi_readers::rdim_nrng(rdim.cast()) as usize;
                        if nrng > 0 && nrng <= SIFT_PREAGG_VQUAL_MAX_SPANS {
                            let mut rlo = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
                            let mut rhi = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
                            let mut all_ok = true;
                            for r in 0..nrng {
                                if !sift_star_dim_range(
                                    rdim.cast(),
                                    r as u32,
                                    &mut rlo[r],
                                    &mut rhi[r],
                                ) {
                                    all_ok = false;
                                    break;
                                }
                            }
                            if all_ok {
                                apply_time_spans_impl(
                                    &mut *(m),
                                    cdr,
                                    mr.pb.eb.range_month_dim,
                                    &rlo[..nrng],
                                    &rhi[..nrng],
                                    sp,
                                );
                            }
                        }
                    }
                }
                if mr.dim_ctx.ldim >= 0 && mr.dim_ctx.ldim_req >= 0 {
                    let ld = mr.pb.db.req[mr.dim_ctx.ldim_req as usize].dim;
                    if (0..16).contains(&ld) && cdr.dim_kind[ld as usize] == SIFT_PDIM_INT64 {
                        let mut nexact = 0u32;
                        let exact = sift_agg_map_mem_exact_keys(m, &mut nexact);
                        if !exact.is_null() && nexact > 0 {
                            let z_opt = offer_zone(cdr.dim_leaf[ld as usize]);
                            return_on_error!(err, Ok(()));
                            sift_agg_map_apply_exact_spans(
                                spec,
                                ld,
                                exact,
                                nexact,
                                z_opt.as_ref().map_or(ptr::null(), |z| z),
                            );
                        } else if mr.dim_ctx.ldim_has_bounds {
                            sift_agg_preagg_tighten_bound(SiftAggPreaggTightenBoundArgs {
                                spec,
                                d: ld,
                                uns: false,
                                require_nonnull: true,
                                set_lo: true,
                                lo: mr.dim_ctx.ldim_min,
                                set_hi: true,
                                hi: mr.dim_ctx.ldim_max,
                            });
                        } else {
                            sift_agg_preagg_tighten_bound(SiftAggPreaggTightenBoundArgs {
                                spec,
                                d: ld,
                                uns: false,
                                require_nonnull: true,
                                set_lo: true,
                                lo: 1,
                                set_hi: true,
                                hi: 0,
                            });
                        }
                    }
                }
                let kd = mr.pb.key_dim;
                if mr.pb.key_eq_exact && (0..16).contains(&kd) {
                    let (lo, hi) = if mr.pb.key_eq_code >= 0 {
                        let code = i64::from(mr.pb.key_eq_code);
                        (code, code)
                    } else {
                        (1, 0)
                    };
                    sift_agg_preagg_tighten_bound(SiftAggPreaggTightenBoundArgs {
                        spec,
                        d: kd,
                        uns: true,
                        require_nonnull: true,
                        set_lo: true,
                        lo,
                        set_hi: true,
                        hi,
                    });
                } else if (0..16).contains(&kd)
                    && cdr.dim_kind[kd as usize] == SIFT_PDIM_DICT32
                    && !mr.eev.is_null()
                {
                    let eq_str = map_where_eq_str(mr.eev, err);
                    return_on_error!(err, Ok(()));
                    if let Some((sp_bytes, slen)) = eq_str {
                        if let Some((lo, hi)) =
                            crate::map::bind::payload::map_key_eq_dict_bound_for_dim(
                                mr,
                                &cdr.dim_kind,
                                kd,
                                sp_bytes,
                                slen,
                            )
                        {
                            sift_agg_preagg_tighten_bound(SiftAggPreaggTightenBoundArgs {
                                spec,
                                d: kd,
                                uns: true,
                                require_nonnull: true,
                                set_lo: true,
                                lo,
                                set_hi: true,
                                hi,
                            });
                        }
                    }
                }
                let na = (*mr.spec).naggs.max(0) as usize;
                let (dm, mm, dsm, nb, nf) = map_read_spec_agg_masks(MapReadSpecAggMasksArgs {
                    meas: opt_slice(mr.pb.meas, na),
                    dist_mode: opt_slice(mr.pb.dist_mode, na),
                    dist: opt_slice(mr.pb.dist, na),
                    bin_mask: opt_slice(mr.pb.bin_mask, na),
                    bin_direct: mr.pb.bin_direct,
                    enum_direct: mr.pb.enum_direct,
                    cd_bin_meas: cdr.bin_meas,
                    cd_flags: cdr.flags,
                    cd_ndims: cdr.ndims,
                    nn_meas: mr.pb.nn_meas,
                    bcol: mr.pb.bcol,
                    is_per_fact: mr.pb.is_per_fact,
                    has_count_rows_kdim: mr.has_count_rows && mr.dim_ctx.kdim >= 0,
                    dim_mask_in: sp.dim_mask,
                });
                sp.dim_mask = dm;
                sp.meas_mask = mm;
                sp.dist_mask = dsm;
                sp.need_bins = nb;
                sp.need_fact = nf;
                if (sp.bound_mask & 1u16) != 0
                    && sp.dim_bound[0].nspans > 1
                    && !mr.pb.is_per_fact
                    && mr.pb.key_dim >= 0
                {
                    sp.bound_mask |= 1u16 << (mr.pb.key_dim as u32);
                    sp.dim_bound[mr.pb.key_dim as usize].require_nonnull = true;
                }
                if !sift_pg_map_force_agg() && (mr.dim_ctx.has_mem_filter || sp.bound_mask != 0) {
                    let base_rows = or.nrows();
                    let mf = if mr.dim_ctx.has_mem_filter {
                        map_match_frac_impl(m, &mr.pb, or, err)
                    } else {
                        0.0
                    };
                    return_on_error!(err, Ok(()));
                    let row_elems = crate::map::contract::map_row_elems_rs(&*m, err);
                    return_on_error!(err, Ok(()));
                    sp.max_stored_work = elem_raw_budget(base_rows, mf, row_elems);
                    sp.cell_work = elem_cube_per_cell_masked(
                        cdr.ndims as usize,
                        &cdr.dim_kind,
                        sp.dim_mask | sp.bound_mask,
                        sp.dist_mask != 0,
                    ) * if sp.bound_mask != 0 {
                        SIFT_PREAGG_FILTERED_CELL_SHARE
                    } else {
                        1.0
                    };
                }
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
}
pub(crate) use crate::leaf::ops::{
    sift_pg_map_force_agg, sift_pg_map_list_len, sift_pg_map_veto_has_cost_exceeds,
};
