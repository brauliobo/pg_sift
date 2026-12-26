//! Thin C-ABI FFI bridge for `src/col/f2/preagg/cond_stream.c`, backed by
//! `#![forbid(unsafe_code)]` `sift-f2-preagg::cond_stream`.

use core::cmp::Ordering;
use core::ffi::c_int;
use core::mem::size_of;

use sift_f2_preagg::cond_stream::{
    CondOp, CondPred, CondTerm, CondValKind, SIFT_PREAGG_COND_MAX_TERMS, SIFT_PREAGG_COND_STR_MAX,
};

use crate::guard::{opt_slice, opt_slice_mut};

use super::distinct::SiftDictEnc;
use super::plan::{SIFT_CELL_STR, SiftColIn};

use crate::f2::preagg::common::SIFT_PCOND_EQ;
const SIFT_PCOND_NE: u8 = 2;
const SIFT_PCOND_LT: u8 = 3;
const SIFT_PCOND_LE: u8 = 4;
const SIFT_PCOND_GT: u8 = 5;
const SIFT_PCOND_GE: u8 = 6;
use crate::f2::preagg::common::SIFT_PCOND_ISNULL;
use crate::f2::preagg::common::SIFT_PCOND_NOTNULL;

use crate::f2::preagg::common::SIFT_PCOND_VAL_I64;
const SIFT_PCOND_VAL_F64: u8 = 2;
const SIFT_PCOND_VAL_STR: u8 = 3;

/// C-ABI mirror of `SiftPreaggCondTerm` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggCondTerm {
    pub leaf: u16,
    pub op: u8,
    pub val_kind: u8,
    pub str_len: u32,
    pub val_i64: i64,
    pub str_val: [u8; SIFT_PREAGG_COND_STR_MAX],
}

const _: () = assert!(size_of::<SiftPreaggCondTerm>() == 80);

/// C-ABI mirror of `SiftPreaggCondPred` (336 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggCondPred {
    pub pred_hash: u64,
    pub nterms: u8,
    pub pad: [u8; 7],
    pub terms: [SiftPreaggCondTerm; SIFT_PREAGG_COND_MAX_TERMS],
}

const _: () = assert!(size_of::<SiftPreaggCondPred>() == 336);

fn op_from_u8(op: u8) -> CondOp {
    match op {
        SIFT_PCOND_EQ => CondOp::Eq,
        SIFT_PCOND_NE => CondOp::Ne,
        SIFT_PCOND_LT => CondOp::Lt,
        SIFT_PCOND_LE => CondOp::Le,
        SIFT_PCOND_GT => CondOp::Gt,
        SIFT_PCOND_GE => CondOp::Ge,
        SIFT_PCOND_ISNULL => CondOp::IsNull,
        _ => CondOp::NotNull,
    }
}

fn vk_from_u8(vk: u8) -> CondValKind {
    match vk {
        SIFT_PCOND_VAL_I64 => CondValKind::I64,
        SIFT_PCOND_VAL_F64 => CondValKind::F64,
        SIFT_PCOND_VAL_STR => CondValKind::Str,
        _ => CondValKind::None,
    }
}

fn pred_to_safe(p: &SiftPreaggCondPred) -> CondPred {
    let n = usize::from(p.nterms).min(SIFT_PREAGG_COND_MAX_TERMS);
    let terms = p.terms[..n]
        .iter()
        .map(|t| {
            let sl = (t.str_len as usize).min(SIFT_PREAGG_COND_STR_MAX);
            CondTerm {
                leaf: t.leaf,
                op: op_from_u8(t.op),
                val_kind: vk_from_u8(t.val_kind),
                val_i64: t.val_i64,
                str_val: if t.val_kind == SIFT_PCOND_VAL_STR {
                    t.str_val[..sl].to_vec()
                } else {
                    Vec::new()
                },
            }
        })
        .collect();
    CondPred {
        pred_hash: p.pred_hash,
        terms,
    }
}

#[inline]
fn cmp_ord(ord: Ordering, op: u8) -> bool {
    match op {
        SIFT_PCOND_EQ => ord == Ordering::Equal,
        SIFT_PCOND_NE => ord != Ordering::Equal,
        SIFT_PCOND_LT => ord == Ordering::Less,
        SIFT_PCOND_LE => ord != Ordering::Greater,
        SIFT_PCOND_GT => ord == Ordering::Greater,
        SIFT_PCOND_GE => ord != Ordering::Less,
        _ => false,
    }
}

#[inline]
fn cmp_f64(a: f64, op: u8, b: f64) -> bool {
    if a.is_nan() || b.is_nan() {
        return op == SIFT_PCOND_NE;
    }
    let ord = if a < b {
        Ordering::Less
    } else if a > b {
        Ordering::Greater
    } else {
        Ordering::Equal
    };
    cmp_ord(ord, op)
}

#[inline]
fn filter_bm(bm: &mut [u64], mut keep: impl FnMut(usize) -> bool) {
    for (wi, w) in bm.iter_mut().enumerate() {
        let mut cur = *w;
        while cur != 0 {
            let bit = cur.trailing_zeros() as usize;
            if !keep((wi << 6) + bit) {
                *w &= !(1u64 << bit);
            }
            cur &= cur - 1;
        }
    }
}

/// Sorts terms canonically and computes `pred->pred_hash`.
///
/// # Safety
/// `pred` must be valid and writable.
pub(crate) unsafe fn sift_preagg_cond_canonicalize(pred: *mut SiftPreaggCondPred) {
    // SAFETY: `pred` is valid and writable per caller contract.
    let Some(p) = (unsafe { pred.as_mut() }) else {
        return;
    };
    let mut safe = pred_to_safe(p);
    safe.canonicalize();
    p.pred_hash = safe.pred_hash;
    for (dst, src) in p.terms.iter_mut().zip(safe.terms.iter()) {
        dst.leaf = src.leaf;
        dst.op = src.op as u8;
        dst.val_kind = src.val_kind as u8;
        dst.val_i64 = src.val_i64;
        dst.str_len = src.str_val.len() as u32;
        dst.str_val = [0u8; SIFT_PREAGG_COND_STR_MAX];
        dst.str_val[..src.str_val.len()].copy_from_slice(&src.str_val);
    }
}

/// Returns true iff two canonicalized `SiftPreaggCondPred`s are identical.
///
/// # Safety
/// `a` and `b` must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_cond_pred_equal(
    a: *const SiftPreaggCondPred,
    b: *const SiftPreaggCondPred,
) -> bool {
    // SAFETY: `a` and `b` are valid per caller contract.
    let (Some(pa), Some(pb)) = (unsafe { a.as_ref() }, unsafe { b.as_ref() }) else {
        return false;
    };
    pa.pred_hash == pb.pred_hash && pred_to_safe(pa) == pred_to_safe(pb)
}

/// Evaluates `pred` across `nrows` rows of `cols`, writing matching row bits to `bits`.
///
/// # Safety
/// `pred`, `cols`, `bits` (holding `(nrows + 63) / 64` `u64`s), and optional `dicts`/`selected` must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_cond_eval_batch(
    pred: *const SiftPreaggCondPred,
    cols: *const SiftColIn,
    dicts: *const *const SiftDictEnc,
    nrows: c_int,
    selected: *const bool,
    bits: *mut u64,
) {
    let n = nrows.max(0) as usize;
    if n == 0 || pred.is_null() || cols.is_null() || bits.is_null() {
        return;
    }
    let nwords = n.div_ceil(64);
    // SAFETY: `pred`, `bits[..nwords]`, and optional `selected[..n]` are valid per caller contract.
    let (p, bm, sel) = unsafe {
        (
            &*pred,
            opt_slice_mut(bits, nwords),
            (!selected.is_null()).then(|| opt_slice(selected, n)),
        )
    };
    bm.fill(u64::MAX);
    let rem = n & 63;
    if rem > 0 {
        bm[nwords - 1] = (1u64 << rem) - 1;
    }
    if let Some(s) = sel {
        filter_bm(bm, |r| s[r]);
    }

    let nterms = usize::from(p.nterms).min(SIFT_PREAGG_COND_MAX_TERMS);
    for t in &p.terms[..nterms] {
        if !bm.iter().any(|&w| w != 0) {
            break;
        }
        // SAFETY: `t.leaf` is a valid leaf index in `cols`; optional `c.isnull` covers `n`.
        let (c, isn) = unsafe {
            let col = &*cols.add(usize::from(t.leaf));
            let isnull = (!col.isnull.is_null()).then(|| opt_slice(col.isnull, n));
            (col, isnull)
        };
        if t.op == SIFT_PCOND_ISNULL {
            match isn {
                Some(arr) => filter_bm(bm, |r| arr[r]),
                None => {
                    bm.fill(0);
                    break;
                }
            }
            continue;
        }
        if t.op == SIFT_PCOND_NOTNULL {
            if let Some(arr) = isn {
                filter_bm(bm, |r| !arr[r]);
            }
            continue;
        }
        if let Some(arr) = isn {
            filter_bm(bm, |r| !arr[r]);
            if !bm.iter().any(|&w| w != 0) {
                break;
            }
        }
        match t.val_kind {
            SIFT_PCOND_VAL_I64 => {
                // SAFETY: `c.i` holds `n` `i64`s.
                let vals = unsafe { opt_slice(c.i, n) };
                let rhs = t.val_i64;
                filter_bm(bm, |r| cmp_ord(vals[r].cmp(&rhs), t.op));
            }
            SIFT_PCOND_VAL_F64 => {
                // SAFETY: `c.f` holds `n` `f64`s.
                let vals = unsafe { opt_slice(c.f, n) };
                let rhs = f64::from_bits(t.val_i64 as u64);
                filter_bm(bm, |r| cmp_f64(vals[r], t.op, rhs));
            }
            SIFT_PCOND_VAL_STR => {
                let rhs = &t.str_val[..(t.str_len as usize).min(SIFT_PREAGG_COND_STR_MAX)];
                // SAFETY: `dicts` (when non-null) holds entry `t.leaf`.
                let dict_opt = unsafe {
                    if dicts.is_null() {
                        None
                    } else {
                        (*dicts.add(usize::from(t.leaf))).as_ref()
                    }
                };
                if c.kind == SIFT_CELL_STR
                    && let Some(d) = dict_opt
                    && !c.dcode.is_null()
                {
                    let dn = d.n as usize;
                    // SAFETY: `d.p`, `d.len` cover `dn` entries; `c.dcode` covers `n`.
                    let (ps, ls, dcodes) = unsafe {
                        (
                            opt_slice(d.p.cast_const(), dn),
                            opt_slice(d.len.cast_const(), dn),
                            opt_slice(c.dcode, n),
                        )
                    };
                    let mut lut = vec![false; dn];
                    let mut any_match = false;
                    for (code, slot) in lut.iter_mut().enumerate() {
                        // SAFETY: `ps[code]` holds `ls[code]` readable bytes when non-null.
                        let sb = unsafe { opt_slice(ps[code].cast::<u8>(), ls[code] as usize) };
                        if cmp_ord(sb.cmp(rhs), t.op) {
                            *slot = true;
                            any_match = true;
                        }
                    }
                    if !any_match {
                        bm.fill(0);
                    } else {
                        filter_bm(bm, |r| {
                            let code = dcodes[r] as usize;
                            code < dn && lut[code]
                        });
                    }
                } else if !c.s.is_null() && !c.slen.is_null() {
                    // SAFETY: `c.s` and `c.slen` hold `n` entries.
                    let (sp_arr, sl_arr) = unsafe { (opt_slice(c.s, n), opt_slice(c.slen, n)) };
                    filter_bm(bm, |r| {
                        // SAFETY: `sp_arr[r]` holds `sl_arr[r]` readable bytes when non-null.
                        let sb = unsafe { opt_slice(sp_arr[r].cast::<u8>(), sl_arr[r] as usize) };
                        cmp_ord(sb.cmp(rhs), t.op)
                    });
                } else {
                    bm.fill(0);
                }
            }
            _ => {
                bm.fill(0);
                break;
            }
        }
    }
}
