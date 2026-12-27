//! Dictionary code-range binary search and SIMD leading-key filter for `topn/rows.c`.

use crate::leaf::sift_r3_rows_text_worst_bytes;
use core::ptr;

use sift_vec::VEC_WORDS;

use crate::abi::vec::CSiftGranuleDict;
use crate::abi::vec::{CSiftBatchSel, SVEC_F64, SVEC_I32, SVEC_I64};
use crate::consts::{FLOAT4OID, INT2OID};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::externs::sift_colk;

use crate::common::aggk;
use crate::topn::rows::{
    CSiftAggRows, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SIFT_COLW_32, bound_value, one_key,
    rows_worst, sift_r3_rows_datum_f4_wide,
};

unsafe fn dict_search(d: &CSiftGranuleDict, p: *const u8, len: u32, strict: bool) -> u32 {
    let mut lo = 0u32;
    let mut hi = d.n;
    // SAFETY: binary searches sorted byte-ordered granule dictionary.
    unsafe {
        let needle = core::slice::from_raw_parts(p, len as usize);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let s_off = *d.off.add(mid as usize) as usize;
            let e_off = *d.off.add(mid as usize + 1) as usize;
            let elen = (e_off - s_off) as u32;
            let entry = core::slice::from_raw_parts(d.bytes.add(s_off).cast::<u8>(), elen as usize);
            let m = elen.min(len) as usize;
            let cmp = entry[..m].cmp(&needle[..m]);
            let before = match cmp {
                core::cmp::Ordering::Less => true,
                core::cmp::Ordering::Greater => false,
                core::cmp::Ordering::Equal => {
                    if strict {
                        elen <= len
                    } else {
                        elen < len
                    }
                }
            };
            if before {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
    }
    lo
}

pub unsafe fn code_range(
    r: &CSiftAggRows,
    k0: &CSiftVec,
    err: *mut sift_abi::SiftErrBuf,
) -> Result<(u32, u32), sift_abi::SiftStatus> {
    let mut worst = 0u64;
    let mut worst_null = false;
    // SAFETY: queries worst string and binary searches `k0->dict`.
    unsafe {
        if !rows_worst(r, 0, &mut worst, &mut worst_null) || worst_null {
            return Ok((0, u32::MAX));
        }
        let mut p = ptr::null();
        let mut len = 0u32;
        let st = sift_r3_rows_text_worst_bytes(worst, &mut p, &mut len, err);
        if !st.is_ok() {
            return Err(st);
        }
        let d = &*k0.dict.cast::<CSiftGranuleDict>();
        let single = one_key(&*r.spec);
        Ok(if r.desc {
            (dict_search(d, p, len, single), u32::MAX)
        } else {
            let hi = dict_search(d, p, len, !single);
            if hi == 0 { (1, 0) } else { (0, hi - 1) }
        })
    }
}

pub unsafe fn simd_filter_key0(
    r: &mut CSiftAggRows,
    bs: &CSiftBatchSel,
    k0: &CSiftVec,
    coded: bool,
    lo: u32,
    hi: u32,
    cand: &mut [u64; VEC_WORDS],
) -> bool {
    if r.run.is_null() || bs.n_raw == 0 {
        return false;
    }
    let words = usize::from(bs.n_raw).div_ceil(64);
    let mut keep = [0u64; VEC_WORDS];
    // SAFETY: invokes SIMD range/compare kernels on `k0->data`.
    unsafe {
        if coded {
            if lo == 0 && hi == u32::MAX {
                return false;
            }
            if lo <= hi {
                ((*sift_colk).range[SIFT_COLW_32])(
                    k0.data,
                    u32::from(bs.n_raw),
                    u64::from(lo),
                    u64::from(hi - lo),
                    keep.as_mut_ptr(),
                );
            }
            for w in 0..words {
                let valid_w = if !k0.valid.is_null() {
                    *k0.valid.add(w)
                } else {
                    u64::MAX
                };
                let dropped = bs.mask[w] & valid_w & !keep[w];
                if dropped != 0 {
                    let n = u64::from(dropped.count_ones());
                    r.coded_out += n;
                    r.simd_pruned += n;
                }
                cand[w] = bs.mask[w] & !dropped;
            }
            return true;
        }
        if !r.simd_key0 || !matches!(k0.r#type, SVEC_I32 | SVEC_I64 | SVEC_F64) {
            return false;
        }
        let mut worst = 0u64;
        let mut worst_null = false;
        if !rows_worst(r, 0, &mut worst, &mut worst_null) {
            return false;
        }
        let spec = &*r.spec;
        let strict = one_key(spec);
        let tk0 = spec.topk_item[0];
        let nf = tk0.nulls_first;
        let typid = r.base_typid[tk0.pos as usize];
        if worst_null {
            for (w, cand_w) in cand.iter_mut().enumerate().take(words) {
                let valid_w = if !k0.valid.is_null() {
                    *k0.valid.add(w)
                } else {
                    u64::MAX
                };
                let km = if nf {
                    if strict { 0 } else { !valid_w }
                } else if strict {
                    valid_w
                } else {
                    u64::MAX
                };
                let dropped = bs.mask[w] & !km;
                if dropped != 0 {
                    r.simd_pruned += u64::from(dropped.count_ones());
                }
                *cand_w = bs.mask[w] & km;
            }
            return true;
        }
        let op = if r.desc {
            if strict { SCMP_GT } else { SCMP_GE }
        } else if strict {
            SCMP_LT
        } else {
            SCMP_LE
        };
        let ak = aggk();
        if k0.r#type == SVEC_I32 {
            let c = if typid == INT2OID {
                i32::from(worst as i16)
            } else {
                worst as i32
            };
            (ak.cmp_i32)(keep.as_mut_ptr(), k0.data.cast(), bs.n_raw, op as u32, c);
        } else if k0.r#type == SVEC_I64 {
            (ak.cmp_i64)(
                keep.as_mut_ptr(),
                k0.data.cast(),
                bs.n_raw,
                op as u32,
                bound_value(typid, worst),
            );
        } else {
            let c = if typid == FLOAT4OID {
                sift_r3_rows_datum_f4_wide(worst)
            } else {
                f64::from_bits(worst)
            };
            (ak.cmp_f64)(keep.as_mut_ptr(), k0.data.cast(), bs.n_raw, op as u32, c);
        }
        for w in 0..words {
            let valid_w = if !k0.valid.is_null() {
                *k0.valid.add(w)
            } else {
                u64::MAX
            };
            let km = if nf {
                (keep[w] & valid_w) | !valid_w
            } else {
                keep[w] & valid_w
            };
            let dropped = bs.mask[w] & !km;
            if dropped != 0 {
                r.simd_pruned += u64::from(dropped.count_ones());
            }
            cand[w] = bs.mask[w] & km;
        }
        true
    }
}
