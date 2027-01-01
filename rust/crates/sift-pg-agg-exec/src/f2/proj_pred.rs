use sift_pg_base::pg::mem::alloc_typed;

use crate::f2::proj::*;
use crate::guard::opt_slice;
use core::cmp::Ordering;
use core::ffi::{c_int, c_uint};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::float::f8_cmp;
use sift_vec::par_compute::decode_lead_int_range;
#[inline]
fn cmp_proj_const(kind: u32, a: &CSiftProjConst, b: &CSiftProjConst) -> Ordering {
    if kind == SIFT_CELL_STR {
        let (sa, sb) =
            unsafe { (opt_slice(a.s.cast::<u8>(), a.len as usize), opt_slice(b.s.cast::<u8>(), b.len as usize)) };
        return sa.cmp(sb);
    }
    if kind == SIFT_CELL_F8 {
        return match f8_cmp(a.f, b.f) {
            c if c < 0 => Ordering::Less,
            c if c > 0 => Ordering::Greater,
            _ => Ordering::Equal,
        };
    }
    a.i.cmp(&b.i)
}
pub unsafe fn sift_agg_in_seek_values<'a>(
    pred: &CSiftProjPred,
    out: &'a mut [MaybeUninit<CSiftProjConst>],
) -> &'a [CSiftProjConst] {
    let src = unsafe { opt_slice(pred.vals, pred.nvals.max(0) as usize) };
    let dst = out[..src.len()].write_copy_of_slice(src);
    dst.sort_by(|a, b| cmp_proj_const(pred.kind, a, b));
    let mut n = 0;
    for i in 0..dst.len() {
        if n == 0 || cmp_proj_const(pred.kind, &dst[n - 1], &dst[i]) != Ordering::Equal {
            dst[n] = dst[i];
            n += 1;
        }
    }
    &dst[..n]
}

pub fn sift_agg_in_seek_preds<'a>(
    preds: &[CSiftProjPred],
    in_idx: usize,
    val: &'a CSiftProjConst,
    out: &'a mut [MaybeUninit<CSiftProjPred>],
) -> &'a [CSiftProjPred] {
    let dst = out.write_copy_of_slice(preds);
    let p = &mut dst[in_idx];
    p.op = SPO_EQ;
    p.nvals = 1;
    p.vals = val;
    dst
}

pub fn sift_agg_in_seek_pred_index(
    order: &CSiftProjSpec,
    use_info: &CSiftAggSortUse,
    preds: &[CSiftProjPred],
) -> Option<usize> {
    if !use_info.in_merge {
        return None;
    }
    let leaf = order.key.get(use_info.in_key_idx as usize)?.leaf;
    preds.iter().position(|p| p.op == SPO_IN && p.leaf == leaf)
}
pub fn sift_agg_in_seek_order(q: &CSiftAggProjQuery) -> CSiftProjSpec {
    let mut s = CSiftProjSpec {
        nkeys: 0,
        key: [CSiftProjKey::default(); SIFT_PROJ_MAX_COLS],
        all_columns: false,
        ninclude: 0,
        include: [0i16; SIFT_PROJ_MAX_COLS],
    };

    let qr = q;
    let n = qr.norder.clamp(0, SIFT_PROJ_MAX_COLS as i32) as usize;
    s.nkeys = n as i32;
    s.key[..n].copy_from_slice(&qr.order[..n]);
    s
}
#[inline]
fn compare_cell(p: &CSiftProjPred, c: &CSiftCell, k: &CSiftProjConst) -> i32 {
    if p.kind == SIFT_CELL_INT {
        return i32::from(c.i > k.i) - i32::from(c.i < k.i);
    }
    if p.kind == SIFT_CELL_F8 {
        return f8_cmp(c.f, k.f);
    }
    let (sc, sk) =
        unsafe { (opt_slice(c.s.cast::<u8>(), c.slen as usize), opt_slice(k.s.cast::<u8>(), k.len as usize)) };
    match sc.cmp(sk) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
#[inline]
const fn op_holds(op: u8, cmp: i32) -> bool {
    match op {
        SPO_LT => cmp < 0,
        SPO_LE => cmp <= 0,
        SPO_EQ | SPO_IN => cmp == 0,
        SPO_IS_NULL | SPO_IS_NOT_NULL => false,
        SPO_GE => cmp >= 0,
        SPO_GT => cmp > 0,
        _ => cmp != 0,
    }
}
#[derive(Debug)]
pub struct ProjectionRow<'a> {
    preds: &'a [CSiftProjPred],
    row: *const CSiftCell,
}

impl<'a> ProjectionRow<'a> {
    /// # Safety
    /// For the lifetime of the borrow, a non-null row must have initialized
    /// cells at each predicate leaf. Their data and the constants must remain readable.
    #[inline]
    pub unsafe fn new(preds: &'a [CSiftProjPred], row: *const CSiftCell) -> Self {
        Self { preds, row }
    }

    #[inline]
    fn cells(&self, select: impl Fn(&CSiftProjPred) -> bool) -> impl Iterator<Item = (&CSiftProjPred, &CSiftCell)> {
        let preds = if self.row.is_null() { &[][..] } else { self.preds };
        preds.iter().filter(move |p| select(p)).map(|p| {
            // SAFETY: only selected leaves are initialized, as required by new.
            (p, unsafe { &*self.row.offset(isize::from(p.leaf)) })
        })
    }

    #[inline]
    fn passes(pred: &CSiftProjPred, cell: &CSiftCell) -> bool {
        if pred.op == SPO_IS_NULL || pred.op == SPO_IS_NOT_NULL {
            return cell.isnull == (pred.op == SPO_IS_NULL);
        }
        if cell.isnull || pred.nvals <= 0 || pred.vals.is_null() {
            return false;
        }
        // SAFETY: the projection keeps the predicate constants live.
        let vals = unsafe { opt_slice(pred.vals, pred.nvals as usize) };
        vals.iter().any(|k| op_holds(pred.op, compare_cell(pred, cell, k)))
    }

    pub fn decidable(&self) -> bool {
        self.preds.is_empty() || (!self.row.is_null() && self.cells(|_| true).all(|(_, c)| c.tag == 0))
    }

    pub fn accepts(&self) -> bool {
        self.cells(|_| true).all(|(p, c)| Self::passes(p, c)) || !self.decidable()
    }

    fn past_end(&self, first: &CSiftProjKey) -> bool {
        if first.desc || first.nulls_first {
            return false;
        }
        self.cells(|p| p.leaf == first.leaf && p.nvals == 1 && matches!(p.op, SPO_LT | SPO_LE | SPO_EQ)).any(
            |(p, c)| {
                if c.tag != 0 {
                    return false;
                }
                if c.isnull {
                    return true;
                }
                if p.op != SPO_EQ {
                    return !Self::passes(p, c);
                }
                // SAFETY: the predicate has one live constant when present.
                unsafe { p.vals.as_ref() }.is_some_and(|k| compare_cell(p, c, k) > 0)
            },
        )
    }

    pub fn verdict(&self, first: &CSiftProjKey) -> u32 {
        if self.past_end(first) {
            SRV_END
        } else if self.accepts() {
            SRV_TAKE
        } else {
            SRV_SKIP
        }
    }
}
#[inline]
const fn seek_key_kind(kind: u32, hint: u8) -> u8 {
    if kind == SIFT_CELL_INT {
        SIFT_KK_INT8
    } else if kind == SIFT_CELL_F8 {
        SIFT_KK_FLOAT8
    } else if (hint & !SIFT_CHINT_ASTEXT) == SIFT_CHINT_UUID {
        SIFT_KK_UUID
    } else {
        SIFT_KK_TEXT
    }
}
#[inline]
const fn seek_key_op(op: u8, nvals: c_int) -> Option<u8> {
    match op {
        SPO_LT => Some(SIFT_KEY_PRED_LT),
        SPO_LE => Some(SIFT_KEY_PRED_LE),
        SPO_EQ => Some(SIFT_KEY_PRED_EQ),
        SPO_GE => Some(SIFT_KEY_PRED_GE),
        SPO_GT => Some(SIFT_KEY_PRED_GT),
        SPO_IN if nvals > 0 => Some(SIFT_KEY_PRED_IN),
        _ => None,
    }
}
fn seek_key_col(spec: &CSiftProjSpec, ks: &CSiftKeySpec, p: &CSiftProjPred) -> Option<u8> {
    let ncols = usize::from(ks.ncols).min(SIFT_KEY_COLS_MAX);
    for k in 0..ncols {
        let kind = ks.cols[k].kind;
        let kind_ok = (p.kind == SIFT_CELL_STR && (kind == SIFT_KK_TEXT || kind == SIFT_KK_UUID))
            || (p.kind == SIFT_CELL_INT && kind == SIFT_KK_INT8)
            || (p.kind == SIFT_CELL_F8 && kind == SIFT_KK_FLOAT8);
        if spec.key[k].leaf == p.leaf && kind_ok {
            return Some(k as u8);
        }
    }
    None
}
pub unsafe extern "C" fn sift_agg_proj_seek_prepare(
    pps: *const CSiftProjPartSpec,
    spec: *const CSiftProjSpec,
    p: *const CSiftProjPred,
    n: c_int,
    ks_out: *mut CSiftKeySpec,
    kp_out: *mut *mut CSiftKeyPred,
) -> c_int {
    unsafe {
        let result = (|| -> Result<c_int, sift_host::SiftError> {
            if pps.is_null() || spec.is_null() || ks_out.is_null() || kp_out.is_null() {
                return Ok(0);
            }
            let (pps_ref, spec_ref) = (&*pps, &*spec);
            let mut ks = CSiftKeySpec {
                ncols: 0,
                key_bytes: SIFT_KEY_BYTES_MAX,
                cols: [CSiftKeyCol::default(); SIFT_KEY_COLS_MAX],
            };
            let nkeys = spec_ref.nkeys.clamp(0, SIFT_KEY_COLS_MAX as i32) as usize;
            for k in 0..nkeys {
                ks.cols[k] = CSiftKeyCol {
                    kind: seek_key_kind(pps_ref.kinds[k], pps_ref.hints[k]),
                    flags: pps_ref.spec.sort_flags[k],
                };
                ks.ncols += 1;
            }
            *ks_out = ks;
            if n <= 0 || p.is_null() || ks.ncols == 0 {
                *kp_out = ptr::null_mut();
                return Ok(0);
            }
            let count = n.max(1) as usize;
            let kp = alloc_typed::<CSiftKeyPred>(count, true)?;
            let preds = crate::guard::opt_slice(p, n.max(0) as usize);
            let mut nkp = 0usize;
            for pred in preds {
                let Some(col) = seek_key_col(spec_ref, &ks, pred) else {
                    continue;
                };
                let Some(op) = seek_key_op(pred.op, pred.nvals) else {
                    continue;
                };
                let nv = pred.nvals.max(1) as usize;
                let vals = alloc_typed::<CSiftKeyVal>(nv, true)?;
                if pred.nvals > 0 && !pred.vals.is_null() {
                    let (src_vals, dst_vals) = (
                        crate::guard::opt_slice(pred.vals, pred.nvals.max(0) as usize),
                        crate::guard::opt_slice_mut(vals, pred.nvals.max(0) as usize),
                    );
                    for (dst, src) in dst_vals.iter_mut().zip(src_vals.iter()) {
                        *dst = if pred.kind == SIFT_CELL_STR {
                            CSiftKeyVal { isnull: false, i: 0, f: 0.0, p: src.s.cast::<u8>(), len: src.len }
                        } else if pred.kind == SIFT_CELL_F8 {
                            CSiftKeyVal { isnull: false, i: 0, f: src.f, p: ptr::null(), len: 0 }
                        } else {
                            CSiftKeyVal { isnull: false, i: src.i, f: 0.0, p: ptr::null(), len: 0 }
                        };
                    }
                }
                *kp.add(nkp) = CSiftKeyPred { col, op, nan: false, nvals: pred.nvals, vals };
                nkp += 1;
            }
            *kp_out = kp;
            Ok(nkp as i32)
        })();
        sift_pg_base::pg::error::callback_result(result)
    }
}
pub unsafe fn sift_f2_agg_lead_range(
    lo: *const u8,
    hi: *const u8,
    flags: c_uint,
    min: &mut i64,
    max: &mut i64,
) -> bool {
    unsafe {
        if lo.is_null() || hi.is_null() {
            return false;
        }
        let (lo_arr, hi_arr) = (&*lo.cast::<[u8; SIFT_BOUND_BYTES]>(), &*hi.cast::<[u8; SIFT_BOUND_BYTES]>());
        let Some((lo_v, hi_v)) = decode_lead_int_range(lo_arr, hi_arr, flags) else {
            return false;
        };
        *min = lo_v;
        *max = hi_v;
        true
    }
}
