//! Format 2.4 conditional streams (`SEC_PREAGG_COND_STREAMS`, `"PACS"` v1) and
//! SIMD granule-batch predicate evaluation (`src/col/f2/preagg/cond_stream.c`).

use core::cmp::Ordering;

use sift_codec::fmix64;

use crate::wire::fold64;

pub const SIFT_PREAGG_COND_MAX_TERMS: usize = 4;
pub const SIFT_PREAGG_COND_STR_MAX: usize = 64;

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
    pub(crate) fn cmp_canonical(&self, other: &Self) -> Ordering {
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
        sift_host::sort::sort_by(&mut self.terms[..], &mut |a, b| {
            CondTerm::cmp_canonical(a, b)
        });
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
