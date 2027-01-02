use super::*;
use crate::consts::{ASRC_DIM as SOA_ASRC_DIM, ASRC_MEAS as SOA_ASRC_MEAS};
use crate::preagg::cells::CellFold;
use crate::preagg::cells::{
    CCellsAggInfo, CSiftPreaggMeasI, CSiftPreaggMeasure, CSiftPreaggMeasureU, sift_f2e_pg_cells_agg_info,
    sift_f2e_pg_cells_line_acc, try_meas_acc_inner,
};
use crate::preagg::core::abi::CPartBind;
use crate::preagg::core::views::{PredSetView, PredView};
use crate::preagg::dist::sift_agg_preagg_month_pred_verdict;
use crate::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH, pag_floor_div,
};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::time::CSiftPreaggQual;
use crate::source::pred::{pred_in_i64_inner, sift_f2_str_pred_in};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::agg::{SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_F64, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::NUMERICOID;
use sift_f2_agg::preagg::core_bind::ASRC_ROWS as SOA_ASRC_ROWS;
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts, SVEC_DICT32, SVEC_STRVIEW, SVEC_UUID};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::consts::{
    SIFT_PM_HAS_NAN as SOA_PM_HAS_NAN, SIFT_PM_HAS_NINF as SOA_PM_HAS_NINF, SIFT_PM_HAS_PINF as SOA_PM_HAS_PINF,
};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::ZoneVerdict;
use sift_vec::{VEC_LEN, VEC_WORDS};
const SOA_ASRC_NONE: u32 = 8;
const SOA_PM_IS_NUM64: u32 = 1 << 3;
fn soa_cell_acc_rs(
    pb: &sift_abi::HostPreaggBlock,
    cd: &CSiftPreaggCubeDesc,
    soa: &CSiftPreaggSoaGran,
    aggs: &[CCellsAggInfo],
    r: usize,
    out: &mut [MaybeUninit<Acc>],
) -> bool {
    unsafe {
        let nm = opt_slice(soa.dim_null_mask, r + 1).get(r).copied().unwrap_or(0);
        let rc = opt_slice(soa.row_count, r + 1)[r];
        for (j, (info, slot)) in aggs.iter().zip(out).enumerate() {
            let dst = slot.write(Acc::default());
            match info.src {
                SOA_ASRC_ROWS => dst.n = rc as i64,
                SOA_ASRC_DIM => {
                    let d = info.idx as usize;
                    let dk = cd.dim_kind[d];
                    let kv = if is_dict_dim(dk) {
                        i64::from(opt_slice(soa.dim_u32[d], r + 1)[r])
                    } else {
                        opt_slice(soa.dim_i64[d], r + 1)[r]
                    };
                    let nonnull = if dk == SIFT_PDIM_NULLFLAG { kv != 0 } else { ((nm >> d) & 1) == 0 };
                    let ak = info.agg_kind;
                    dst.n = if nonnull { rc as i64 } else { 0 };
                    if ak == SAGG_BOOL_OR || ak == SAGG_BOOL_AND {
                        dst.v0 = u64::from(nonnull && kv != 0);
                    } else if nonnull && (ak == SAGG_MIN || ak == SAGG_MAX || ak == SAGG_SUM || ak == SAGG_AVG) {
                        let prod = i128::from(kv).wrapping_mul(i128::from(rc));
                        let pm = CSiftPreaggMeasure {
                            count_nonnull: rc,
                            flags: if info.arg_typid == NUMERICOID { SOA_PM_IS_NUM64 } else { 0 },
                            scale_or_special: info.arg_scale as u32,
                            u: CSiftPreaggMeasureU {
                                i: CSiftPreaggMeasI {
                                    sum_lo: prod as u64 as i64,
                                    sum_hi: (prod >> 64) as i64,
                                    min_i: kv,
                                    max_i: kv,
                                },
                            },
                        };
                        if !try_meas_acc_inner(info.agg_kind, info.arg_class == SAGG_C_F64, &pm, dst) {
                            return false;
                        }
                    }
                }
                SOA_ASRC_MEAS => {
                    let meas_ptr: *const CSiftPreaggMeasure = soa.meas[info.idx as usize].cast();
                    let pm = &opt_slice(meas_ptr, r + 1)[r];
                    if info.linear {
                        if !sift_f2e_pg_cells_line_acc(pb.as_ptr(), j as i32, pm, dst) {
                            return false;
                        }
                    } else {
                        let f_lost = (info.agg_kind == SAGG_SUM || info.agg_kind == SAGG_AVG)
                            && info.arg_class == SAGG_C_F64
                            && pm.count_nonnull > 0
                            && (pm.flags & (SOA_PM_HAS_NAN | SOA_PM_HAS_PINF | SOA_PM_HAS_NINF)) == 0
                            && !(pm.u.f.sum_hi.is_finite() && pm.u.f.sum_lo.is_finite());
                        if f_lost || !try_meas_acc_inner(info.agg_kind, info.arg_class == SAGG_C_F64, pm, dst) {
                            return false;
                        }
                    }
                }
                SOA_ASRC_NONE => {}
                _ => return false,
            }
        }
        true
    }
}
#[inline]
const fn soa_bit_tail(n: usize, w: usize) -> u64 {
    let rem = n - (w << 6);
    if rem >= 64 { u64::MAX } else { (1u64 << rem) - 1 }
}
fn soa_eval_int_pred_vec(
    vals: &[i64],
    p: PredView<'_>,
    mut ps: Option<PredSetView<'_>>,
    out_bits: &mut [u64; VEC_WORDS],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let chunk = vals.len();
        let nwords = chunk.div_ceil(64);
        out_bits[..nwords].fill(0);
        match p.op {
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT
            | SIFT_COL_CMP_GE => {
                let val0 = &*p.vals;
                let c = val0.v.i;
                for (j, &v) in vals.iter().enumerate() {
                    let hit = match p.op {
                        SIFT_COL_CMP_EQ => v == c,
                        SIFT_COL_CMP_NE => v != c,
                        SIFT_COL_CMP_LT => v < c,
                        SIFT_COL_CMP_LE => v <= c,
                        SIFT_COL_CMP_GT => v > c,
                        _ => v >= c,
                    };
                    if hit {
                        out_bits[j >> 6] |= 1u64 << (j & 63);
                    }
                }
            }
            SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN => {
                let want_in = p.op == SIFT_COL_CMP_IN;
                for (j, &v) in vals.iter().enumerate() {
                    if pred_in_i64_inner(ps.as_mut().map(PredSetView::reborrow), p, v)? == want_in {
                        out_bits[j >> 6] |= 1u64 << (j & 63);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}
fn soa_eval_dim_pred(
    cd: &CSiftPreaggCubeDesc,
    dicts: &[CSiftKeyDict],
    soa: &CSiftPreaggSoaGran,
    base: usize,
    chunk: usize,
    d: usize,
    p: PredView<'_>,
    mut ps: Option<PredSetView<'_>>,
    out_bits: &mut [u64; VEC_WORDS],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let kind = cd.dim_kind[d];
        let nwords = chunk.div_ceil(64);
        if kind == SIFT_PDIM_NULLFLAG {
            out_bits[..nwords].fill(0);
            if p.op == SIFT_COL_CMP_ISNULL || p.op == SIFT_COL_CMP_NOTNULL {
                let vals = crate::guard::opt_slice(soa.dim_i64[d].add(base), chunk);
                let want_zero = p.op == SIFT_COL_CMP_ISNULL;
                for (j, &v) in vals.iter().enumerate() {
                    if (v == 0) == want_zero {
                        out_bits[j >> 6] |= 1u64 << (j & 63);
                    }
                }
            }
            return Ok(());
        }
        let mut null_bits = [0u64; VEC_WORDS];
        if !soa.dim_null_mask.is_null() {
            let nm = sift_pg_base::guard::opt_slice(soa.dim_null_mask.add(base), chunk);
            for (j, &m) in nm.iter().enumerate() {
                if ((m >> d) & 1) != 0 {
                    null_bits[j >> 6] |= 1u64 << (j & 63);
                }
            }
        }
        if p.op == SIFT_COL_CMP_ISNULL {
            if soa.dim_null_mask.is_null() {
                out_bits[..nwords].fill(0);
            } else {
                out_bits[..nwords].copy_from_slice(&null_bits[..nwords]);
            }
            return Ok(());
        }
        if p.op == SIFT_COL_CMP_NOTNULL {
            if soa.dim_null_mask.is_null() {
                for (w, slot) in out_bits[..nwords].iter_mut().enumerate() {
                    *slot = soa_bit_tail(chunk, w);
                }
            } else {
                for w in 0..nwords {
                    out_bits[w] = (!null_bits[w]) & soa_bit_tail(chunk, w);
                }
            }
            return Ok(());
        }
        if kind == SIFT_PDIM_INT64 || (trunc_stride(kind) != 0 && !trunc_is_date(kind)) {
            let vals = sift_pg_base::guard::opt_slice(soa.dim_i64[d].add(base), chunk);
            soa_eval_int_pred_vec(vals, p, ps, out_bits)?;
        } else if trunc_is_date(kind) {
            let mut days = [0i64; VEC_LEN];
            let keys = crate::guard::opt_slice(soa.dim_i64[d].add(base), chunk);
            for (dst, &key) in days[..chunk].iter_mut().zip(keys.iter()) {
                *dst = if !ts_finite(key) {
                    if key < 0 { i64::from(i32::MIN) } else { i64::from(i32::MAX) }
                } else {
                    pag_floor_div(key, SIFT_DATEBIN_DAY)
                };
            }
            soa_eval_int_pred_vec(&days[..chunk], p, ps, out_bits)?;
        } else if kind == SIFT_PDIM_MONTH {
            out_bits[..nwords].fill(0);
            let keys = crate::guard::opt_slice(soa.dim_i64[d].add(base), chunk);
            for (j, &key) in keys.iter().enumerate() {
                if sift_agg_preagg_month_pred_verdict(p, key as i32) == ZoneVerdict::ZAll {
                    out_bits[j >> 6] |= 1u64 << (j & 63);
                }
            }
        } else if kind == SIFT_PDIM_DICT32 {
            out_bits[..nwords].fill(0);
            let dict = &dicts[d].d;
            let codes = opt_slice(soa.dim_u32[d].add(base), chunk);
            if !dict.off.is_null() && !dict.bytes.is_null() {
                let dict_off = opt_slice(dict.off, (dict.n as usize) + 1);
                if dict.n > 0 && dict.n <= 256 {
                    let mut lut = [0u8; 256];
                    for (c, slot) in lut.iter_mut().enumerate().take(dict.n as usize) {
                        let (off, end) = (dict_off[c], dict_off[c + 1]);
                        *slot = u8::from(sift_f2_str_pred_in(
                            ps.as_mut().map(PredSetView::reborrow),
                            Some(p),
                            opt_slice(dict.bytes.add(off as usize).cast(), (end - off) as usize),
                        )?);
                    }
                    for (j, &code) in codes.iter().enumerate() {
                        if code < dict.n && lut[code as usize] != 0 {
                            out_bits[j >> 6] |= 1u64 << (j & 63);
                        }
                    }
                } else {
                    for (j, &code) in codes.iter().enumerate() {
                        if !soa.dim_null_mask.is_null() && ((null_bits[j >> 6] >> (j & 63)) & 1) != 0 {
                            continue;
                        }
                        if code >= dict.n {
                            continue;
                        }
                        let cu = code as usize;
                        let (off, end) = (dict_off[cu], dict_off[cu + 1]);
                        if sift_f2_str_pred_in(
                            ps.as_mut().map(PredSetView::reborrow),
                            Some(p),
                            opt_slice(dict.bytes.add(off as usize).cast(), (end - off) as usize),
                        )? {
                            out_bits[j >> 6] |= 1u64 << (j & 63);
                        }
                    }
                }
            }
        } else {
            out_bits[..nwords].fill(0);
        }
        if !soa.dim_null_mask.is_null() {
            if p.op == SIFT_COL_CMP_NOTIN && p.nvals == 0 {
                for w in 0..nwords {
                    out_bits[w] |= null_bits[w];
                }
            } else {
                for w in 0..nwords {
                    out_bits[w] &= !null_bits[w];
                }
            }
        }
    };
    Ok(())
}
fn soa_eval_qual(
    fv: &CPartBind,
    cd: &CSiftPreaggCubeDesc,
    soa: &CSiftPreaggSoaGran,
    base: usize,
    chunk: usize,
    q: &CSiftPreaggQual,
    out_bits: &mut [u64; VEC_WORDS],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nwords = chunk.div_ceil(64);
        if q.kind == PQ_PRED {
            let lid = q.leaf_id as usize;
            let d = opt_slice(fv.qual_dim, lid + 1)[lid] as usize;
            soa_eval_dim_pred(cd, &fv.dict, soa, base, chunk, d, PredView::new(&q.pred), None, out_bits)?;
            return Ok(());
        }
        let kids = opt_slice(q.kids, q.nkids.max(0) as usize);
        if q.kind == PQ_AND {
            for (w, slot) in out_bits[..nwords].iter_mut().enumerate() {
                *slot = soa_bit_tail(chunk, w);
            }
            let mut tmp = [0u64; VEC_WORDS];
            for kid in kids {
                soa_eval_qual(fv, cd, soa, base, chunk, kid, &mut tmp)?;
                let mut any = 0u64;
                for w in 0..nwords {
                    out_bits[w] &= tmp[w];
                    any |= out_bits[w];
                }
                if any == 0 {
                    return Ok(());
                }
            }
            return Ok(());
        }
        out_bits[..nwords].fill(0);
        let mut tmp = [0u64; VEC_WORDS];
        for kid in kids {
            soa_eval_qual(fv, cd, soa, base, chunk, kid, &mut tmp)?;
            for w in 0..nwords {
                out_bits[w] |= tmp[w];
            }
        }
    };
    Ok(())
}
fn soa_eval_chunk_mask(
    fv: &CPartBind,
    cd: &CSiftPreaggCubeDesc,
    o: &GranuleOffer<'_>,
    soa: &CSiftPreaggSoaGran,
    base: usize,
    chunk: usize,
    has_preds: bool,
    mask: &mut [u64; VEC_WORDS],
) -> Result<u16, sift_host::SiftError> {
    Ok(unsafe {
        let nwords = chunk.div_ceil(64);
        mask[..nwords].fill(0);
        let rc = opt_slice(soa.row_count.add(base), chunk);
        let mut active = 0u32;
        for (j, &r) in rc.iter().enumerate() {
            if r != 0 {
                mask[j >> 6] |= 1u64 << (j & 63);
                active += 1;
            }
        }
        if !has_preds || active == 0 {
            return Ok(active as u16);
        }
        let mut pred_bits = [0u64; VEC_WORDS];
        let npreds = o.preds().len();
        let decided = o.decided();
        for (k, &d) in opt_slice(fv.pred_dim, npreds).iter().enumerate() {
            let dec = decided.get(k).copied().unwrap_or(false);
            if d < 0 || dec {
                continue;
            }
            let psk = o.pred_set(k).map(|s| PredSetView::new(s));
            soa_eval_dim_pred(
                cd,
                &fv.dict,
                soa,
                base,
                chunk,
                d as usize,
                PredView::new(&o.preds()[k]),
                psk,
                &mut pred_bits,
            )?;
            let mut any = 0u64;
            for w in 0..nwords {
                mask[w] &= pred_bits[w];
                any |= mask[w];
            }
            if any == 0 {
                return Ok(0);
            }
        }
        for q in fv.qualifiers() {
            soa_eval_qual(fv, cd, soa, base, chunk, q, &mut pred_bits)?;
            let mut any = 0u64;
            for w in 0..nwords {
                mask[w] &= pred_bits[w];
                any |= mask[w];
            }
            if any == 0 {
                return Ok(0);
            }
        }
        let mut cnt = 0u32;
        for &w in &mask[..nwords] {
            cnt += w.count_ones();
        }
        cnt as u16
    })
}
pub(crate) fn sift_agg_preagg_fold_soa(
    state: &sift_abi::handles::SiftAggPreagg,
    block: &sift_abi::HostPreaggBlock,
    fv: &CellFold<'_>,
    or: &GranuleOffer<'_>,
    soar: &CSiftPreaggSoaGran,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let pa = state.as_ptr().cast();
        let pb = block.as_ptr();
        let bind = &*pb.cast::<CPartBind>();
        let mut cells = ptr::null_mut();
        let mut fold_acc = ptr::null_mut();
        crate::preagg::cells::sift_f2e_pg_cells_ensure_fold_bufs(
            pa,
            VEC_LEN as u32,
            fv.naggs,
            &mut cells,
            &mut fold_acc,
        )?;
        let cdr = fv.cd;
        let naggs = fv.naggs.max(0) as usize;
        let nkeys = fv.key_dim.len();
        let has_preds = !or.preds().is_empty() || bind.nquals > 0;
        let mut sel = [0u32; VEC_LEN];
        let mut agg_info_buf = [CCellsAggInfo::default(); 64];
        let mut agg_info_vec: Vec<CCellsAggInfo> = Vec::new();
        let agg_infos: &[CCellsAggInfo] = if naggs <= 64 {
            for (j, slot) in agg_info_buf[..naggs].iter_mut().enumerate() {
                sift_f2e_pg_cells_agg_info(pa, pb, j as i32, slot);
            }
            &agg_info_buf[..naggs]
        } else {
            agg_info_vec.resize(naggs, CCellsAggInfo::default());
            for (j, slot) in agg_info_vec.iter_mut().enumerate() {
                sift_f2e_pg_cells_agg_info(pa, pb, j as i32, slot);
            }
            &agg_info_vec
        };
        let total = soar.ncells as usize;
        for base in (0..total).step_by(VEC_LEN) {
            let chunk = (total - base).min(VEC_LEN);
            sift_pg_base::pg::error::pg_try(|eb| sift_host_check_interrupts(eb))?;
            let mut mask = [0u64; VEC_WORDS];
            let nout_u16 = soa_eval_chunk_mask(bind, cdr, or, soar, base, chunk, has_preds, &mut mask)?;
            if nout_u16 == 0 {
                continue;
            }
            let nwords = chunk.div_ceil(64);
            let mut nout = 0usize;
            let acc = opt_slice_mut(fold_acc.cast::<MaybeUninit<Acc>>(), chunk * naggs);
            for (w, &orig) in mask[..nwords].iter().enumerate() {
                let mut bits = orig;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let r = base + (w << 6) + bit;
                    if !soa_cell_acc_rs(&*pb, cdr, soar, agg_infos, r, &mut acc[nout * naggs..][..naggs]) {
                        return Ok(false);
                    }
                    sel[nout] = r as u32;
                    nout += 1;
                }
            }
            if nout == 0 {
                continue;
            }
            let all_pass = nout == chunk;
            let mut used_dict32 = false;
            let (dims, types, scales, data) = (fv.key_dim, fv.key_type, fv.key_scale, opt_slice(fv.kb_data, nkeys));
            let vectors = opt_slice_mut(fv.kb_vec.cast::<MaybeUninit<CSiftVec>>(), nkeys);
            let pointers = opt_slice_mut(fv.kb_vp.cast::<MaybeUninit<*mut CSiftVec>>(), nkeys);
            let validity = opt_slice_mut(fv.kb_valid.cast::<MaybeUninit<[u64; VEC_WORDS]>>(), nkeys);
            let null_flags = opt_slice_mut(fv.kb_any_null.cast::<MaybeUninit<bool>>(), nkeys);
            let nulls = opt_slice(soar.dim_null_mask, total);

            for (i, &d) in dims.iter().enumerate() {
                let valid = validity[i].write([0; VEC_WORDS]);
                let any_null = null_flags[i].write(false);
                let ktype = types[i];
                let kscale = scales[i] as i16;
                let kdata = data[i];
                let dict_ptr = if d >= 0 && ktype == SVEC_DICT32 {
                    ptr::from_ref(&fv.dict[d as usize].d).cast()
                } else {
                    ptr::null()
                };
                let vec_i = vectors[i].write(CSiftVec::from_parts(CSiftVecParts {
                    data: kdata.cast(),
                    valid: ptr::null_mut(),
                    sel: ptr::null_mut(),
                    len: nout as u16,
                    all_valid: false,
                    dense: true,
                    r#type: ktype,
                    scale: kscale,
                    dict: dict_ptr,
                    nan: ptr::null(),
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                })?);
                pointers[i].write(vec_i);
                if d < 0 {
                    continue;
                }
                let du = d as usize;
                let selected = sel[..nout].iter().enumerate().map(|(m, &row)| {
                    let r = row as usize;
                    let is_null = !nulls.is_empty() && (nulls[r] >> du) & 1 != 0;
                    if is_null {
                        *any_null = true;
                    } else {
                        valid[m >> 6] |= 1u64 << (m & 63);
                    }
                    (m, (!is_null).then_some(r))
                });
                if ktype == SVEC_DICT32 {
                    used_dict32 = true;
                    let dict = &fv.dict[du].d;
                    let dim_u32 = opt_slice(soar.dim_u32[du], total);
                    if all_pass && soar.dim_null_mask.is_null() && dict.n > 0 {
                        if dim_u32[base..base + nout].iter().all(|&c| c < dict.n) {
                            *vec_i = CSiftVec::from_parts(CSiftVecParts {
                                data: soar.dim_u32[du].add(base).cast(),
                                all_valid: true,
                                valid: ptr::null_mut(),
                                ..vec_i.parts()
                            })?;
                            continue;
                        }
                    }
                    let dst = opt_slice_mut(kdata.cast::<MaybeUninit<u32>>(), nout);
                    for (m, row) in selected {
                        dst[m].write(row.map_or(dict.n, |r| dim_u32[r]));
                    }
                } else if ktype == SVEC_UUID || ktype == SVEC_STRVIEW {
                    let dict = &fv.dict[du].d;
                    let dim_u32 = opt_slice(soar.dim_u32[du], total);
                    for (m, row) in selected {
                        if let Some(r) = row {
                            crate::preagg::cells::put_image(vec_i, dict, dim_u32[r], m)?;
                        }
                    }
                } else {
                    if all_pass && soar.dim_null_mask.is_null() && fv.bin_out[i].is_null() {
                        *vec_i = CSiftVec::from_parts(CSiftVecParts {
                            data: soar.dim_i64[du].add(base).cast(),
                            all_valid: true,
                            valid: ptr::null_mut(),
                            ..vec_i.parts()
                        })?;
                        continue;
                    }
                    let dim_i64 = opt_slice(soar.dim_i64[du], total);
                    let dst = opt_slice_mut(kdata.cast::<MaybeUninit<i64>>(), nout);
                    for (m, row) in selected {
                        if let Some(r) = row {
                            dst[m].write(dim_i64[r]);
                        }
                    }
                }
                *vec_i = CSiftVec::from_parts(CSiftVecParts {
                    all_valid: !*any_null,
                    valid: if *any_null { valid.as_mut_ptr() } else { ptr::null_mut() },
                    ..vec_i.parts()
                })?;
            }
            for i in 0..nkeys {
                if dims[i] >= 0 && !fv.bin_out[i].is_null() {
                    crate::preagg::cells::sift_f2e_pg_cells_kb_bin_key(pa, pb, i as i32, fv.kb_vec.add(i))?;
                }
            }
            if used_dict32 {
                let mut stat = sift_pg_f2_storage::storage::leaf::primitives::SiftPreaggStatAdd::new(1);
                sift_pg_base::pg::error::pg_try(|eb| stat.call(eb))?;
            }
            crate::leaf::ops::sift_f2e_pg_group_update_cells_prov(
                fv.group,
                nout as u16,
                fv.kb_vp,
                ptr::null(),
                fold_acc,
                0,
                bind.agg_cell_mode,
            )?;
        }
        Ok(true)
    }
}
