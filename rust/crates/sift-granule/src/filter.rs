//! Granule-level compressed filter predicate compilation, dictionary/FSST
//! caches, and top-level dispatch (`src/col/granule/filter.c`).

use sift_codec::f8_key;
use sift_host::{Host, SiftError};
use sift_sketches::bitscatter::scatter_valid;

use crate::cfilt::{CFILT_DENSE_WORDS, CfKind, CfStats, CfTest, CfiltMask, clear_tail_slice};
use crate::dec::{GranuleView, OpenedChunk};
pub(crate) use crate::filter_cache::eval_str_pred_single;
pub use crate::filter_cache::{DictPredCache, FsstPredCache};
use crate::filter_eval::{dict_dense, fsst_dense, numeric_dense, str_slab_dense};
use crate::{
    CENC_DICT_CODE, CENC_STR_FSST, CHUNK_ALL_NULL, CHUNK_ELEMS, CHUNK_HAS_KINDS,
    CHUNK_HAS_OVERFLOW, ENC_KEY_ALL_ABSENT, ENC_KEY_ALL_PRESENT, ENC_KEY_ANY, ENC_KEY_EQ_VALID,
    KeyPresentMode, bit_words, corrupt, read_u16_le,
};

/// Result of granule compressed filter pushdown (`SiftCfiltResult`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CfiltResult {
    AllFalse,
    AllTrue,
    Bits,
    Unsupported,
}

/// Column physical storage domain (`SiftColStore`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColStore {
    Int,
    F4,
    F8,
    Str,
}

/// Column definition metadata for predicate compilation (`SiftColDef`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ColDef {
    pub store: ColStore,
    pub parent: i32,
    pub lane: u8,
    pub wide: bool,
}

impl ColDef {
    #[inline]
    pub const fn simple(store: ColStore) -> Self {
        Self {
            store,
            parent: -1,
            lane: 0,
            wide: false,
        }
    }
}

/// Predicate operator (`SiftColOp`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    IsNull,
    IsNotNull,
    KeyExists,
    Prefix,
    Suffix,
    Contains,
    NotContains,
    IContains,
    Like,
    ILike,
    IEq,
    IIn,
}

/// Typed predicate literal (`SiftColValue`).
#[derive(Clone, Debug, PartialEq)]
pub enum PredVal {
    Int(i64),
    Float(f64),
    Str(Vec<u8>),
}

impl PredVal {
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Float(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Str(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

/// Column predicate (`SiftColPred`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColPred {
    pub col: usize,
    pub op: ColOp,
    pub vals: Vec<PredVal>,
    pub utf8_ic: bool,
}

impl ColPred {
    pub fn int_op(col: usize, op: ColOp, val: i64) -> Self {
        Self {
            col,
            op,
            vals: vec![PredVal::Int(val)],
            utf8_ic: false,
        }
    }

    pub fn int_set(col: usize, op: ColOp, vals: &[i64]) -> Self {
        Self {
            col,
            op,
            vals: vals.iter().copied().map(PredVal::Int).collect(),
            utf8_ic: false,
        }
    }

    pub fn float_op(col: usize, op: ColOp, val: f64) -> Self {
        Self {
            col,
            op,
            vals: vec![PredVal::Float(val)],
            utf8_ic: false,
        }
    }

    pub fn float_set(col: usize, op: ColOp, vals: &[f64]) -> Self {
        Self {
            col,
            op,
            vals: vals.iter().copied().map(PredVal::Float).collect(),
            utf8_ic: false,
        }
    }

    pub fn str_op(col: usize, op: ColOp, val: &[u8]) -> Self {
        Self {
            col,
            op,
            vals: vec![PredVal::Str(val.to_vec())],
            utf8_ic: false,
        }
    }

    pub fn str_set(col: usize, op: ColOp, vals: &[&[u8]]) -> Self {
        Self {
            col,
            op,
            vals: vals.iter().map(|s| PredVal::Str(s.to_vec())).collect(),
            utf8_ic: false,
        }
    }

    pub fn is_null(col: usize) -> Self {
        Self {
            col,
            op: ColOp::IsNull,
            vals: Vec::new(),
            utf8_ic: false,
        }
    }

    pub fn is_not_null(col: usize) -> Self {
        Self {
            col,
            op: ColOp::IsNotNull,
            vals: Vec::new(),
            utf8_ic: false,
        }
    }

    pub fn key_exists(col: usize) -> Self {
        Self {
            col,
            op: ColOp::KeyExists,
            vals: Vec::new(),
            utf8_ic: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct OwnedNumTest {
    kind: CfKind,
    lo: i64,
    hi: i64,
    set: Vec<i64>,
}

impl OwnedNumTest {
    pub(crate) fn as_cf_test(&self) -> CfTest<'_> {
        CfTest {
            kind: self.kind,
            lo: self.lo,
            hi: self.hi,
            set: &self.set,
            member: &[],
            nmember: 0,
        }
    }
}

/// Compiled compressed-filter predicate (`SiftCfiltPred`).
#[derive(Clone, Debug)]
pub struct CfiltPred<'a> {
    pub def: ColDef,
    pub pred: &'a ColPred,
    pub nulltest: bool,
    pub key_exists: bool,
    pub numeric: bool,
    pub(crate) num_test: Option<OwnedNumTest>,
    pub str_pred: bool,
    pub part_dict: Option<&'a DictPredCache>,
    pub part_fsst: Option<&'a FsstPredCache>,
}

fn compile_numeric_test(def: ColDef, p: &ColPred) -> Option<OwnedNumTest> {
    let to_key = |v: &PredVal| -> Option<i64> {
        match def.store {
            ColStore::Int => v.as_i64(),
            ColStore::F4 => {
                let f = v.as_f64()?;
                if f.is_nan() {
                    return None;
                }
                Some(f8_key(f64::from(f as f32)))
            }
            ColStore::F8 => {
                let f = v.as_f64()?;
                if f.is_nan() {
                    return None;
                }
                Some(f8_key(f))
            }
            ColStore::Str => None,
        }
    };
    let (kind, lo, hi, mut set) = match p.op {
        ColOp::Eq | ColOp::Ne => {
            let k = to_key(p.vals.first()?)?;
            let kind = if matches!(p.op, ColOp::Eq) {
                CfKind::Range
            } else {
                CfKind::NotRange
            };
            (kind, k, k, Vec::new())
        }
        ColOp::Lt => {
            let k = to_key(p.vals.first()?)?;
            if k == i64::MIN {
                (CfKind::None, 0, -1, Vec::new())
            } else {
                (CfKind::Range, i64::MIN, k - 1, Vec::new())
            }
        }
        ColOp::Le => {
            let k = to_key(p.vals.first()?)?;
            (CfKind::Range, i64::MIN, k, Vec::new())
        }
        ColOp::Gt => {
            let k = to_key(p.vals.first()?)?;
            if k == i64::MAX {
                (CfKind::None, 0, -1, Vec::new())
            } else {
                (CfKind::Range, k + 1, i64::MAX, Vec::new())
            }
        }
        ColOp::Ge => {
            let k = to_key(p.vals.first()?)?;
            (CfKind::Range, k, i64::MAX, Vec::new())
        }
        ColOp::In | ColOp::NotIn => {
            let mut keys = Vec::with_capacity(p.vals.len());
            for v in &p.vals {
                keys.push(to_key(v)?);
            }
            keys.sort_unstable();
            keys.dedup();
            if keys.is_empty() {
                let k = if p.op == ColOp::In {
                    CfKind::None
                } else {
                    CfKind::All
                };
                (k, 0, -1, Vec::new())
            } else {
                let k = if p.op == ColOp::In {
                    CfKind::Set
                } else {
                    CfKind::NotSet
                };
                (k, 0, 0, keys)
            }
        }
        _ => return None,
    };
    if matches!(def.store, ColStore::F4 | ColStore::F8) {
        match p.op {
            ColOp::Eq | ColOp::Ne if p.vals.first().and_then(PredVal::as_f64) == Some(0.0) => {
                return Some(OwnedNumTest {
                    kind,
                    lo: f8_key(-0.0),
                    hi: f8_key(0.0),
                    set: Vec::new(),
                });
            }
            ColOp::Lt if p.vals.first().and_then(PredVal::as_f64) == Some(0.0) => {
                return Some(OwnedNumTest {
                    kind: CfKind::Range,
                    lo: i64::MIN,
                    hi: f8_key(-0.0) - 1,
                    set: Vec::new(),
                });
            }
            ColOp::Ge if p.vals.first().and_then(PredVal::as_f64) == Some(0.0) => {
                return Some(OwnedNumTest {
                    kind: CfKind::Range,
                    lo: f8_key(-0.0),
                    hi: i64::MAX,
                    set: Vec::new(),
                });
            }
            ColOp::In | ColOp::NotIn
                if set.binary_search(&f8_key(0.0)).is_ok()
                    || set.binary_search(&f8_key(-0.0)).is_ok() =>
            {
                set.push(f8_key(-0.0));
                set.push(f8_key(0.0));
                set.sort_unstable();
                set.dedup();
            }
            _ => {}
        }
    }
    Some(OwnedNumTest { kind, lo, hi, set })
}

/// Compiles a predicate for granule compressed filter pushdown (`sift_cfilt_compile`).
pub fn compile_cfilt<'a>(
    def: ColDef,
    pred: &'a ColPred,
    part_dict: Option<&'a DictPredCache>,
    part_fsst: Option<&'a FsstPredCache>,
) -> Option<CfiltPred<'a>> {
    if def.parent >= 0 || def.lane > 0 {
        return None;
    }
    if pred.op == ColOp::KeyExists {
        return Some(CfiltPred {
            def,
            pred,
            nulltest: false,
            key_exists: true,
            numeric: false,
            num_test: None,
            str_pred: false,
            part_dict,
            part_fsst,
        });
    }
    if def.wide {
        return None;
    }
    if matches!(pred.op, ColOp::IsNull | ColOp::IsNotNull) {
        return Some(CfiltPred {
            def,
            pred,
            nulltest: true,
            key_exists: false,
            numeric: false,
            num_test: None,
            str_pred: false,
            part_dict,
            part_fsst,
        });
    }
    if matches!(def.store, ColStore::Int | ColStore::F4 | ColStore::F8) {
        let num_test = compile_numeric_test(def, pred)?;
        return Some(CfiltPred {
            def,
            pred,
            nulltest: false,
            key_exists: false,
            numeric: true,
            num_test: Some(num_test),
            str_pred: false,
            part_dict,
            part_fsst,
        });
    }
    if def.store == ColStore::Str {
        return Some(CfiltPred {
            def,
            pred,
            nulltest: false,
            key_exists: false,
            numeric: false,
            num_test: None,
            str_pred: true,
            part_dict,
            part_fsst,
        });
    }
    None
}

fn validity_to_words(c: &OpenedChunk<'_>, out: &mut [u64]) {
    let nw = bit_words(c.nrows);
    out[..nw].fill(0);
    if let Some(bm) = c.validity() {
        let nbytes = c.nrows.div_ceil(8);
        for (i, &b) in bm.iter().take(nbytes).enumerate() {
            out[i >> 3] |= u64::from(b) << (8 * (i & 7));
        }
        clear_tail_slice(out, c.nrows);
    } else {
        for w in out.iter_mut().take(nw) {
            *w = u64::MAX;
        }
        clear_tail_slice(out, c.nrows);
    }
}

fn dense_live_make(c: &OpenedChunk<'_>, live: &[u64], dense_live: &mut [u64]) -> usize {
    let nw = bit_words(c.nrows);
    dense_live.fill(0);
    if c.validity().is_none() {
        dense_live[..nw].copy_from_slice(&live[..nw]);
        clear_tail_slice(dense_live, c.nrows);
        return dense_live[..nw]
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum();
    }
    let mut valid = [0u64; CFILT_DENSE_WORDS];
    validity_to_words(c, &mut valid);
    let mut n = 0usize;
    let mut rank = 0usize;
    for w in 0..nw {
        let mut bits = live[w] & valid[w];
        while bits != 0 {
            let b = bits.trailing_zeros();
            bits &= bits - 1;
            let pre_mask = if b == 0 { 0 } else { (1u64 << b) - 1 };
            let k = rank + (valid[w] & pre_mask).count_ones() as usize;
            dense_live[k >> 6] |= 1u64 << (k & 63);
            n += 1;
        }
        rank += valid[w].count_ones() as usize;
    }
    n
}

fn key_exists_rows(c: &OpenedChunk<'_>, out: &mut CfiltMask) -> Result<CfiltResult, SiftError> {
    let enc = c.cref.enc;
    if (enc & ENC_KEY_ANY) == 0 {
        return Ok(CfiltResult::Unsupported);
    }
    if (enc & ENC_KEY_ALL_ABSENT) != 0 {
        return Ok(CfiltResult::AllFalse);
    }
    if (enc & ENC_KEY_ALL_PRESENT) != 0 {
        return Ok(CfiltResult::AllTrue);
    }
    let nrows = c.nrows;
    let nw = bit_words(nrows);
    out.clear();
    if (enc & ENC_KEY_EQ_VALID) != 0 {
        if c.validity().is_none() {
            return Ok(CfiltResult::AllTrue);
        }
        validity_to_words(c, out.as_mut_slice());
    } else if let Some(kh) = c.keyp_hdr {
        if kh.npresent == 0 {
            return Ok(CfiltResult::AllFalse);
        }
        if kh.npresent as usize == nrows {
            return Ok(CfiltResult::AllTrue);
        }
        let data = c
            .keyp_data()
            .ok_or_else(|| corrupt("missing key-present mask data"))?;
        let mode =
            KeyPresentMode::from_u16(kh.mode).ok_or_else(|| corrupt("unknown key-present mode"))?;
        match mode {
            KeyPresentMode::Bitmap => {
                let nbytes = nrows.div_ceil(8);
                for (i, &b) in data.iter().take(nbytes).enumerate() {
                    out.as_mut_slice()[i >> 3] |= u64::from(b) << (8 * (i & 7));
                }
            }
            KeyPresentMode::Array16 => {
                for i in 0..usize::from(kh.count) {
                    let r = usize::from(read_u16_le(data, i * 2)?);
                    if r < nrows {
                        out.set(r);
                    }
                }
            }
            KeyPresentMode::NegArray16 => {
                for w in out.as_mut_slice().iter_mut().take(nw) {
                    *w = u64::MAX;
                }
                for i in 0..usize::from(kh.count) {
                    let r = usize::from(read_u16_le(data, i * 2)?);
                    if r < nrows {
                        out.as_mut_slice()[r >> 6] &= !(1u64 << (r & 63));
                    }
                }
            }
        }
        out.clear_tail(nrows);
    } else {
        return Ok(CfiltResult::Unsupported);
    }
    let hits = out.count(nrows);
    Ok(if hits == 0 {
        CfiltResult::AllFalse
    } else if hits == nrows {
        CfiltResult::AllTrue
    } else {
        CfiltResult::Bits
    })
}

fn live_is_empty(live: &[u64], nrows: usize) -> bool {
    let nw = bit_words(nrows);
    for (w, &word) in live.iter().take(nw).enumerate() {
        let masked = if w + 1 == nw && (nrows & 63) != 0 {
            word & ((1u64 << (nrows & 63)) - 1)
        } else {
            word
        };
        if masked != 0 {
            return false;
        }
    }
    true
}

/// Extended compressed filter over a granule (`sift_granule_filter_ex`).
#[allow(clippy::too_many_arguments)]
pub fn granule_filter_ex<H: Host>(
    view: &GranuleView<'_>,
    cp: &CfiltPred<'_>,
    live: Option<&[u64]>,
    out_mask: &mut CfiltMask,
    recheck_mask: Option<&mut CfiltMask>,
    has_recheck: &mut bool,
    mut stats: Option<&mut CfStats>,
    host: &H,
) -> Result<CfiltResult, SiftError> {
    *has_recheck = false;
    let col = cp.pred.col;
    if col >= view.ncols() {
        return Ok(CfiltResult::Unsupported);
    }
    let cref = view.col_ref(col)?;
    if !cp.key_exists && (cref.flags & (CHUNK_HAS_OVERFLOW | CHUNK_HAS_KINDS | CHUNK_ELEMS)) != 0 {
        return Ok(CfiltResult::Unsupported);
    }
    let c = view.open_col(col, host)?;
    let nrows = c.nrows;
    if let Some(l) = live
        && live_is_empty(l, nrows)
    {
        if let Some(st) = stats.as_deref_mut() {
            st.empty_mask_evals += 1;
        }
        return Ok(CfiltResult::AllFalse);
    }
    if cp.key_exists {
        return key_exists_rows(&c, out_mask);
    }
    if (c.cref.flags & CHUNK_ALL_NULL) != 0 {
        return Ok(if cp.pred.op == ColOp::IsNull {
            CfiltResult::AllTrue
        } else {
            CfiltResult::AllFalse
        });
    }
    if cp.nulltest {
        let want_null = cp.pred.op == ColOp::IsNull;
        if c.validity().is_none() {
            return Ok(if want_null {
                CfiltResult::AllFalse
            } else {
                CfiltResult::AllTrue
            });
        }
        out_mask.clear();
        validity_to_words(&c, out_mask.as_mut_slice());
        if want_null {
            out_mask.invert(nrows);
        }
        return Ok(CfiltResult::Bits);
    }

    let mut dense = [0u64; CFILT_DENSE_WORDS];
    let mut recheck_dense = [0u64; CFILT_DENSE_WORDS];
    let mut dense_live = [0u64; CFILT_DENSE_WORDS];
    let (dl, live_nn) = if let Some(l) = live {
        let n = dense_live_make(&c, l, &mut dense_live);
        if n == 0 {
            return Ok(CfiltResult::AllFalse);
        }
        if n < c.nnonnull {
            (Some(&dense_live[..]), n)
        } else {
            (None, c.nnonnull)
        }
    } else {
        (None, c.nnonnull)
    };

    let rc_opt = if recheck_mask.is_some() {
        Some(&mut recheck_dense[..])
    } else {
        None
    };

    let res = if cp.numeric {
        numeric_dense(cp, &c, dl, live_nn, &mut dense, stats, host)?
    } else if c.enc == CENC_DICT_CODE {
        dict_dense(
            cp,
            &c,
            dl,
            live_nn,
            &mut dense,
            rc_opt,
            has_recheck,
            stats,
            host,
        )?
    } else if c.enc == CENC_STR_FSST {
        let r = fsst_dense(cp, &c, dl, live_nn, &mut dense, host)?;
        if r == CfiltResult::Unsupported {
            str_slab_dense(
                cp,
                &c,
                dl,
                live_nn,
                &mut dense,
                rc_opt,
                has_recheck,
                stats,
                host,
            )?
        } else {
            r
        }
    } else {
        str_slab_dense(
            cp,
            &c,
            dl,
            live_nn,
            &mut dense,
            rc_opt,
            has_recheck,
            stats,
            host,
        )?
    };

    match res {
        CfiltResult::Unsupported | CfiltResult::AllFalse => Ok(res),
        CfiltResult::AllTrue => {
            if c.validity().is_none() {
                Ok(CfiltResult::AllTrue)
            } else {
                out_mask.clear();
                validity_to_words(&c, out_mask.as_mut_slice());
                Ok(CfiltResult::Bits)
            }
        }
        CfiltResult::Bits => {
            let nw = bit_words(nrows);
            out_mask.clear();
            if c.validity().is_none() {
                out_mask.as_mut_slice()[..nw].copy_from_slice(&dense[..nw]);
                if *has_recheck && let Some(rc_out) = recheck_mask {
                    rc_out.clear();
                    rc_out.as_mut_slice()[..nw].copy_from_slice(&recheck_dense[..nw]);
                }
            } else {
                let mut valid = [0u64; CFILT_DENSE_WORDS];
                validity_to_words(&c, &mut valid);
                scatter_valid(
                    &mut out_mask.as_mut_slice()[..nw],
                    &dense[..bit_words(c.nnonnull)],
                    &valid[..nw],
                    nrows,
                )?;
                if *has_recheck && let Some(rc_out) = recheck_mask {
                    rc_out.clear();
                    scatter_valid(
                        &mut rc_out.as_mut_slice()[..nw],
                        &recheck_dense[..bit_words(c.nnonnull)],
                        &valid[..nw],
                        nrows,
                    )?;
                }
            }
            Ok(CfiltResult::Bits)
        }
    }
}

/// Compressed filter over a granule without a live mask (`sift_granule_filter_compressed`).
pub fn granule_filter_compressed<H: Host>(
    view: &GranuleView<'_>,
    cp: &CfiltPred<'_>,
    out_mask: &mut CfiltMask,
    stats: Option<&mut CfStats>,
    host: &H,
) -> Result<CfiltResult, SiftError> {
    let mut has_recheck = false;
    granule_filter_ex(
        view,
        cp,
        None,
        out_mask,
        None,
        &mut has_recheck,
        stats,
        host,
    )
}

/// Compressed filter over a granule with a live mask (`sift_granule_filter_compressed_live`).
pub fn granule_filter_compressed_live<H: Host>(
    view: &GranuleView<'_>,
    cp: &CfiltPred<'_>,
    live: Option<&[u64]>,
    out_mask: &mut CfiltMask,
    stats: Option<&mut CfStats>,
    host: &H,
) -> Result<CfiltResult, SiftError> {
    let mut has_recheck = false;
    granule_filter_ex(
        view,
        cp,
        live,
        out_mask,
        None,
        &mut has_recheck,
        stats,
        host,
    )
}
