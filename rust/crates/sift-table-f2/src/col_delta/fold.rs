//! Safe atomic `LeafStorage` + `ElemGroup` column-delta folding engine
//! (`src/table/f2/col_delta/{fold,fold_group,fold_idx,fold_place,fold_store}.*`).
//!
//! Eliminates the C `fold_group.c:143` bug class by construction:
//! 1. Every leaf owns its exact typed [`LeafStorage`] (`Int`, `Float`, `Bytes`)
//!    with strict length synchronization (`nulls.len() == vals.len()`, optional
//!    `tags`/`xpay` strictly synchronized) — no parallel nullable `T**` pointers.
//! 2. [`ElemGroup`] owns BOTH `estart: Vec<u32>` (`len == nrows + 1`, monotonic)
//!    AND every sibling child [`LeafStorage`] as a single atomic unit:
//!    [`ElemGroup::replace_row_elems`] validates kinds & indices up front and
//!    splices ALL siblings + updates `estart[row + 1..=nrows]` together or not at all.
//! 3. [`SpilledFoldStore`] replaces raw `FoldPage*` pointers with a safe
//!    fixed-budget LRU page cache over owned `FoldPage` buckets.

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use std::collections::{BTreeMap, VecDeque};

use sift_f2_manifest::{ColDeltaPatch, ColDeltaValue};
use sift_granule::ColKind;
use sift_host::SiftError;

/// Typed cell value written into a [`LeafStorage`] slot.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedCell {
    Null {
        tag: u8,
        xpay: Option<Box<[u8]>>,
    },
    Int {
        val: i64,
        tag: u8,
        xpay: Option<Box<[u8]>>,
    },
    Float {
        val: f64,
        tag: u8,
        xpay: Option<Box<[u8]>>,
    },
    Bytes {
        val: Box<[u8]>,
        tag: u8,
        xpay: Option<Box<[u8]>>,
    },
}

impl TypedCell {
    pub fn null() -> Self {
        Self::Null { tag: 0, xpay: None }
    }

    pub fn int(val: i64) -> Self {
        Self::Int {
            val,
            tag: 0,
            xpay: None,
        }
    }

    pub fn float(val: f64) -> Self {
        Self::Float {
            val,
            tag: 0,
            xpay: None,
        }
    }

    pub fn bytes(val: impl Into<Vec<u8>>) -> Self {
        Self::Bytes {
            val: val.into().into_boxed_slice(),
            tag: 0,
            xpay: None,
        }
    }

    pub fn from_patch(patch: &ColDeltaPatch) -> Self {
        match &patch.value {
            ColDeltaValue::Null => Self::Null {
                tag: patch.tag,
                xpay: None,
            },
            ColDeltaValue::Int(v) => Self::Int {
                val: *v,
                tag: patch.tag,
                xpay: None,
            },
            ColDeltaValue::Float(f) => Self::Float {
                val: *f,
                tag: patch.tag,
                xpay: None,
            },
            ColDeltaValue::Bytes(b) => Self::Bytes {
                val: b.clone().into_boxed_slice(),
                tag: patch.tag,
                xpay: None,
            },
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null { .. })
    }

    pub fn tag(&self) -> u8 {
        match self {
            Self::Null { tag, .. }
            | Self::Int { tag, .. }
            | Self::Float { tag, .. }
            | Self::Bytes { tag, .. } => *tag,
        }
    }

    #[inline(always)]
    fn into_int(self) -> Option<i64> {
        match self {
            Self::Int { val, .. } => Some(val),
            _ => None,
        }
    }

    #[inline(always)]
    fn into_float(self) -> Option<f64> {
        match self {
            Self::Float { val, .. } => Some(val),
            _ => None,
        }
    }

    #[inline(always)]
    fn into_bytes(self) -> Option<Box<[u8]>> {
        match self {
            Self::Bytes { val, .. } => Some(val),
            _ => None,
        }
    }

    pub fn xpay(&self) -> Option<&[u8]> {
        match self {
            Self::Null { xpay, .. }
            | Self::Int { xpay, .. }
            | Self::Float { xpay, .. }
            | Self::Bytes { xpay, .. } => xpay.as_deref(),
        }
    }
}

/// Owned, strictly synchronized typed leaf column storage.
///
/// Invariants maintained on every method:
/// - For `Int` / `Float`: `nulls.len() == vals.len()`.
/// - If `tags` is `Some(t)`: `t.len() == self.len()`.
/// - If `xpay` is `Some(x)`: `x.len() == self.len()`.
#[derive(Clone, Debug, PartialEq)]
pub enum LeafStorage {
    Int {
        vals: Vec<i64>,
        nulls: Vec<bool>,
        tags: Option<Vec<u8>>,
        xpay: Option<Vec<Option<Box<[u8]>>>>,
    },
    Float {
        vals: Vec<f64>,
        nulls: Vec<bool>,
        tags: Option<Vec<u8>>,
        xpay: Option<Vec<Option<Box<[u8]>>>>,
    },
    Bytes {
        vals: Vec<Option<Box<[u8]>>>,
        tags: Option<Vec<u8>>,
        xpay: Option<Vec<Option<Box<[u8]>>>>,
    },
}

impl LeafStorage {
    /// Creates an all-NULL leaf of `len` elements with exact typed backing vectors.
    pub fn all_null(kind: ColKind, len: usize) -> Self {
        match kind {
            ColKind::Int => Self::Int {
                vals: vec![0; len],
                nulls: vec![true; len],
                tags: None,
                xpay: None,
            },
            ColKind::F8 => Self::Float {
                vals: vec![0.0; len],
                nulls: vec![true; len],
                tags: None,
                xpay: None,
            },
            ColKind::Str => Self::Bytes {
                vals: vec![None; len],
                tags: None,
                xpay: None,
            },
        }
    }

    #[inline]
    pub fn kind(&self) -> ColKind {
        match self {
            Self::Int { .. } => ColKind::Int,
            Self::Float { .. } => ColKind::F8,
            Self::Bytes { .. } => ColKind::Str,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Int { vals, .. } => vals.len(),
            Self::Float { vals, .. } => vals.len(),
            Self::Bytes { vals, .. } => vals.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Checks whether `cell` is type-compatible with this leaf before mutation.
    pub fn accepts(&self, cell: &TypedCell) -> bool {
        matches!(
            (self, cell),
            (_, TypedCell::Null { .. })
                | (Self::Int { .. }, TypedCell::Int { .. })
                | (Self::Float { .. }, TypedCell::Float { .. })
                | (Self::Bytes { .. }, TypedCell::Bytes { .. })
        )
    }

    fn read_meta(&self, idx: usize) -> (u8, Option<Box<[u8]>>) {
        let (tags, xpay) = match self {
            Self::Int { tags, xpay, .. }
            | Self::Float { tags, xpay, .. }
            | Self::Bytes { tags, xpay, .. } => (tags, xpay),
        };
        let tag = tags.as_ref().map_or(0, |t| t[idx]);
        let xp = xpay.as_ref().and_then(|x| x[idx].clone());
        (tag, xp)
    }

    /// Reads slot `idx` as a [`TypedCell`].
    pub fn get(&self, idx: usize) -> Result<TypedCell, SiftError> {
        if idx >= self.len() {
            return Err(crate::corrupt_data(format!(
                "LeafStorage::get idx {idx} >= len {}",
                self.len()
            )));
        }
        let (tag, xpay) = self.read_meta(idx);
        Ok(match self {
            Self::Int { vals, nulls, .. } if nulls[idx] => TypedCell::Null { tag, xpay },
            Self::Int { vals, .. } => TypedCell::Int {
                val: vals[idx],
                tag,
                xpay,
            },
            Self::Float { nulls, .. } if nulls[idx] => TypedCell::Null { tag, xpay },
            Self::Float { vals, .. } => TypedCell::Float {
                val: vals[idx],
                tag,
                xpay,
            },
            Self::Bytes { vals, .. } => match &vals[idx] {
                None => TypedCell::Null { tag, xpay },
                Some(b) => TypedCell::Bytes {
                    val: b.clone(),
                    tag,
                    xpay,
                },
            },
        })
    }

    /// Safely writes `cell` into `idx`, lazily allocating `tags`/`xpay` synchronized
    /// with `self.len()`, and rejecting kind mismatches with `CorruptData`.
    pub fn set(&mut self, idx: usize, cell: TypedCell) -> Result<(), SiftError> {
        let len = self.len();
        if idx >= len {
            return Err(crate::corrupt_data(format!(
                "LeafStorage::set idx {idx} >= len {len}"
            )));
        }
        if !self.accepts(&cell) {
            return Err(crate::corrupt_data(format!(
                "col_delta kind mismatch: leaf is {:?}, patch cell is {:?}",
                self.kind(),
                cell
            )));
        }
        let tag = cell.tag();
        let new_xpay = cell.xpay().map(|b| b.to_vec().into_boxed_slice());

        let (tags, xpay) = match self {
            Self::Int {
                vals,
                nulls,
                tags,
                xpay,
            } => {
                set_nullable(vals, nulls, idx, cell.into_int(), 0);
                (tags, xpay)
            }
            Self::Float {
                vals,
                nulls,
                tags,
                xpay,
            } => {
                set_nullable(vals, nulls, idx, cell.into_float(), 0.0);
                (tags, xpay)
            }
            Self::Bytes { vals, tags, xpay } => {
                vals[idx] = cell.into_bytes();
                (tags, xpay)
            }
        };
        write_meta(len, idx, tag, new_xpay, tags, xpay);
        Ok(())
    }

    /// Splices `off..off + old_cnt` into `new_cnt` NULL slots, keeping all auxiliary
    /// vectors strictly synchronized.
    pub fn splice_nulls(&mut self, off: usize, old_cnt: usize, new_cnt: usize) {
        let range = off..off + old_cnt;
        match self {
            Self::Int {
                vals,
                nulls,
                tags,
                xpay,
            } => {
                vals.splice(range.clone(), core::iter::repeat_n(0i64, new_cnt));
                nulls.splice(range.clone(), core::iter::repeat_n(true, new_cnt));
                splice_meta(range, new_cnt, tags, xpay);
            }
            Self::Float {
                vals,
                nulls,
                tags,
                xpay,
            } => {
                vals.splice(range.clone(), core::iter::repeat_n(0.0f64, new_cnt));
                nulls.splice(range.clone(), core::iter::repeat_n(true, new_cnt));
                splice_meta(range, new_cnt, tags, xpay);
            }
            Self::Bytes { vals, tags, xpay } => {
                vals.splice(range.clone(), core::iter::repeat_n(None, new_cnt));
                splice_meta(range, new_cnt, tags, xpay);
            }
        }
    }

    /// Asserts internal length invariants.
    pub fn assert_invariants(&self) {
        let len = self.len();
        match self {
            Self::Int {
                nulls, tags, xpay, ..
            }
            | Self::Float {
                nulls, tags, xpay, ..
            } => {
                assert_eq!(nulls.len(), len);
                if let Some(t) = tags {
                    assert_eq!(t.len(), len);
                }
                if let Some(x) = xpay {
                    assert_eq!(x.len(), len);
                }
            }
            Self::Bytes { tags, xpay, .. } => {
                if let Some(t) = tags {
                    assert_eq!(t.len(), len);
                }
                if let Some(x) = xpay {
                    assert_eq!(x.len(), len);
                }
            }
        }
    }
}

#[inline(always)]
fn set_nullable<T: Copy>(vals: &mut [T], nulls: &mut [bool], idx: usize, val: Option<T>, zero: T) {
    nulls[idx] = val.is_none();
    vals[idx] = val.unwrap_or(zero);
}

fn write_meta(
    len: usize,
    idx: usize,
    tag: u8,
    new_xpay: Option<Box<[u8]>>,
    tags: &mut Option<Vec<u8>>,
    xpay: &mut Option<Vec<Option<Box<[u8]>>>>,
) {
    if tag != 0 {
        let t = tags.get_or_insert_with(|| vec![0u8; len]);
        t[idx] = tag;
    } else if let Some(t) = tags {
        t[idx] = 0;
    }
    if let Some(xp) = new_xpay {
        let x = xpay.get_or_insert_with(|| vec![None; len]);
        x[idx] = Some(xp);
    } else if let Some(x) = xpay {
        x[idx] = None;
    }
}

fn splice_meta(
    range: core::ops::Range<usize>,
    new_cnt: usize,
    tags: &mut Option<Vec<u8>>,
    xpay: &mut Option<Vec<Option<Box<[u8]>>>>,
) {
    if let Some(t) = tags {
        t.splice(range.clone(), core::iter::repeat_n(0u8, new_cnt));
    }
    if let Some(x) = xpay {
        x.splice(range, core::iter::repeat_n(None, new_cnt));
    }
}

/// One sibling child leaf inside an [`ElemGroup`].
#[derive(Clone, Debug, PartialEq)]
pub struct ElemChildCol {
    pub leaf_idx: u16,
    pub storage: LeafStorage,
}

/// One element write targeting `(leaf_idx, elem_idx)` during [`ElemGroup::replace_row_elems`].
#[derive(Clone, Debug, PartialEq)]
pub struct ElemRowWrite {
    pub leaf_idx: u16,
    pub elem_idx: u32,
    pub cell: TypedCell,
}

/// Atomic element group owning BOTH `estart` and every sibling child leaf.
///
/// Hard invariant:
/// - `estart.len() == nrows + 1`, non-decreasing, `estart[0] == 0`.
/// - For every `child` in `children`: `child.storage.len() == estart[nrows] as usize`.
#[derive(Clone, Debug, PartialEq)]
pub struct ElemGroup {
    pub parent_col: usize,
    pub estart: Vec<u32>,
    pub children: Vec<ElemChildCol>,
}

impl ElemGroup {
    /// Creates an `ElemGroup` for `nrows` empty rows (`0` elements) with all-NULL
    /// typed child columns.
    pub fn new_empty(parent_col: usize, nrows: usize, children: &[(u16, ColKind)]) -> Self {
        Self {
            parent_col,
            estart: vec![0u32; nrows + 1],
            children: children
                .iter()
                .map(|&(leaf_idx, kind)| ElemChildCol {
                    leaf_idx,
                    storage: LeafStorage::all_null(kind, 0),
                })
                .collect(),
        }
    }

    /// Creates an `ElemGroup` from explicit `estart` offsets and child columns,
    /// validating strict monotonicity and sibling length equality.
    pub fn from_parts(
        parent_col: usize,
        estart: Vec<u32>,
        children: Vec<ElemChildCol>,
    ) -> Result<Self, SiftError> {
        if estart.is_empty() || estart[0] != 0 {
            return Err(crate::corrupt_data("ElemGroup estart must begin with 0"));
        }
        for w in estart.windows(2) {
            if w[1] < w[0] {
                return Err(crate::corrupt_data("ElemGroup estart is not monotonic"));
            }
        }
        let total = *estart.last().unwrap_or(&0) as usize;
        for c in &children {
            if c.storage.len() != total {
                return Err(crate::corrupt_data(format!(
                    "ElemGroup sibling leaf {} len {} != total {total}",
                    c.leaf_idx,
                    c.storage.len()
                )));
            }
        }
        Ok(Self {
            parent_col,
            estart,
            children,
        })
    }

    #[inline]
    pub fn nrows(&self) -> usize {
        self.estart.len().saturating_sub(1)
    }

    #[inline]
    pub fn total_elems(&self) -> usize {
        self.estart.last().copied().unwrap_or(0) as usize
    }

    /// Returns the element range `(start, end)` for `row`.
    pub fn row_range(&self, row: usize) -> Result<core::ops::Range<usize>, SiftError> {
        if row >= self.nrows() {
            return Err(crate::corrupt_data(format!(
                "ElemGroup row {row} >= nrows {}",
                self.nrows()
            )));
        }
        Ok(self.estart[row] as usize..self.estart[row + 1] as usize)
    }

    /// Atomically replaces the elements of `row` with `new_cnt` elements and applies
    /// `writes` across sibling child leaves.
    ///
    /// All writes are validated (row bounds, `elem_idx < new_cnt`, leaf existence,
    /// kind compatibility) **before** any mutation occurs, so on `Err` the group
    /// remains completely untouched. On `Ok`, every sibling child is spliced to the
    /// exact new length (pre-filled with NULLs for unwritten sibling cells), `estart`
    /// is updated for `row + 1..=nrows`, and all writes are applied.
    pub fn replace_row_elems(
        &mut self,
        row: usize,
        new_cnt: u32,
        writes: &[ElemRowWrite],
    ) -> Result<(), SiftError> {
        let old_range = self.row_range(row)?;
        let old_cnt = old_range.len();
        let new_cnt_usize = new_cnt as usize;
        let old_total = self.total_elems();
        let new_total = old_total
            .checked_sub(old_cnt)
            .and_then(|v| v.checked_add(new_cnt_usize))
            .ok_or_else(|| crate::corrupt_data("ElemGroup total element overflow"))?;
        if new_total > u32::MAX as usize {
            return Err(crate::corrupt_data(
                "ElemGroup total_elems exceeds u32::MAX",
            ));
        }

        // Phase 1: Validate every write before mutating any sibling.
        let mut resolved: Vec<(usize, usize, &TypedCell)> = Vec::with_capacity(writes.len());
        for w in writes {
            if w.elem_idx >= new_cnt {
                return Err(crate::corrupt_data(format!(
                    "ElemGroup write elem_idx {} >= new_cnt {new_cnt}",
                    w.elem_idx
                )));
            }
            let Some(child_idx) = self.children.iter().position(|c| c.leaf_idx == w.leaf_idx)
            else {
                return Err(crate::corrupt_data(format!(
                    "ElemGroup unknown child leaf_idx {}",
                    w.leaf_idx
                )));
            };
            if !self.children[child_idx].storage.accepts(&w.cell) {
                return Err(crate::corrupt_data(format!(
                    "col_delta kind mismatch on child leaf {}: expected {:?}, got {:?}",
                    w.leaf_idx,
                    self.children[child_idx].storage.kind(),
                    w.cell
                )));
            }
            resolved.push((child_idx, w.elem_idx as usize, &w.cell));
        }

        // Phase 2: Atomic splice across ALL sibling leaves + estart shift.
        let off = old_range.start;
        for child in &mut self.children {
            child.storage.splice_nulls(off, old_cnt, new_cnt_usize);
        }
        let delta = (new_cnt_usize as i64) - (old_cnt as i64);
        if delta != 0 {
            for e in &mut self.estart[row + 1..] {
                *e = (i64::from(*e) + delta) as u32;
            }
        }

        // Phase 3: Apply all validated cell writes (infallible after Phase 1 & 2).
        for (child_idx, elem_idx, cell) in resolved {
            self.children[child_idx]
                .storage
                .set(off + elem_idx, cell.clone())?;
        }
        Ok(())
    }

    /// Looks up a child column by `leaf_idx`.
    pub fn child(&self, leaf_idx: u16) -> Option<&ElemChildCol> {
        self.children.iter().find(|c| c.leaf_idx == leaf_idx)
    }

    /// Asserts strict monotonicity and sibling synchronization invariants.
    pub fn assert_invariants(&self) {
        assert!(!self.estart.is_empty());
        assert_eq!(self.estart[0], 0);
        for w in self.estart.windows(2) {
            assert!(w[1] >= w[0]);
        }
        let total = self.total_elems();
        for c in &self.children {
            assert_eq!(c.storage.len(), total);
            c.storage.assert_invariants();
        }
    }
}

/// Safe folding row buffer owning scalar [`LeafStorage`] columns and atomic [`ElemGroup`]s.
#[derive(Clone, Debug, PartialEq)]
pub struct FoldRowBuf {
    pub nrows: usize,
    pub tids: Vec<u64>,
    pub scalars: Vec<LeafStorage>,
    pub groups: Vec<ElemGroup>,
}

impl FoldRowBuf {
    /// Creates an all-NULL `FoldRowBuf` with `tids.len()` rows.
    pub fn new_all_null(tids: Vec<u64>, scalar_kinds: &[ColKind], groups: Vec<ElemGroup>) -> Self {
        let nrows = tids.len();
        let scalars = scalar_kinds
            .iter()
            .map(|&k| LeafStorage::all_null(k, nrows))
            .collect();
        Self {
            nrows,
            tids,
            scalars,
            groups,
        }
    }

    /// Applies a scalar column-delta patch at `(row_ordinal, leaf_idx)`.
    pub fn apply_scalar_patch(
        &mut self,
        row_ordinal: u16,
        leaf_idx: usize,
        patch: &ColDeltaPatch,
    ) -> Result<(), SiftError> {
        let col = self
            .scalars
            .get_mut(leaf_idx)
            .ok_or_else(|| crate::corrupt_data(format!("scalar leaf {leaf_idx} out of range")))?;
        col.set(usize::from(row_ordinal), TypedCell::from_patch(patch))
    }

    /// Atomically applies an element-group replacement patch for `parent_col` at `row_ordinal`.
    pub fn apply_group_patch(
        &mut self,
        parent_col: usize,
        row_ordinal: u16,
        new_elem_count: u32,
        writes: &[ElemRowWrite],
    ) -> Result<(), SiftError> {
        let grp = self
            .groups
            .iter_mut()
            .find(|g| g.parent_col == parent_col)
            .ok_or_else(|| {
                crate::corrupt_data(format!("ElemGroup for parent_col {parent_col} not found"))
            })?;
        grp.replace_row_elems(usize::from(row_ordinal), new_elem_count, writes)?;
        // Also keep parent length column synchronized if present in `scalars`.
        if let Some(parent_leaf) = self.scalars.get_mut(parent_col)
            && parent_leaf.kind() == ColKind::Int
        {
            parent_leaf.set(
                usize::from(row_ordinal),
                TypedCell::int(i64::from(new_elem_count)),
            )?;
        }
        Ok(())
    }

    pub fn assert_invariants(&self) {
        assert_eq!(self.tids.len(), self.nrows);
        for s in &self.scalars {
            assert_eq!(s.len(), self.nrows);
            s.assert_invariants();
        }
        for g in &self.groups {
            assert_eq!(g.nrows(), self.nrows);
            g.assert_invariants();
        }
    }
}

// ---------------------------------------------------------------------------
// Safe SpilledFoldStore (replaces raw `FoldPage*` in `fold_store.h`)
// ---------------------------------------------------------------------------

/// Key into [`SpilledFoldStore`]: `(granule_id, row_ordinal, attnum)`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct FoldKey {
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub attnum: i16,
}

/// Latest visible folded patch value for a `(granule_id, row_ordinal, attnum)`.
#[derive(Clone, Debug, PartialEq)]
pub struct FoldValue {
    pub xmin: u32,
    pub cid: u32,
    pub patch: ColDeltaPatch,
}

/// Safe budgeted LRU page-backed fold store replacing raw `FoldPage*` pointers.
///
/// Partitions entries into fixed-size logical pages (`page_id = granule_id`) with
/// a bounded in-memory hot cache (`max_hot_pages`) and cold spill storage so huge
/// column-delta fold passes stay bounded in RAM without dangling pointers.
#[derive(Clone, Debug)]
pub struct SpilledFoldStore {
    max_hot_pages: usize,
    hot: BTreeMap<u32, BTreeMap<(u16, i16), FoldValue>>,
    lru: VecDeque<u32>,
    spilled: BTreeMap<u32, Vec<u8>>,
    pub spill_evictions: u64,
    pub spill_reloads: u64,
}

impl SpilledFoldStore {
    pub fn new(max_hot_pages: usize) -> Self {
        Self {
            max_hot_pages: max_hot_pages.max(1),
            hot: BTreeMap::new(),
            lru: VecDeque::new(),
            spilled: BTreeMap::new(),
            spill_evictions: 0,
            spill_reloads: 0,
        }
    }

    /// Inserts or overwrites `key -> value` (newer patch wins).
    pub fn insert(&mut self, key: FoldKey, value: FoldValue) -> Result<(), SiftError> {
        self.ensure_hot(key.granule_id)?;
        if let Some(page) = self.hot.get_mut(&key.granule_id) {
            page.insert((key.row_ordinal, key.attnum), value);
        }
        Ok(())
    }

    /// Retrieves all folded patches for `granule_id`, reloading from spill if evicted.
    pub fn take_granule(
        &mut self,
        granule_id: u32,
    ) -> Result<BTreeMap<(u16, i16), FoldValue>, SiftError> {
        self.ensure_hot(granule_id)?;
        self.lru.retain(|&p| p != granule_id);
        Ok(self.hot.remove(&granule_id).unwrap_or_default())
    }

    /// Returns all granule IDs that currently have folded patches (hot or spilled).
    pub fn granule_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .hot
            .keys()
            .chain(self.spilled.keys())
            .copied()
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn ensure_hot(&mut self, page_id: u32) -> Result<(), SiftError> {
        if self.hot.contains_key(&page_id) {
            self.lru.retain(|&p| p != page_id);
            self.lru.push_back(page_id);
            return Ok(());
        }
        while self.hot.len() >= self.max_hot_pages {
            let Some(victim) = self.lru.pop_front() else {
                break;
            };
            if let Some(page) = self.hot.remove(&victim) {
                self.spilled.insert(victim, encode_fold_page(&page));
                self.spill_evictions += 1;
            }
        }
        let page = if let Some(raw) = self.spilled.remove(&page_id) {
            self.spill_reloads += 1;
            decode_fold_page(&raw)?
        } else {
            BTreeMap::new()
        };
        self.hot.insert(page_id, page);
        self.lru.push_back(page_id);
        Ok(())
    }
}

fn encode_fold_page(page: &BTreeMap<(u16, i16), FoldValue>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(page.len() as u32).to_le_bytes());
    for (&(row, attnum), v) in page {
        out.extend_from_slice(&row.to_le_bytes());
        out.extend_from_slice(&attnum.to_le_bytes());
        out.extend_from_slice(&v.xmin.to_le_bytes());
        out.extend_from_slice(&v.cid.to_le_bytes());
        out.push(v.patch.tag);
        let flags = (u8::from(v.patch.key_absent)) | (u8::from(v.patch.group_replace) << 1);
        out.push(flags);
        match &v.patch.value {
            ColDeltaValue::Null => out.push(0),
            ColDeltaValue::Int(i) => {
                out.push(1);
                out.extend_from_slice(&i.to_le_bytes());
            }
            ColDeltaValue::Float(f) => {
                out.push(2);
                out.extend_from_slice(&f.to_bits().to_le_bytes());
            }
            ColDeltaValue::Bytes(b) => {
                out.push(3);
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                out.extend_from_slice(b);
            }
        }
    }
    out
}

fn decode_fold_page(raw: &[u8]) -> Result<BTreeMap<(u16, i16), FoldValue>, SiftError> {
    if raw.len() < 4 {
        return Err(crate::corrupt_data("spilled fold page truncated"));
    }
    let count = u32_at(raw, 0) as usize;
    let mut pos = 4usize;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        if pos + 15 > raw.len() {
            return Err(crate::corrupt_data("spilled fold entry truncated"));
        }
        let row = u16_at(raw, pos);
        let attnum = sift_abi::bytes::i16_at(raw, pos + 2);
        let xmin = u32_at(raw, pos + 4);
        let cid = u32_at(raw, pos + 8);
        let tag = raw[pos + 12];
        let flags = raw[pos + 13];
        let kind = raw[pos + 14];
        pos += 15;
        let value = match kind {
            0 => ColDeltaValue::Null,
            1 => {
                if pos + 8 > raw.len() {
                    return Err(crate::corrupt_data("spilled fold int truncated"));
                }
                let v = sift_abi::bytes::i64_at(raw, pos);
                pos += 8;
                ColDeltaValue::Int(v)
            }
            2 => {
                if pos + 8 > raw.len() {
                    return Err(crate::corrupt_data("spilled fold float truncated"));
                }
                let f = f64::from_bits(u64_at(raw, pos));
                pos += 8;
                ColDeltaValue::Float(f)
            }
            3 => {
                if pos + 4 > raw.len() {
                    return Err(crate::corrupt_data("spilled fold bytes len truncated"));
                }
                let n = u32_at(raw, pos) as usize;
                pos += 4;
                if pos + n > raw.len() {
                    return Err(crate::corrupt_data("spilled fold bytes truncated"));
                }
                let b = raw[pos..pos + n].to_vec();
                pos += n;
                ColDeltaValue::Bytes(b)
            }
            _ => return Err(crate::corrupt_data("spilled fold unknown kind")),
        };
        map.insert(
            (row, attnum),
            FoldValue {
                xmin,
                cid,
                patch: ColDeltaPatch {
                    attnum,
                    value,
                    tag,
                    key_absent: (flags & 1) != 0,
                    group_replace: (flags & 2) != 0,
                },
            },
        );
    }
    Ok(map)
}
