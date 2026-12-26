//! `LATERAL` Array / JSONB Unnest Pull Engine (`src/col/f2/agg/unnest/*`).
//!
//! Covers:
//! - Pull-based `LATERAL` unnest expanding `(parent_row, element_idx)` pairs into
//!   `<= 2048`-row batches fed directly into `sift_agg_group::AggGroup`
//! - Dictionary bitmask element tests (`DictBitmaskTest`, O(1) bit probe per code)
//! - Fused multi-arm unnest & two-stream unnest ([`arms`]).

pub mod arms;
pub mod dict_pair;
pub mod exec;
pub mod parallel_streams;
pub mod two_stream_exec;

pub use arms::{
    FusedUnnestArm, FusedUnnestStats, TwoStreamBatch, TwoStreamRowStats, run_fused_unnest_arms,
    run_two_stream_unnest,
};

use sift_agg_group::AggGroup;
use sift_host::{Host, SiftError};
use sift_vec::{
    BatchCol, BatchSel, BitMask2048, ColData, ColVec, OwnedDict, ScanBatch, VEC_LEN, Validity,
};

/// O(1) dictionary-code bitmask test for string element predicates (`unnest/dict_map.c`, `xtest.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DictBitmaskTest {
    words: Vec<u64>,
    negated: bool,
    match_count: usize,
}

impl DictBitmaskTest {
    /// Builds a bitmask over `dict` setting bit `code` for every entry whose bytes
    /// appear in `targets` (or its complement when `negated` is `true`).
    pub fn from_dict_matches(dict: &OwnedDict, targets: &[&[u8]], negated: bool) -> Self {
        let n = dict.len();
        let mut words = vec![0u64; n.div_ceil(64)];
        let mut match_count = 0usize;
        let view = dict.as_view();
        for code in 0..n {
            if let Some(entry) = view.get(code as u32) {
                let hit = targets.contains(&entry);
                let pass = if negated { !hit } else { hit };
                if pass {
                    words[code >> 6] |= 1u64 << (code & 63);
                    match_count += 1;
                }
            }
        }
        Self {
            words,
            negated,
            match_count,
        }
    }

    /// O(1) membership test for a dictionary code.
    #[inline]
    pub fn matches_code(&self, code: u32) -> bool {
        let idx = code as usize;
        match self.words.get(idx >> 6) {
            Some(&w) => ((w >> (idx & 63)) & 1) != 0,
            None => self.negated,
        }
    }

    #[inline]
    pub const fn is_always_false(&self) -> bool {
        self.match_count == 0
    }
}

/// Element-level predicate applied during `LATERAL` unnest expansion (`unnest/where.c`).
#[derive(Clone, Debug)]
pub enum UnnestElemPred {
    DictMask(DictBitmaskTest),
    IntEq(i64),
    IntRange { lo: i64, hi: i64 },
}

impl UnnestElemPred {
    #[inline]
    pub fn matches(&self, val_i64: Option<i64>, dict_code: Option<u32>) -> bool {
        match self {
            Self::DictMask(bm) => dict_code.is_some_and(|c| bm.matches_code(c)),
            Self::IntEq(target) => val_i64 == Some(*target),
            Self::IntRange { lo, hi } => val_i64.is_some_and(|v| v >= *lo && v <= *hi),
        }
    }
}

/// Flattened columnar storage for one `LATERAL` array/JSONB element stream over
/// `parent_rows` fact rows (`UnStream`).
#[derive(Clone, Debug)]
pub struct UnnestArrayBatch {
    /// Parent fact-row keys (`len == n_parent_rows`).
    pub parent_keys: Vec<i64>,
    /// Parent fact-row measure (`len == n_parent_rows`).
    pub parent_vals: Vec<i64>,
    /// Offsets into element arrays (`len == n_parent_rows + 1`).
    pub elem_offsets: Vec<usize>,
    /// Element integer values or dictionary codes (`len == elem_offsets[n_parent_rows]`).
    pub elem_vals: Vec<Option<i64>>,
    /// Optional dictionary codes for string elements (same length as `elem_vals`).
    pub elem_dict_codes: Option<Vec<Option<u32>>>,
}

impl UnnestArrayBatch {
    #[inline]
    pub fn n_parents(&self) -> usize {
        self.parent_keys.len()
    }

    #[inline]
    pub fn elem_range(&self, parent_row: usize) -> core::ops::Range<usize> {
        self.elem_offsets[parent_row]..self.elem_offsets[parent_row + 1]
    }
}

/// Statistics produced by [`pull_unnest_into_group`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UnnestStats {
    pub parent_rows_seen: u64,
    pub elems_seen: u64,
    pub pairs_emitted: u64,
    pub batches_fed: u64,
}

/// Pulls `(parent_key, elem_val, parent_val)` pairs from `batch`, filters elements
/// via optional `pred` (including O(1) [`DictBitmaskTest`]), and folds `<= 2048`-pair
/// batches into `group` (`unnest/run.c`, `unnest/emit.c`).
///
/// Output batch column layout:
/// - col 0: `parent_key` (`i64`)
/// - col 1: `elem_val` (`i64`, nullable)
/// - col 2: `parent_val` (`i64`)
pub fn pull_unnest_into_group<H: Host>(
    host: &H,
    batch: &UnnestArrayBatch,
    parent_sel: Option<&[usize]>,
    pred: Option<&UnnestElemPred>,
    group: &mut AggGroup,
) -> Result<UnnestStats, SiftError> {
    let mut stats = UnnestStats::default();
    if let Some(UnnestElemPred::DictMask(bm)) = pred
        && bm.is_always_false()
    {
        return Ok(stats);
    }

    let mut out_pkey = Vec::with_capacity(VEC_LEN);
    let mut out_eval = Vec::with_capacity(VEC_LEN);
    let mut out_eval_valid = BitMask2048::ZERO;
    let mut out_eval_has_null = false;
    let mut out_pval = Vec::with_capacity(VEC_LEN);

    let mut flush = |pk: &mut Vec<i64>,
                     ev: &mut Vec<i64>,
                     ev_vm: &mut BitMask2048,
                     ev_null: &mut bool,
                     pv: &mut Vec<i64>,
                     st: &mut UnnestStats|
     -> Result<(), SiftError> {
        let n = pk.len();
        if n == 0 {
            return Ok(());
        }
        let n16 = n as u16;
        let eval_valid = if *ev_null {
            Validity::Bitmap(&ev_vm.words)
        } else {
            Validity::AllValid
        };
        let mut sb = ScanBatch::new(
            BatchSel::all(n16),
            vec![
                BatchCol::ready(ColVec::all_valid(ColData::I64(pk.as_slice()), n16)),
                BatchCol::ready(ColVec::new(ColData::I64(ev.as_slice()), eval_valid, n16)),
                BatchCol::ready(ColVec::all_valid(ColData::I64(pv.as_slice()), n16)),
            ],
        );
        group.update(host, &mut sb, |_, _| {
            Err(SiftError::Invariant {
                msg: "unexpected elided column in unnest batch".to_owned(),
            })
        })?;
        st.pairs_emitted += n as u64;
        st.batches_fed += 1;
        pk.clear();
        ev.clear();
        *ev_vm = BitMask2048::ZERO;
        *ev_null = false;
        pv.clear();
        Ok(())
    };

    let n_parents = batch.n_parents();
    let iter_len = parent_sel.map_or(n_parents, <[usize]>::len);
    for idx in 0..iter_len {
        let p = parent_sel.map_or(idx, |s| s[idx]);
        if p >= n_parents {
            continue;
        }
        stats.parent_rows_seen += 1;
        let pk = batch.parent_keys[p];
        let pv = batch.parent_vals[p];

        for e in batch.elem_range(p) {
            stats.elems_seen += 1;
            let ev = batch.elem_vals[e];
            let dc = batch.elem_dict_codes.as_ref().and_then(|c| c[e]);
            if let Some(pr) = pred
                && !pr.matches(ev, dc)
            {
                continue;
            }
            let pos = out_pkey.len();
            out_pkey.push(pk);
            match ev {
                Some(v) => {
                    out_eval.push(v);
                    out_eval_valid.set(pos);
                }
                None => {
                    out_eval.push(0);
                    out_eval_has_null = true;
                }
            }
            out_pval.push(pv);
            if out_pkey.len() == VEC_LEN {
                flush(
                    &mut out_pkey,
                    &mut out_eval,
                    &mut out_eval_valid,
                    &mut out_eval_has_null,
                    &mut out_pval,
                    &mut stats,
                )?;
            }
        }
    }

    flush(
        &mut out_pkey,
        &mut out_eval,
        &mut out_eval_valid,
        &mut out_eval_has_null,
        &mut out_pval,
        &mut stats,
    )?;
    Ok(stats)
}

pub use parallel_streams as r3_exec;
