#![forbid(unsafe_code)]

//! Format-neutral predicate vocabulary (`ColOp`, `ColPred`, `ColGroupPred`,
//! `ColTest`, `ArrQuery`, `ListLookupDecl`) mirroring `src/col/api/{source.h,predicate.h,lookup_decl.h}`.

use sift_host::SiftError;

use crate::schema::{ColDef, ColStore, ColValue, f8_to_key, str_prefix_key};
use crate::source::{ColDict, ColZone};

/// All 23 column predicate operators (`SiftColOp` in `src/col/api/source.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColOp {
    Eq = 1,
    Ne = 2,
    Lt = 3,
    Le = 4,
    Gt = 5,
    Ge = 6,
    In = 7,
    NotIn = 8,
    IsNull = 9,
    NotNull = 10,
    Prefix = 11,
    Contains = 12,
    NotContains = 13,
    Suffix = 14,
    IContains = 15,
    Shape = 16,
    KeyExists = 17,
    JsonType = 18,
    IPrefix = 19,
    IEq = 20,
    IIn = 21,
    ArrOverlap = 22,
    ArrContains = 23,
}

impl ColOp {
    pub const COUNT: usize = 23;

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Eq),
            2 => Some(Self::Ne),
            3 => Some(Self::Lt),
            4 => Some(Self::Le),
            5 => Some(Self::Gt),
            6 => Some(Self::Ge),
            7 => Some(Self::In),
            8 => Some(Self::NotIn),
            9 => Some(Self::IsNull),
            10 => Some(Self::NotNull),
            11 => Some(Self::Prefix),
            12 => Some(Self::Contains),
            13 => Some(Self::NotContains),
            14 => Some(Self::Suffix),
            15 => Some(Self::IContains),
            16 => Some(Self::Shape),
            17 => Some(Self::KeyExists),
            18 => Some(Self::JsonType),
            19 => Some(Self::IPrefix),
            20 => Some(Self::IEq),
            21 => Some(Self::IIn),
            22 => Some(Self::ArrOverlap),
            23 => Some(Self::ArrContains),
            _ => None,
        }
    }

    /// Hybrid-scan extended operators (`SIFT_COLOP_IS_EXT`).
    #[inline]
    pub const fn is_ext(self) -> bool {
        (self as u8) >= (Self::IPrefix as u8)
    }

    /// String operators that scan dictionary entries in code order (`SIFT_COLOP_SCANS`).
    #[inline]
    pub const fn scans_dict(self) -> bool {
        matches!(
            self,
            Self::Contains | Self::NotContains | Self::IContains | Self::Suffix
        ) || self.is_ext()
    }

    /// Range bound operators (`sift_col_pred_is_bound`).
    #[inline]
    pub const fn is_bound(self) -> bool {
        matches!(self, Self::Lt | Self::Le | Self::Gt | Self::Ge)
    }
}

/// Predicate on one leaf (`SiftColPred`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColPred {
    pub col: usize,
    pub op: ColOp,
    pub vals: Vec<ColValue>,
    pub collid: u32,
    pub exc_pass: bool,
}

impl ColPred {
    pub fn new(col: usize, op: ColOp, vals: Vec<ColValue>) -> Self {
        Self {
            col,
            op,
            vals,
            collid: 0,
            exc_pass: false,
        }
    }

    pub fn eq_int(col: usize, v: i64) -> Self {
        Self::new(col, ColOp::Eq, vec![ColValue::int(v)])
    }

    pub fn eq_bytes(col: usize, v: impl Into<Vec<u8>>) -> Self {
        Self::new(col, ColOp::Eq, vec![ColValue::bytes(v)])
    }

    pub fn is_null(col: usize) -> Self {
        Self::new(col, ColOp::IsNull, Vec::new())
    }

    pub fn not_null(col: usize) -> Self {
        Self::new(col, ColOp::NotNull, Vec::new())
    }
}

/// Same-element predicates on children of a `Group` leaf (`SiftColGroupPred`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColGroupPred {
    pub group: usize,
    pub preds: Vec<ColPred>,
    pub negate: bool,
}

/// Wide & containment operator codes (`SIFT_COLW_*`).
pub const SIFT_COLW_IN: u8 = 6;
pub const SIFT_COLW_NOTIN: u8 = 7;
pub const SIFT_COLW_ISNULL: u8 = 8;
pub const SIFT_COLW_NOTNULL: u8 = 9;
pub const SIFT_COLW_SHAPE_FIRST: u8 = 16;
pub const SIFT_COLW_R_CONTAINS: u8 = 16;
pub const SIFT_COLW_R_CONTAINED: u8 = 17;
pub const SIFT_COLW_R_OVERLAPS: u8 = 18;
pub const SIFT_COLW_R_BEFORE: u8 = 19;
pub const SIFT_COLW_R_AFTER: u8 = 20;
pub const SIFT_COLW_R_OVERLEFT: u8 = 21;
pub const SIFT_COLW_R_OVERRIGHT: u8 = 22;
pub const SIFT_COLW_R_ADJACENT: u8 = 23;
pub const SIFT_COLW_R_ELEM: u8 = 24;
pub const SIFT_COLW_N_SUB: u8 = 25;
pub const SIFT_COLW_N_SUBEQ: u8 = 26;
pub const SIFT_COLW_N_SUP: u8 = 27;
pub const SIFT_COLW_N_SUPEQ: u8 = 28;
pub const SIFT_COLW_N_OVERLAP: u8 = 29;
pub const SIFT_COLW_R_EQ: u8 = 30;
pub const SIFT_COLW_N_EQ: u8 = 31;
pub const SIFT_COLW_R_UNARY: u8 = 32;
pub const SIFT_COLW_R_EMPTY: u8 = 32;
pub const SIFT_COLW_R_NONEMPTY: u8 = 33;
pub const SIFT_COLW_R_LOWER_INF: u8 = 34;
pub const SIFT_COLW_R_LOWER_FIN: u8 = 35;
pub const SIFT_COLW_R_UPPER_INF: u8 = 36;
pub const SIFT_COLW_R_UPPER_FIN: u8 = 37;
pub const SIFT_COLW_R_LOWER_INC: u8 = 38;
pub const SIFT_COLW_R_LOWER_EXC: u8 = 39;
pub const SIFT_COLW_R_UPPER_INC: u8 = 40;
pub const SIFT_COLW_R_UPPER_EXC: u8 = 41;

/// Executable test compiled from a [`ColPred`] against a leaf and optional segment dictionary (`SiftCTestKind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ColTestKind {
    None,
    NonNull,
    Range,
    NRange,
    Lut,
    IsNull,
    NotNull,
    Set,
    NSet,
    Strs,
}

/// Compiled segment-executable predicate (`SiftCTest`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColTest {
    pub kind: ColTestKind,
    pub lo: i64,
    pub hi: i64,
    /// Sorted unique key-domain constants for `Set` / `NSet`.
    pub set: Vec<i64>,
    /// Dictionary-code LUT bitmap for `Lut`.
    pub lut: Vec<u64>,
    pub lut_bits: u32,
    /// 256-bit folded `(code & 255)` bitmap for zone-set pruning.
    pub fold: [u64; 4],
    pub fold_valid: bool,
    /// Preserved original predicate for `Strs` / inline-string evaluation.
    pub pred: Option<ColPred>,
}

impl Default for ColTest {
    fn default() -> Self {
        Self {
            kind: ColTestKind::None,
            lo: 0,
            hi: 0,
            set: Vec::new(),
            lut: Vec::new(),
            lut_bits: 0,
            fold: [0; 4],
            fold_valid: false,
            pred: None,
        }
    }
}

/// Evaluates a string predicate against raw bytes `s` (`sift_cstr_matches` + extended string ops).
pub fn str_matches_op(op: ColOp, s: &[u8], vals: &[ColValue]) -> bool {
    let first = vals.first().and_then(ColValue::as_bytes);
    match op {
        ColOp::Eq => first.is_some_and(|c| s == c),
        ColOp::Ne => first.is_some_and(|c| s != c),
        ColOp::Lt => first.is_some_and(|c| s < c),
        ColOp::Le => first.is_some_and(|c| s <= c),
        ColOp::Gt => first.is_some_and(|c| s > c),
        ColOp::Ge => first.is_some_and(|c| s >= c),
        ColOp::In => vals.iter().any(|v| v.as_bytes() == Some(s)),
        ColOp::NotIn => vals.iter().all(|v| v.as_bytes() != Some(s)),
        ColOp::Prefix => first.is_some_and(|c| s.starts_with(c)),
        ColOp::Suffix => first.is_some_and(|c| s.ends_with(c)),
        ColOp::Contains => first.is_some_and(|c| !c.is_empty() && bytes_contains(s, c)),
        ColOp::NotContains => first.is_some_and(|c| c.is_empty() || !bytes_contains(s, c)),
        ColOp::IContains => first.is_some_and(|c| {
            let low = ascii_lower(s);
            !c.is_empty() && bytes_contains(&low, &ascii_lower(c))
        }),
        ColOp::IPrefix => first.is_some_and(|c| ascii_lower(s).starts_with(&ascii_lower(c))),
        ColOp::IEq => first.is_some_and(|c| ascii_lower(s) == ascii_lower(c)),
        ColOp::IIn => {
            let low = ascii_lower(s);
            vals.iter()
                .filter_map(ColValue::as_bytes)
                .any(|c| low == ascii_lower(c))
        }
        ColOp::NotNull => true,
        _ => false,
    }
}

#[inline]
fn bytes_contains(hay: &[u8], needle: &[u8]) -> bool {
    if needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len()).any(|w| w == needle)
}

#[inline]
fn ascii_lower(s: &[u8]) -> Vec<u8> {
    s.iter().map(u8::to_ascii_lowercase).collect()
}

impl ColTest {
    /// Compiles `pred` against `def` and optional segment dictionary `dict` (`sift_ctest_make`).
    pub fn compile(def: &ColDef, dict: Option<&ColDict>, pred: &ColPred) -> Self {
        match pred.op {
            ColOp::IsNull => {
                return Self {
                    kind: ColTestKind::IsNull,
                    pred: Some(pred.clone()),
                    ..Self::default()
                };
            }
            ColOp::NotNull => {
                return Self {
                    kind: ColTestKind::NotNull,
                    pred: Some(pred.clone()),
                    ..Self::default()
                };
            }
            _ => {}
        }

        if def.store == ColStore::Var {
            return Self {
                kind: ColTestKind::Strs,
                pred: Some(pred.clone()),
                ..Self::default()
            };
        }

        if def.store == ColStore::Str {
            let Some(d) = dict else {
                return Self {
                    kind: ColTestKind::Strs,
                    pred: Some(pred.clone()),
                    ..Self::default()
                };
            };
            return Self::compile_str_dict(d, pred);
        }

        Self::compile_numeric(def.store, pred)
    }

    fn compile_numeric(store: ColStore, pred: &ColPred) -> Self {
        let key_of = |v: &ColValue| -> Option<i64> {
            match store {
                ColStore::Int => v.as_i64(),
                ColStore::F4 | ColStore::F8 => v.as_f64().map(f8_to_key),
                _ => None,
            }
        };
        let is_float = store.is_float();
        let zero_span = |k: i64| -> (i64, i64) {
            if is_float && (k == 0 || k == -1) {
                (-1, 0)
            } else {
                (k, k)
            }
        };

        match pred.op {
            ColOp::Eq | ColOp::Ne | ColOp::Lt | ColOp::Le | ColOp::Gt | ColOp::Ge => {
                let Some(k) = pred.vals.first().and_then(key_of) else {
                    return Self::default();
                };
                let (z_lo, z_hi) = zero_span(k);
                let (kind, lo, hi) = match pred.op {
                    ColOp::Eq => (ColTestKind::Range, z_lo, z_hi),
                    ColOp::Ne => (ColTestKind::NRange, z_lo, z_hi),
                    ColOp::Lt => {
                        let Some(hi) = z_lo.checked_sub(1) else {
                            return Self::default();
                        };
                        (ColTestKind::Range, i64::MIN, hi)
                    }
                    ColOp::Le => (ColTestKind::Range, i64::MIN, z_hi),
                    ColOp::Gt => {
                        let Some(lo) = z_hi.checked_add(1) else {
                            return Self::default();
                        };
                        (ColTestKind::Range, lo, i64::MAX)
                    }
                    ColOp::Ge => (ColTestKind::Range, z_lo, i64::MAX),
                    _ => unreachable!(),
                };
                Self {
                    kind,
                    lo,
                    hi,
                    pred: Some(pred.clone()),
                    ..Self::default()
                }
            }
            ColOp::In | ColOp::NotIn => {
                let mut keys: Vec<i64> = Vec::with_capacity(pred.vals.len());
                for v in &pred.vals {
                    if let Some(k) = key_of(v) {
                        let (lo, hi) = zero_span(k);
                        keys.push(lo);
                        if hi != lo {
                            keys.push(hi);
                        }
                    }
                }
                keys.sort_unstable();
                keys.dedup();
                if keys.is_empty() {
                    let kind = if pred.op == ColOp::In {
                        ColTestKind::None
                    } else {
                        ColTestKind::NonNull
                    };
                    return Self {
                        kind,
                        pred: Some(pred.clone()),
                        ..Self::default()
                    };
                }
                let lo = keys[0];
                let hi = keys[keys.len() - 1];
                if keys.len() == 1 || (keys.len() == 2 && is_float && lo == -1 && hi == 0) {
                    let kind = if pred.op == ColOp::In {
                        ColTestKind::Range
                    } else {
                        ColTestKind::NRange
                    };
                    return Self {
                        kind,
                        lo,
                        hi,
                        pred: Some(pred.clone()),
                        ..Self::default()
                    };
                }
                let kind = if pred.op == ColOp::In {
                    ColTestKind::Set
                } else {
                    ColTestKind::NSet
                };
                Self {
                    kind,
                    lo,
                    hi,
                    set: keys,
                    pred: Some(pred.clone()),
                    ..Self::default()
                }
            }
            _ => Self {
                kind: ColTestKind::NonNull,
                pred: Some(pred.clone()),
                ..Self::default()
            },
        }
    }

    fn compile_str_dict(dict: &ColDict, pred: &ColPred) -> Self {
        let n = dict.len();
        if n == 0 {
            let kind = match pred.op {
                ColOp::Ne | ColOp::NotIn | ColOp::NotContains => ColTestKind::NonNull,
                _ => ColTestKind::None,
            };
            return Self {
                kind,
                pred: Some(pred.clone()),
                ..Self::default()
            };
        }
        let words = n.div_ceil(64);
        let mut lut = vec![0u64; words];
        let mut fold = [0u64; 4];
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        let mut count = 0usize;

        for code in 0..n {
            if let Some(bytes) = dict.get(code as u32)
                && str_matches_op(pred.op, bytes, &pred.vals)
            {
                lut[code / 64] |= 1u64 << (code % 64);
                let b = code & 255;
                fold[b >> 6] |= 1u64 << (b & 63);
                lo = lo.min(code as i64);
                hi = hi.max(code as i64);
                count += 1;
            }
        }
        if count == 0 {
            return Self {
                kind: ColTestKind::None,
                pred: Some(pred.clone()),
                ..Self::default()
            };
        }
        if count == n {
            return Self {
                kind: ColTestKind::NonNull,
                lo: 0,
                hi: (n - 1) as i64,
                pred: Some(pred.clone()),
                ..Self::default()
            };
        }
        if count == 1 {
            return Self {
                kind: ColTestKind::Range,
                lo,
                hi,
                fold,
                fold_valid: true,
                pred: Some(pred.clone()),
                ..Self::default()
            };
        }
        Self {
            kind: ColTestKind::Lut,
            lo,
            hi,
            lut,
            lut_bits: n as u32,
            fold,
            fold_valid: true,
            pred: Some(pred.clone()),
            ..Self::default()
        }
    }

    /// Evaluates the compiled test on a non-NULL key-domain integer (`sift_ctest_key`).
    #[inline]
    pub fn eval_i64(&self, key: i64) -> bool {
        match self.kind {
            ColTestKind::None | ColTestKind::IsNull => false,
            ColTestKind::NonNull | ColTestKind::NotNull | ColTestKind::Strs => true,
            ColTestKind::Range => key >= self.lo && key <= self.hi,
            ColTestKind::NRange => key < self.lo || key > self.hi,
            ColTestKind::Set => self.set.binary_search(&key).is_ok(),
            ColTestKind::NSet => self.set.binary_search(&key).is_err(),
            ColTestKind::Lut => {
                if key < 0 || (key as u64) >= u64::from(self.lut_bits) {
                    false
                } else {
                    let c = key as usize;
                    ((self.lut[c / 64] >> (c % 64)) & 1) != 0
                }
            }
        }
    }

    /// Evaluates the compiled test on a non-NULL string value.
    pub fn eval_str(&self, s: &[u8]) -> bool {
        match self.kind {
            ColTestKind::None | ColTestKind::IsNull => false,
            ColTestKind::NonNull | ColTestKind::NotNull => true,
            _ => self
                .pred
                .as_ref()
                .is_none_or(|p| str_matches_op(p.op, s, &p.vals)),
        }
    }

    /// Returns `false` only if `zone` provably contains ZERO rows satisfying this test.
    pub fn zone_may_pass(&self, zone: &ColZone, zone_set: Option<&[u64; 4]>) -> bool {
        if zone.has_ovf {
            return true;
        }
        let non_null = zone.nvals.saturating_sub(zone.nnull);
        match self.kind {
            ColTestKind::None => false,
            ColTestKind::IsNull => zone.nnull > 0,
            ColTestKind::NotNull | ColTestKind::NonNull => non_null > 0,
            ColTestKind::Range | ColTestKind::Lut => {
                if non_null == 0 {
                    return false;
                }
                if zone.inline_vals {
                    return true;
                }
                if zone.max < self.lo || zone.min > self.hi {
                    return false;
                }
                if self.fold_valid
                    && let Some(zs) = zone_set
                {
                    return (0..4).any(|i| (self.fold[i] & zs[i]) != 0);
                }
                true
            }
            ColTestKind::NRange => {
                if non_null == 0 {
                    return false;
                }
                if zone.inline_vals {
                    return true;
                }
                !(zone.min >= self.lo && zone.max <= self.hi)
            }
            ColTestKind::Set => {
                if non_null == 0 {
                    return false;
                }
                if zone.max < self.lo || zone.min > self.hi {
                    return false;
                }
                let idx = self.set.partition_point(|&k| k < zone.min);
                idx < self.set.len() && self.set[idx] <= zone.max
            }
            ColTestKind::NSet => {
                if non_null == 0 {
                    return false;
                }
                if zone.is_const && self.set.binary_search(&zone.min).is_ok() {
                    return false;
                }
                true
            }
            ColTestKind::Strs => {
                if non_null == 0 {
                    return false;
                }
                if zone.inline_vals
                    && let Some(p) = &self.pred
                    && matches!(p.op, ColOp::Eq | ColOp::Prefix)
                    && let Some(c) = p.vals.first().and_then(ColValue::as_bytes)
                {
                    let pk = str_prefix_key(c);
                    if p.op == ColOp::Eq && (pk < zone.min || pk > zone.max) {
                        return false;
                    }
                }
                true
            }
        }
    }

    /// Returns `true` iff every row in `zone` provably passes this test (for exact preagg fast-paths).
    pub fn zone_all_pass(&self, zone: &ColZone) -> bool {
        if zone.has_ovf || zone.nvals == 0 {
            return false;
        }
        match self.kind {
            ColTestKind::IsNull => zone.nnull == zone.nvals,
            ColTestKind::NotNull | ColTestKind::NonNull => zone.nnull == 0,
            ColTestKind::Range => {
                zone.nnull == 0 && !zone.inline_vals && zone.min >= self.lo && zone.max <= self.hi
            }
            ColTestKind::NRange | ColTestKind::NSet => {
                zone.nnull == 0 && !zone.inline_vals && (zone.max < self.lo || zone.min > self.hi)
            }
            ColTestKind::Set => {
                zone.nnull == 0 && zone.is_const && self.set.binary_search(&zone.min).is_ok()
            }
            ColTestKind::Lut => {
                zone.nnull == 0 && !zone.inline_vals && zone.is_const && self.eval_i64(zone.min)
            }
            _ => false,
        }
    }
}

/// Array operator element kind (`SiftArrKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ArrKind {
    Text = 1,
    Int4 = 2,
    Int8 = 3,
}

/// Deduplicated right-hand side of array `&&` / `@>` operators (`SiftArrQuery`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArrQuery {
    pub kind: ArrKind,
    pub has_null: bool,
    pub ints: Vec<i64>,
    pub texts: Vec<Vec<u8>>,
}

impl ArrQuery {
    pub fn from_ints(kind: ArrKind, vals: &[Option<i64>]) -> Self {
        let mut has_null = false;
        let mut ints = Vec::new();
        for &v in vals {
            match v {
                Some(x) => ints.push(x),
                None => has_null = true,
            }
        }
        ints.sort_unstable();
        ints.dedup();
        Self {
            kind,
            has_null,
            ints,
            texts: Vec::new(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        if self.kind == ArrKind::Text {
            self.texts.len()
        } else {
            self.ints.len()
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// List-lookup declaration (`SiftListLookupDecl` in `src/col/api/lookup_decl.h`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListLookupDecl {
    pub list_path: String,
    pub fk: String,
    pub schema: [Option<String>; 2],
    pub relation: [Option<String>; 2],
    pub entity_pk: Option<String>,
    pub entity_attr: Option<String>,
    pub lk_attr: Option<String>,
    pub key: [Option<String>; 2],
    pub raw: [Option<String>; 2],
    pub out: [Option<String>; 2],
    pub where_clause: Option<String>,
    pub bypass: Option<String>,
}

/// Parses a `list_path.fk -> table(key)` lookup spec fragment.
pub fn parse_list_lookup_decl(spec: &str) -> Result<ListLookupDecl, SiftError> {
    let s = spec.trim();
    let Some((lhs, rhs)) = s.split_once("->") else {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid list lookup declaration \"{s}\": missing '->'"),
        });
    };
    let lhs = lhs.trim();
    let (list_path, fk) = lhs
        .rsplit_once('.')
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("invalid list lookup left-hand side \"{lhs}\": expected list_path.fk"),
        })?;
    let rhs = rhs.trim();
    let (tbl_part, rest) = rhs.split_once('(').ok_or_else(|| SiftError::InvalidParam {
        msg: format!("invalid list lookup target \"{rhs}\": missing '(key)'"),
    })?;
    let key = rest
        .strip_suffix(')')
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("invalid list lookup target \"{rhs}\": missing ')'"),
        })?
        .trim();
    let (schema0, rel0) = match tbl_part.trim().split_once('.') {
        Some((sc, rel)) => (Some(sc.trim().to_owned()), rel.trim().to_owned()),
        None => (None, tbl_part.trim().to_owned()),
    };
    if list_path.trim().is_empty() || fk.trim().is_empty() || rel0.is_empty() || key.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: format!("incomplete list lookup declaration \"{s}\""),
        });
    }
    Ok(ListLookupDecl {
        list_path: list_path.trim().to_owned(),
        fk: fk.trim().to_owned(),
        schema: [schema0, None],
        relation: [Some(rel0), None],
        key: [Some(key.to_owned()), None],
        ..ListLookupDecl::default()
    })
}
