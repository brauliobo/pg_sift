use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::{ptr, slice};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::preagg::dist::sift_agg_preagg_month_pred_verdict;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_MONTH, pag_floor_div,
};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::time::CSiftPreaggQual;
use crate::source::pred::{CSiftPredSet, sift_f2_in_i64, sift_f2_str_pred_in};
use sift_pg_agg_exec::{
    CSiftGranuleDict, CSiftStrView, CSiftStrViewTail, CSiftVec, SVEC_DICT32, SVEC_STRVIEW,
    SVEC_UUID,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, ZoneVerdict};

use super::*;
use crate::preagg::cells::{
    CCellsAggInfo, CSiftPreaggMeasI, CSiftPreaggMeasure, CSiftPreaggMeasureU,
    sift_agg_preagg_try_meas_acc, sift_f2e_pg_cells_agg_info, sift_f2e_pg_cells_line_acc,
};
use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_F64, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use sift_abi::pg::NUMERICOID;

const SOA_ASRC_ROWS: u32 = 0;
const SOA_ASRC_MEAS: u32 = 1;
const SOA_ASRC_DIM: u32 = 2;
const SOA_ASRC_NONE: u32 = 8;
const SOA_PM_HAS_NAN: u32 = 1 << 0;
const SOA_PM_HAS_PINF: u32 = 1 << 1;
const SOA_PM_HAS_NINF: u32 = 1 << 2;
const SOA_PM_IS_NUM64: u32 = 1 << 3;

unsafe fn soa_cell_acc_rs(
    pb: *const sift_abi::HostPreaggBlock,
    cd: &CSiftPreaggCubeDesc,
    soa: &CSiftPreaggSoaGran,
    aggs: &[CCellsAggInfo],
    r: usize,
    out: &mut [MaybeUninit<CAggAcc>],
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nm = if !soa.dim_null_mask.is_null() {
            *soa.dim_null_mask.add(r)
        } else {
            0
        };
        let rc = *soa.row_count.add(r);
        for (j, (info, slot)) in aggs.iter().zip(out).enumerate() {
            let dst = slot.write(CAggAcc::default());
            match info.src {
                SOA_ASRC_ROWS => dst.n = rc as i64,
                SOA_ASRC_DIM => {
                    let d = info.idx as usize;
                    let dk = cd.dim_kind[d];
                    let kv = if is_dict_dim(dk) {
                        i64::from(*soa.dim_u32[d].add(r))
                    } else {
                        *soa.dim_i64[d].add(r)
                    };
                    let nonnull = if dk == SIFT_PDIM_NULLFLAG {
                        kv != 0
                    } else {
                        ((nm >> d) & 1) == 0
                    };
                    let ak = info.agg_kind;
                    dst.n = if nonnull { rc as i64 } else { 0 };
                    if ak == SAGG_BOOL_OR || ak == SAGG_BOOL_AND {
                        dst.v0 = u64::from(nonnull && kv != 0);
                    } else if nonnull
                        && (ak == SAGG_MIN || ak == SAGG_MAX || ak == SAGG_SUM || ak == SAGG_AVG)
                    {
                        let prod = i128::from(kv).wrapping_mul(i128::from(rc));
                        let pm = CSiftPreaggMeasure {
                            count_nonnull: rc,
                            flags: if info.arg_typid == NUMERICOID {
                                SOA_PM_IS_NUM64
                            } else {
                                0
                            },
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
                        if !sift_agg_preagg_try_meas_acc(info.agg_call, &pm, dst) {
                            return false;
                        }
                    }
                }
                SOA_ASRC_MEAS => {
                    let pm = &*soa.meas[info.idx as usize]
                        .cast::<CSiftPreaggMeasure>()
                        .add(r);
                    if info.linear {
                        if !sift_f2e_pg_cells_line_acc(pb, j as c_int, pm, dst) {
                            return false;
                        }
                    } else {
                        let f_lost = (info.agg_kind == SAGG_SUM || info.agg_kind == SAGG_AVG)
                            && info.arg_class == SAGG_C_F64
                            && pm.count_nonnull > 0
                            && (pm.flags & (SOA_PM_HAS_NAN | SOA_PM_HAS_PINF | SOA_PM_HAS_NINF))
                                == 0
                            && !(pm.u.f.sum_hi.is_finite() && pm.u.f.sum_lo.is_finite());
                        if f_lost || !sift_agg_preagg_try_meas_acc(info.agg_call, pm, dst) {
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
    if rem >= 64 {
        u64::MAX
    } else {
        (1u64 << rem) - 1
    }
}

unsafe fn soa_eval_int_pred_vec(
    vals: &[i64],
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    out_bits: &mut [u64; VEC_WORDS],
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let chunk = vals.len();
        let nwords = chunk.div_ceil(64);
        out_bits[..nwords].fill(0);
        let pr = &*p;
        match pr.op {
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE
            | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE => {
                let c = (*pr.vals).v.i;
                for (j, &v) in vals.iter().enumerate() {
                    let hit = match pr.op {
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
                let want_in = pr.op == SIFT_COL_CMP_IN;
                for (j, &v) in vals.iter().enumerate() {
                    if sift_f2_in_i64(ps, p, v) == want_in {
                        out_bits[j >> 6] |= 1u64 << (j & 63);
                    }
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn soa_eval_dim_pred(
    cd: &CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    soa: &CSiftPreaggSoaGran,
    base: usize,
    chunk: usize,
    d: usize,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    out_bits: &mut [u64; VEC_WORDS],
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let kind = cd.dim_kind[d];
        let nwords = chunk.div_ceil(64);
        let pr = &*p;

        if kind == SIFT_PDIM_NULLFLAG {
            out_bits[..nwords].fill(0);
            if pr.op == SIFT_COL_CMP_ISNULL || pr.op == SIFT_COL_CMP_NOTNULL {
                let vals = slice::from_raw_parts(soa.dim_i64[d].add(base), chunk);
                let want_zero = pr.op == SIFT_COL_CMP_ISNULL;
                for (j, &v) in vals.iter().enumerate() {
                    if (v == 0) == want_zero {
                        out_bits[j >> 6] |= 1u64 << (j & 63);
                    }
                }
            }
            return;
        }

        let mut null_bits = [0u64; VEC_WORDS];
        if !soa.dim_null_mask.is_null() {
            let nm = slice::from_raw_parts(soa.dim_null_mask.add(base), chunk);
            for (j, &m) in nm.iter().enumerate() {
                if ((m >> d) & 1) != 0 {
                    null_bits[j >> 6] |= 1u64 << (j & 63);
                }
            }
        }

        if pr.op == SIFT_COL_CMP_ISNULL {
            if soa.dim_null_mask.is_null() {
                out_bits[..nwords].fill(0);
            } else {
                out_bits[..nwords].copy_from_slice(&null_bits[..nwords]);
            }
            return;
        }
        if pr.op == SIFT_COL_CMP_NOTNULL {
            if soa.dim_null_mask.is_null() {
                for (w, slot) in out_bits[..nwords].iter_mut().enumerate() {
                    *slot = soa_bit_tail(chunk, w);
                }
            } else {
                for w in 0..nwords {
                    out_bits[w] = (!null_bits[w]) & soa_bit_tail(chunk, w);
                }
            }
            return;
        }

        if kind == SIFT_PDIM_INT64 || (trunc_stride(kind) != 0 && !trunc_is_date(kind)) {
            let vals = slice::from_raw_parts(soa.dim_i64[d].add(base), chunk);
            soa_eval_int_pred_vec(vals, p, ps, out_bits);
        } else if trunc_is_date(kind) {
            let mut days = [0i64; VEC_LEN];
            let keys = slice::from_raw_parts(soa.dim_i64[d].add(base), chunk);
            for (dst, &key) in days[..chunk].iter_mut().zip(keys.iter()) {
                *dst = if !ts_finite(key) {
                    if key < 0 {
                        i64::from(i32::MIN)
                    } else {
                        i64::from(i32::MAX)
                    }
                } else {
                    pag_floor_div(key, SIFT_DATEBIN_DAY)
                };
            }
            soa_eval_int_pred_vec(&days[..chunk], p, ps, out_bits);
        } else if kind == SIFT_PDIM_MONTH {
            out_bits[..nwords].fill(0);
            let keys = slice::from_raw_parts(soa.dim_i64[d].add(base), chunk);
            for (j, &key) in keys.iter().enumerate() {
                if sift_agg_preagg_month_pred_verdict(p, key as i32) == ZoneVerdict::ZAll {
                    out_bits[j >> 6] |= 1u64 << (j & 63);
                }
            }
        } else if kind == SIFT_PDIM_DICT32 && !dicts.is_null() {
            out_bits[..nwords].fill(0);
            let dict = &(*dicts.add(d)).d;
            let codes = slice::from_raw_parts(soa.dim_u32[d].add(base), chunk);
            if dict.n > 0 && dict.n <= 256 && !dict.off.is_null() && !dict.bytes.is_null() {
                let mut lut = [0u8; 256];
                for (c, slot) in lut.iter_mut().enumerate().take(dict.n as usize) {
                    let off = *dict.off.add(c);
                    let end = *dict.off.add(c + 1);
                    *slot = u8::from(sift_f2_str_pred_in(
                        ps,
                        p,
                        dict.bytes.add(off as usize),
                        end - off,
                    ));
                }
                for (j, &code) in codes.iter().enumerate() {
                    if code < dict.n && lut[code as usize] != 0 {
                        out_bits[j >> 6] |= 1u64 << (j & 63);
                    }
                }
            } else if !dict.off.is_null() && !dict.bytes.is_null() {
                for (j, &code) in codes.iter().enumerate() {
                    if !soa.dim_null_mask.is_null() && ((null_bits[j >> 6] >> (j & 63)) & 1) != 0 {
                        continue;
                    }
                    if code >= dict.n {
                        continue;
                    }
                    let cu = code as usize;
                    let off = *dict.off.add(cu);
                    let end = *dict.off.add(cu + 1);
                    if sift_f2_str_pred_in(ps, p, dict.bytes.add(off as usize), end - off) {
                        out_bits[j >> 6] |= 1u64 << (j & 63);
                    }
                }
            }
        } else {
            out_bits[..nwords].fill(0);
        }

        if !soa.dim_null_mask.is_null() {
            if pr.op == SIFT_COL_CMP_NOTIN && pr.nvals == 0 {
                for w in 0..nwords {
                    out_bits[w] |= null_bits[w];
                }
            } else {
                for w in 0..nwords {
                    out_bits[w] &= !null_bits[w];
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn soa_eval_qual(
    fv: &CSoaFoldView,
    cd: &CSiftPreaggCubeDesc,
    soa: &CSiftPreaggSoaGran,
    base: usize,
    chunk: usize,
    q: &CSiftPreaggQual,
    out_bits: &mut [u64; VEC_WORDS],
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nwords = chunk.div_ceil(64);
        if q.kind == PQ_PRED {
            let d = (*fv.qual_dim.add(q.leaf_id as usize)) as usize;

            soa_eval_dim_pred(
                cd,
                fv.dict,
                soa,
                base,
                chunk,
                d,
                &q.pred,
                ptr::null_mut(),
                out_bits,
            );

            return;
        }
        if q.kind == PQ_AND {
            for (w, slot) in out_bits[..nwords].iter_mut().enumerate() {
                *slot = soa_bit_tail(chunk, w);
            }
            let mut tmp = [0u64; VEC_WORDS];
            for i in 0..q.nkids.max(0) as usize {
                soa_eval_qual(fv, cd, soa, base, chunk, &*q.kids.add(i), &mut tmp);
                let mut any = 0u64;
                for w in 0..nwords {
                    out_bits[w] &= tmp[w];
                    any |= out_bits[w];
                }
                if any == 0 {
                    return;
                }
            }
            return;
        }
        out_bits[..nwords].fill(0);
        let mut tmp = [0u64; VEC_WORDS];
        for i in 0..q.nkids.max(0) as usize {
            soa_eval_qual(fv, cd, soa, base, chunk, &*q.kids.add(i), &mut tmp);
            for w in 0..nwords {
                out_bits[w] |= tmp[w];
            }
        }
    }
}

fn soa_eval_chunk_mask(
    fv: &CSoaFoldView,
    cd: &CSiftPreaggCubeDesc,
    o: &CSiftF2GranOffer,
    soa: &CSiftPreaggSoaGran,
    base: usize,
    chunk: usize,
    has_preds: bool,
    mask: &mut [u64; VEC_WORDS],
) -> u16 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nwords = chunk.div_ceil(64);
        mask[..nwords].fill(0);
        let rc = slice::from_raw_parts(soa.row_count.add(base), chunk);
        let mut active = 0u32;
        for (j, &r) in rc.iter().enumerate() {
            if r != 0 {
                mask[j >> 6] |= 1u64 << (j & 63);
                active += 1;
            }
        }
        if !has_preds || active == 0 {
            return active as u16;
        }

        let mut pred_bits = [0u64; VEC_WORDS];
        for (k, &d) in opt_slice(fv.pred_dim, o.npreds.max(0) as usize)
            .iter()
            .enumerate()
        {
            let dec = if o.decided.is_null() {
                false
            } else {
                *o.decided.add(k)
            };
            if d < 0 || dec {
                continue;
            }
            let psk = crate::preagg::source_preds::offer_pred_set(o, k);

            soa_eval_dim_pred(
                cd,
                fv.dict,
                soa,
                base,
                chunk,
                d as usize,
                o.preds.add(k),
                psk,
                &mut pred_bits,
            );

            let mut any = 0u64;
            for w in 0..nwords {
                mask[w] &= pred_bits[w];
                any |= mask[w];
            }
            if any == 0 {
                return 0;
            }
        }

        for k in 0..fv.nquals.max(0) as usize {
            soa_eval_qual(fv, cd, soa, base, chunk, &*fv.quals.add(k), &mut pred_bits);
            let mut any = 0u64;
            for w in 0..nwords {
                mask[w] &= pred_bits[w];
                any |= mask[w];
            }
            if any == 0 {
                return 0;
            }
        }

        let mut cnt = 0u32;
        for &w in &mask[..nwords] {
            cnt += w.count_ones();
        }
        cnt as u16
    }
}

#[inline]
fn soa_put_image(v: &CSiftVec, dict: &CSiftGranuleDict, raw_code: u32, row: usize) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if raw_code >= dict.n || dict.off.is_null() || dict.bytes.is_null() {
            return;
        }
        let cu = raw_code as usize;
        let off = *dict.off.add(cu);
        let (end, img) = (*dict.off.add(cu + 1), dict.bytes.add(off as usize));
        if v.r#type == SVEC_UUID {
            let bytes = slice::from_raw_parts(img.cast::<u8>(), 16);
            let hi = u64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            let lo = u64::from_be_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ]);
            *v.data.cast::<[u64; 2]>().add(row) = [hi, lo];
        } else {
            let len = end - off;
            let mut sv = CSiftStrView {
                len,
                prefix: [0; 4],
                u: CSiftStrViewTail { offset: 0 },
            };
            if len > 0 {
                if (len as usize) <= 12 {
                    ptr::copy_nonoverlapping(
                        img.cast::<u8>(),
                        ptr::addr_of_mut!(sv.prefix).cast::<u8>(),
                        len as usize,
                    );
                } else {
                    ptr::copy_nonoverlapping(img.cast::<u8>(), sv.prefix.as_mut_ptr(), 4);
                    sv.u = CSiftStrViewTail { ptr: img };
                }
            }
            *v.data.cast::<CSiftStrView>().add(row) = sv;
        }
    }
}

/// Vectorized SoA cell folding with zero-copy `SVEC_DICT32` key vectors
/// (`sift_agg_preagg_fold_soa`).
///
/// # Safety
/// `pa`, `pb`, `o`, and `soa` must be valid pointers.
pub unsafe fn sift_agg_preagg_fold_soa(
    pa: *mut c_void,
    pb: *const sift_abi::HostPreaggBlock,
    o: *const CSiftF2GranOffer,
    soa: *const CSiftPreaggSoaGran,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if pa.is_null() || pb.is_null() || o.is_null() || soa.is_null() {
            return false;
        }
        let (soar, or) = (&*soa, &*o);
        if soar.ncells == 0 {
            return true;
        }

        let mut fv = CSoaFoldView {
            cd: ptr::null(),
            naggs: 0,
            nkeys: 0,
            nquals: 0,
            quals: ptr::null(),
            pred_dim: ptr::null(),
            qual_dim: ptr::null(),
            key_dim: ptr::null(),
            key_scale: ptr::null(),
            key_type: ptr::null(),
            dict: ptr::null(),
            fold_acc: ptr::null_mut(),
            kb_data: ptr::null(),
            kb_vec: ptr::null_mut(),
            kb_vp: ptr::null_mut(),
            kb_valid: ptr::null_mut(),
            kb_any_null: ptr::null_mut(),
            has_bin_out: ptr::null(),
        };
        if !sift_f2e_pg_soa_fold_prepare(pa, pb, &mut fv, SiftErrBuf::uninit_header().as_mut_ptr())
        {
            return false;
        }
        let cdr = &*fv.cd;
        let naggs = fv.naggs.max(0) as usize;
        let nkeys = fv.nkeys.max(0) as usize;
        let has_preds = or.npreds > 0 || fv.nquals > 0;
        let mut sel = [0u32; VEC_LEN];
        let mut agg_info_buf = [CCellsAggInfo::default(); 64];
        let mut agg_info_vec: Vec<CCellsAggInfo> = Vec::new();
        let agg_infos: &[CCellsAggInfo] = if naggs <= 64 {
            for (j, slot) in agg_info_buf[..naggs].iter_mut().enumerate() {
                sift_f2e_pg_cells_agg_info(pa, pb, j as c_int, slot);
            }
            &agg_info_buf[..naggs]
        } else {
            agg_info_vec.resize(naggs, CCellsAggInfo::default());
            for (j, slot) in agg_info_vec.iter_mut().enumerate() {
                sift_f2e_pg_cells_agg_info(pa, pb, j as c_int, slot);
            }
            &agg_info_vec
        };

        let mut base = 0usize;
        let total = soar.ncells as usize;
        while base < total {
            let chunk = (total - base).min(VEC_LEN);
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            if !sift_host_check_interrupts(&mut eb).is_ok() {
                return false;
            }
            let mut mask = [0u64; VEC_WORDS];
            let nout_u16 =
                soa_eval_chunk_mask(&fv, cdr, or, soar, base, chunk, has_preds, &mut mask);
            if nout_u16 == 0 {
                base += VEC_LEN;
                continue;
            }
            let nwords = chunk.div_ceil(64);
            let mut nout = 0usize;
            let acc = opt_slice_mut(fv.fold_acc.cast::<MaybeUninit<CAggAcc>>(), chunk * naggs);
            for (w, &orig) in mask[..nwords].iter().enumerate() {
                let mut bits = orig;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let r = base + (w << 6) + bit;
                    if !soa_cell_acc_rs(
                        pb,
                        cdr,
                        soar,
                        agg_infos,
                        r,
                        &mut acc[nout * naggs..][..naggs],
                    ) {
                        return false;
                    }
                    sel[nout] = r as u32;
                    nout += 1;
                }
            }
            if nout == 0 {
                base += VEC_LEN;
                continue;
            }
            let all_pass = nout == chunk;
            let mut used_dict32 = false;

            let (dims, types, scales, data) = (
                opt_slice(fv.key_dim, nkeys),
                opt_slice(fv.key_type, nkeys),
                opt_slice(fv.key_scale, nkeys),
                opt_slice(fv.kb_data, nkeys),
            );
            let vectors = opt_slice_mut(fv.kb_vec.cast::<MaybeUninit<CSiftVec>>(), nkeys);
            let pointers = opt_slice_mut(fv.kb_vp.cast::<MaybeUninit<*mut CSiftVec>>(), nkeys);
            let validity =
                opt_slice_mut(fv.kb_valid.cast::<MaybeUninit<[u64; VEC_WORDS]>>(), nkeys);
            let null_flags = opt_slice_mut(fv.kb_any_null.cast::<MaybeUninit<bool>>(), nkeys);
            let nulls = opt_slice(soar.dim_null_mask, total);
            for (i, &d) in dims.iter().enumerate() {
                let valid = validity[i].write([0; VEC_WORDS]);
                let any_null = null_flags[i].write(false);
                let ktype = types[i];
                let kscale = scales[i] as i16;
                let kdata = data[i];
                let dict_ptr = if d >= 0 && ktype == SVEC_DICT32 {
                    { &raw const (*fv.dict.add(d as usize)).d }.cast::<c_void>()
                } else {
                    ptr::null()
                };
                let vec_i = vectors[i].write(CSiftVec {
                    data: kdata,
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
                });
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
                    let dict = &(*fv.dict.add(du)).d;
                    if all_pass && soar.dim_null_mask.is_null() && dict.n > 0 {
                        let src_codes = slice::from_raw_parts(soar.dim_u32[du].add(base), nout);
                        if src_codes.iter().all(|&c| c < dict.n) {
                            vec_i.data = soar.dim_u32[du].add(base).cast::<c_void>();
                            vec_i.all_valid = true;
                            vec_i.valid = ptr::null_mut();
                            continue;
                        }
                    }
                    let dst = opt_slice_mut(kdata.cast::<MaybeUninit<u32>>(), nout);
                    for (m, row) in selected {
                        dst[m].write(row.map_or(dict.n, |r| *soar.dim_u32[du].add(r)));
                    }
                } else if ktype == SVEC_UUID || ktype == SVEC_STRVIEW {
                    let dict = &(*fv.dict.add(du)).d;
                    for (m, row) in selected {
                        if let Some(r) = row {
                            soa_put_image(vec_i, dict, *soar.dim_u32[du].add(r), m);
                        }
                    }
                } else {
                    let has_bin = *fv.has_bin_out.add(i);
                    if all_pass && soar.dim_null_mask.is_null() && !has_bin {
                        vec_i.data = soar.dim_i64[du].add(base).cast::<c_void>();
                        vec_i.all_valid = true;
                        vec_i.valid = ptr::null_mut();
                        continue;
                    }
                    let dst = opt_slice_mut(kdata.cast::<MaybeUninit<i64>>(), nout);
                    for (m, row) in selected {
                        if let Some(r) = row {
                            dst[m].write(*soar.dim_i64[du].add(r));
                        }
                    }
                }
                vec_i.all_valid = !*any_null;
                vec_i.valid = if *any_null {
                    valid.as_mut_ptr()
                } else {
                    ptr::null_mut()
                };
            }

            sift_f2e_pg_soa_finish_batch(
                pa,
                pb,
                fv.cd,
                fv.fold_acc,
                nout as u16,
                used_dict32,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            );

            base += VEC_LEN;
        }
        true
    }
}
