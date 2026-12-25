//! Format 2.4 conditional streams (`SEC_PREAGG_COND_STREAMS`, `"PACS"` v1) and
//! SIMD granule-batch predicate evaluation (`src/col/f2/preagg/cond_stream.c`).

use core::cmp::Ordering;

use sift_codec::fmix64;
use sift_host::SiftError;
use sift_simd::bits::{bits_and, bits_andnot};
use sift_simd::codec::{lut_u32, range_u64};

use crate::wire::{corrupt, fold64};

pub const SIFT_PAG_COND_MAGIC: u32 = 0x5343_4150; // "PACS"
pub const SIFT_PAG_COND_VERSION: u16 = 1;
pub const SIFT_PREAGG_COND_MAX_TERMS: usize = 4;
pub const SIFT_PREAGG_COND_MAX_STREAMS: usize = 16;
pub const SIFT_PREAGG_COND_STR_MAX: usize = 64;
pub const SIFT_PREAGG_COND_COUNT_STAR: u16 = u16::MAX;

#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum CondOp {
    Eq = 1,
    Ne = 2,
    Lt = 3,
    Le = 4,
    Gt = 5,
    Ge = 6,
    IsNull = 7,
    NotNull = 8,
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum CondValKind {
    None = 0,
    I64 = 1,
    F64 = 2,
    Str = 3,
}

/// Canonical conditional filter term (`SiftPreaggCondTerm`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CondTerm {
    pub leaf: u16,
    pub op: CondOp,
    pub val_kind: CondValKind,
    pub val_i64: i64,
    pub str_val: Vec<u8>,
}

impl CondTerm {
    pub fn cmp_canonical(&self, other: &Self) -> Ordering {
        self.leaf
            .cmp(&other.leaf)
            .then_with(|| self.op.cmp(&other.op))
            .then_with(|| self.val_kind.cmp(&other.val_kind))
            .then_with(|| {
                if self.val_kind == CondValKind::Str {
                    self.str_val
                        .len()
                        .cmp(&other.str_val.len())
                        .then_with(|| self.str_val.cmp(&other.str_val))
                } else {
                    self.val_i64.cmp(&other.val_i64)
                }
            })
    }
}

/// Canonical conjunction of up to 4 conditional terms (`SiftPreaggCondPred`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CondPred {
    pub pred_hash: u64,
    pub terms: Vec<CondTerm>,
}

impl CondPred {
    pub fn canonicalize(&mut self) {
        self.terms.sort_by(CondTerm::cmp_canonical);
        let mut h = fmix64((self.terms.len() as u64).wrapping_add(0xA24B_AED4_963E_E407));
        for t in &self.terms {
            h = fold64(h, u64::from(t.leaf));
            h = fold64(h, u64::from(t.op as u8));
            h = fold64(h, u64::from(t.val_kind as u8));
            if t.val_kind == CondValKind::Str {
                h = fold64(h, t.str_val.len() as u64);
                for &b in &t.str_val {
                    h = fold64(h, u64::from(b));
                }
            } else {
                h = fold64(h, t.val_i64 as u64);
            }
        }
        self.pred_hash = fmix64(h) | 1;
    }
}

/// Column data view for SIMD conditional batch evaluation (`sift_preagg_cond_eval_batch`).
#[derive(Copy, Clone, Debug)]
pub enum CondColData<'a> {
    Int64 {
        vals: &'a [i64],
        isnull: Option<&'a [bool]>,
    },
    Float64 {
        vals: &'a [f64],
        isnull: Option<&'a [bool]>,
    },
    DictStr {
        codes: &'a [u32],
        dict: &'a [&'a [u8]],
        isnull: Option<&'a [bool]>,
    },
}

/// Evaluates a canonical `CondPred` across a granule batch of `nrows` using
/// `sift_simd::codec::{range_u64, lut_u32}` and `sift_simd::bits::{bits_and, bits_andnot}`.
pub fn eval_cond_batch(
    pred: &CondPred,
    cols: &[CondColData<'_>],
    nrows: usize,
    selected: Option<&[bool]>,
) -> Result<Vec<u64>, SiftError> {
    let nwords = nrows.div_ceil(64);
    let mut bits = vec![0u64; nwords];
    if nrows == 0 {
        return Ok(bits);
    }
    match selected {
        Some(sel) => {
            if sel.len() < nrows {
                return Err(corrupt("cond_eval selected mask shorter than nrows"));
            }
            for (r, &ok) in sel.iter().take(nrows).enumerate() {
                if ok {
                    bits[r >> 6] |= 1u64 << (r & 63);
                }
            }
        }
        None => {
            bits.fill(u64::MAX);
            let rem = nrows & 63;
            if rem != 0 {
                bits[nwords - 1] = (1u64 << rem) - 1;
            }
        }
    }

    let mut tmp = vec![0u64; nwords];
    let mut scratch = vec![0u64; nwords];
    for term in &pred.terms {
        let Some(col) = cols.get(usize::from(term.leaf)) else {
            bits.fill(0);
            break;
        };
        let isnull = match *col {
            CondColData::Int64 { isnull, .. }
            | CondColData::Float64 { isnull, .. }
            | CondColData::DictStr { isnull, .. } => isnull,
        };
        if matches!(term.op, CondOp::IsNull | CondOp::NotNull) {
            tmp.fill(0);
            match isnull {
                Some(nl) => {
                    for (r, &is_n) in nl.iter().take(nrows).enumerate() {
                        if (term.op == CondOp::IsNull) == is_n {
                            tmp[r >> 6] |= 1u64 << (r & 63);
                        }
                    }
                }
                None => {
                    if term.op == CondOp::NotNull {
                        continue;
                    }
                }
            }
            scratch.copy_from_slice(&bits);
            bits_and(&mut bits, &scratch, &tmp);
            continue;
        }
        if let Some(nl) = isnull {
            tmp.fill(0);
            for (r, &is_n) in nl.iter().take(nrows).enumerate() {
                if !is_n {
                    tmp[r >> 6] |= 1u64 << (r & 63);
                }
            }
            scratch.copy_from_slice(&bits);
            bits_and(&mut bits, &scratch, &tmp);
        }

        match (*col, term.val_kind) {
            (CondColData::Int64 { vals, .. }, CondValKind::I64) => {
                let u_min = i64::MIN as u64;
                let u_max = i64::MAX as u64;
                let rhs = term.val_i64;
                let (lo, span, invert) = match term.op {
                    CondOp::Eq => (rhs as u64, 0u64, false),
                    CondOp::Ne => (rhs as u64, 0u64, true),
                    CondOp::Lt => {
                        if rhs == i64::MIN {
                            bits.fill(0);
                            break;
                        }
                        (u_min, ((rhs - 1) as u64).wrapping_sub(u_min), false)
                    }
                    CondOp::Le => (u_min, (rhs as u64).wrapping_sub(u_min), false),
                    CondOp::Gt => {
                        if rhs == i64::MAX {
                            bits.fill(0);
                            break;
                        }
                        let lo = (rhs + 1) as u64;
                        (lo, u_max.wrapping_sub(lo), false)
                    }
                    CondOp::Ge => {
                        let lo = rhs as u64;
                        (lo, u_max.wrapping_sub(lo), false)
                    }
                    _ => {
                        bits.fill(0);
                        break;
                    }
                };
                let u64_vals: Vec<u64> = vals.iter().take(nrows).map(|&v| v as u64).collect();
                tmp.fill(0);
                range_u64(&u64_vals, lo, span, &mut tmp);
                scratch.copy_from_slice(&bits);
                if invert {
                    bits_andnot(&mut bits, &scratch, &tmp);
                } else {
                    bits_and(&mut bits, &scratch, &tmp);
                }
            }
            (CondColData::Float64 { vals, .. }, CondValKind::F64) => {
                let rhs = f64::from_bits(term.val_i64 as u64);
                tmp.fill(0);
                for (r, &v) in vals.iter().take(nrows).enumerate() {
                    let ok = match term.op {
                        CondOp::Eq => v == rhs,
                        CondOp::Ne => v != rhs,
                        CondOp::Lt => v < rhs,
                        CondOp::Le => v <= rhs,
                        CondOp::Gt => v > rhs,
                        CondOp::Ge => v >= rhs,
                        _ => false,
                    };
                    if ok {
                        tmp[r >> 6] |= 1u64 << (r & 63);
                    }
                }
                scratch.copy_from_slice(&bits);
                bits_and(&mut bits, &scratch, &tmp);
            }
            (CondColData::DictStr { codes, dict, .. }, CondValKind::Str) => {
                let lw = dict.len().div_ceil(64).max(1);
                let mut lutbits = vec![0u64; lw];
                let mut nmatch = 0usize;
                for (code, &entry) in dict.iter().enumerate() {
                    let ord = entry.cmp(&term.str_val);
                    let ok = match term.op {
                        CondOp::Eq => ord == Ordering::Equal,
                        CondOp::Ne => ord != Ordering::Equal,
                        CondOp::Lt => ord == Ordering::Less,
                        CondOp::Le => ord != Ordering::Greater,
                        CondOp::Gt => ord == Ordering::Greater,
                        CondOp::Ge => ord != Ordering::Less,
                        _ => false,
                    };
                    if ok {
                        lutbits[code >> 6] |= 1u64 << (code & 63);
                        nmatch += 1;
                    }
                }
                if nmatch == 0 {
                    bits.fill(0);
                    break;
                }
                tmp.fill(0);
                lut_u32(&codes[..nrows], &lutbits, &mut tmp);
                scratch.copy_from_slice(&bits);
                bits_and(&mut bits, &scratch, &tmp);
            }
            _ => {
                bits.fill(0);
                break;
            }
        }
    }
    Ok(bits)
}
