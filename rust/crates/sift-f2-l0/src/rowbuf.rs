//! Safe typed columnar `RowBuf` (eliminating raw parallel nullable `T**` arrays),
//! sort-order key encoding, permutation, element groups, and `GRN2` granule bridge.

use core::cmp::Ordering;
use sift_granule::{ColHint, ColKind, GranuleView};
use sift_host::{Host, SiftError};

use crate::wire::{
    INVALID_SUBXID, KeyBound, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX,
};

/// A single typed cell value (`SiftCell`) with optional null/tag/exception payload.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    pub isnull: bool,
    pub tag: u8,
    pub i: i64,
    pub f: f64,
    pub s: Vec<u8>,
    pub xp: Option<Vec<u8>>,
}

impl Cell {
    pub fn null() -> Self {
        Self {
            isnull: true,
            ..Self::default()
        }
    }

    pub fn int(v: i64) -> Self {
        Self {
            i: v,
            ..Self::default()
        }
    }

    pub fn f8(v: f64) -> Self {
        Self {
            f: v,
            ..Self::default()
        }
    }

    pub fn bytes(v: impl Into<Vec<u8>>) -> Self {
        Self {
            s: v.into(),
            ..Self::default()
        }
    }
}

/// Schema and sort specification for rows in a partition (`SiftPartSpec`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartSpec {
    pub kinds: Vec<ColKind>,
    pub sort_cols: Vec<u16>,
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
    pub sort_without_tid: bool,
    pub hints: Vec<ColHint>,
    pub scales: Vec<u8>,
    /// Parent length column index for each column (`None` for top-level row columns).
    pub parent: Vec<Option<u16>>,
    /// Optional time column index (0-based) for time stride / epoch cuts.
    pub time_col: Option<usize>,
    /// Up to two manifest time-bound column indices (0-based).
    pub time_cols: [Option<usize>; 2],
    pub key_sig: u32,
}

impl PartSpec {
    pub fn simple(kinds: Vec<ColKind>, sort_cols: Vec<u16>) -> Self {
        let n = kinds.len();
        Self {
            kinds,
            sort_cols,
            sort_flags: [0; SIFT_KEY_ORDER_MAX],
            sort_without_tid: false,
            hints: vec![ColHint::Auto; n],
            scales: vec![0; n],
            parent: vec![None; n],
            time_col: None,
            time_cols: [None, None],
            key_sig: 0,
        }
    }

    /// Leading sort columns whose kind is `ColKind::Int` (`sift_spec_int_keys`).
    pub(crate) fn int_key_count(&self) -> usize {
        let mut n = 0usize;
        while n < self.sort_cols.len() {
            let c = usize::from(self.sort_cols[n]);
            if self.kinds.get(c) == Some(&ColKind::Int) {
                n += 1;
            } else {
                break;
            }
        }
        n
    }

    fn key_comps(&self, cells: &[Cell], n: usize) -> Vec<(Option<i64>, u8)> {
        (0..n)
            .map(|k| {
                let c = usize::from(self.sort_cols[k]);
                let val = cells
                    .get(c)
                    .and_then(|cell| (!cell.isnull).then_some(cell.i));
                (val, self.sort_flags.get(k).copied().unwrap_or(0))
            })
            .collect()
    }

    /// Computes the 40-byte key bound for `cells` and `tid` (`sift_row_key`).
    pub fn row_key(&self, cells: &[Cell], tid: u64) -> KeyBound {
        let n = self.int_key_count();
        if n == 0 && self.sort_cols.is_empty() {
            return KeyBound::ZERO;
        }
        let comps = self.key_comps(cells, n);
        let include_tid = !self.sort_without_tid && n == self.sort_cols.len();
        KeyBound::encode(&comps, include_tid.then_some(tid))
    }
}

/// Typed storage for one column's values (eliminating raw parallel `T**` arrays).
#[derive(Clone, Debug, PartialEq)]
pub enum ColValues {
    Int(Vec<i64>),
    F8(Vec<f64>),
    Str(Vec<Vec<u8>>),
}

impl ColValues {
    pub fn new(kind: ColKind) -> Self {
        match kind {
            ColKind::Int => Self::Int(Vec::new()),
            ColKind::F8 => Self::F8(Vec::new()),
            ColKind::Str => Self::Str(Vec::new()),
        }
    }

    pub fn kind(&self) -> ColKind {
        match self {
            Self::Int(_) => ColKind::Int,
            Self::F8(_) => ColKind::F8,
            Self::Str(_) => ColKind::Str,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Int(v) => v.len(),
            Self::F8(v) => v.len(),
            Self::Str(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn push_cell(&mut self, cell: &Cell) -> usize {
        match self {
            Self::Int(v) => {
                v.push(if cell.isnull { 0 } else { cell.i });
                8
            }
            Self::F8(v) => {
                v.push(if cell.isnull { 0.0 } else { cell.f });
                8
            }
            Self::Str(v) => {
                let b = if cell.isnull {
                    Vec::new()
                } else {
                    cell.s.clone()
                };
                let n = b.len();
                v.push(b);
                n + 24
            }
        }
    }

    fn swap_remove(&mut self, idx: usize) {
        match self {
            Self::Int(v) => {
                v.swap_remove(idx);
            }
            Self::F8(v) => {
                v.swap_remove(idx);
            }
            Self::Str(v) => {
                v.swap_remove(idx);
            }
        }
    }

    fn permute(&mut self, perm: &[usize]) {
        fn reorder<T: Clone>(v: &mut Vec<T>, perm: &[usize]) {
            *v = perm.iter().map(|&i| v[i].clone()).collect();
        }
        match self {
            Self::Int(v) => reorder(v, perm),
            Self::F8(v) => reorder(v, perm),
            Self::Str(v) => reorder(v, perm),
        }
    }
}

/// One column in a `RowBuf`, combining typed values, null flags, tags, and exceptions.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnBuf {
    pub values: ColValues,
    pub isnull: Vec<bool>,
    pub tags: Vec<u8>,
    pub xpay: Vec<Option<Vec<u8>>>,
    pub has_tags: bool,
    pub has_xpay: bool,
}

impl ColumnBuf {
    pub fn new(kind: ColKind) -> Self {
        Self {
            values: ColValues::new(kind),
            isnull: Vec::new(),
            tags: Vec::new(),
            xpay: Vec::new(),
            has_tags: false,
            has_xpay: false,
        }
    }

    pub fn push(&mut self, cell: &Cell) -> usize {
        let mut bytes = self.values.push_cell(cell) + 1;
        self.isnull.push(cell.isnull);
        if cell.tag != 0 {
            self.has_tags = true;
        }
        self.tags.push(cell.tag);
        bytes += 1;
        if let Some(xp) = &cell.xp {
            self.has_xpay = true;
            bytes += xp.len();
            self.xpay.push(Some(xp.clone()));
        } else {
            self.xpay.push(None);
        }
        bytes
    }

    pub fn cell(&self, idx: usize) -> Cell {
        let isnull = self.isnull[idx];
        let tag = self.tags[idx];
        let xp = self.xpay[idx].clone();
        match &self.values {
            ColValues::Int(v) => Cell {
                isnull,
                tag,
                i: v[idx],
                f: 0.0,
                s: Vec::new(),
                xp,
            },
            ColValues::F8(v) => Cell {
                isnull,
                tag,
                i: 0,
                f: v[idx],
                s: Vec::new(),
                xp,
            },
            ColValues::Str(v) => Cell {
                isnull,
                tag,
                i: 0,
                f: 0.0,
                s: v[idx].clone(),
                xp,
            },
        }
    }

    pub fn swap_remove(&mut self, idx: usize) {
        self.values.swap_remove(idx);
        self.isnull.swap_remove(idx);
        self.tags.swap_remove(idx);
        self.xpay.swap_remove(idx);
    }

    pub(crate) fn permute(&mut self, perm: &[usize]) {
        self.values.permute(perm);
        self.isnull = perm.iter().map(|&i| self.isnull[i]).collect();
        self.tags = perm.iter().map(|&i| self.tags[i]).collect();
        self.xpay = perm.iter().map(|&i| self.xpay[i].clone()).collect();
    }
}

/// Tracks element-array offsets for a parent length column (`estart` + child columns).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementGroup {
    pub parent_col: usize,
    pub child_cols: Vec<usize>,
    /// CSR offsets into child columns; length is `nrows + 1`.
    pub starts: Vec<u32>,
}

/// Safe typed columnar row buffer (`SiftRowBuf`).
#[derive(Clone, Debug, PartialEq)]
pub struct RowBuf {
    pub kinds: Vec<ColKind>,
    pub parent: Vec<Option<u16>>,
    pub groups: Vec<ElementGroup>,
    pub tid: Vec<u64>,
    pub xmin: Vec<u32>,
    pub cmin: Vec<u32>,
    pub subxid: Vec<u32>,
    pub keys: Vec<KeyBound>,
    pub cols: Vec<ColumnBuf>,
    pub mem_bytes: u64,
}

impl RowBuf {
    pub fn new(spec: &PartSpec) -> Self {
        let cols = spec.kinds.iter().copied().map(ColumnBuf::new).collect();
        let mut groups: Vec<ElementGroup> = Vec::new();
        for (c, p) in spec.parent.iter().enumerate() {
            if let Some(pcol) = p {
                let parent_col = usize::from(*pcol);
                if let Some(g) = groups.iter_mut().find(|g| g.parent_col == parent_col) {
                    g.child_cols.push(c);
                } else {
                    groups.push(ElementGroup {
                        parent_col,
                        child_cols: vec![c],
                        starts: vec![0],
                    });
                }
            }
        }
        groups.sort_by_key(|g| g.parent_col);
        for g in &mut groups {
            g.child_cols.sort_unstable();
        }
        Self {
            kinds: spec.kinds.clone(),
            parent: spec.parent.clone(),
            groups,
            tid: Vec::new(),
            xmin: Vec::new(),
            cmin: Vec::new(),
            subxid: Vec::new(),
            keys: Vec::new(),
            cols,
            mem_bytes: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.tid.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tid.is_empty()
    }

    #[inline]
    pub(crate) fn ncols(&self) -> usize {
        self.cols.len()
    }

    #[inline]
    pub(crate) fn is_child(&self, col: usize) -> bool {
        self.parent.get(col).copied().flatten().is_some()
    }

    pub fn add_row(
        &mut self,
        tid: u64,
        xmin: u32,
        cmin: u32,
        subxid: u32,
        key: KeyBound,
        cells: &[Cell],
        elem: Option<&[&[Cell]]>,
    ) -> Result<(), SiftError> {
        if cells.len() != self.ncols() {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "RowBuf::add_row cell count {} != ncols {}",
                    cells.len(),
                    self.ncols()
                ),
            });
        }
        self.tid.push(tid);
        self.xmin.push(xmin);
        self.cmin.push(cmin);
        self.subxid.push(subxid);
        self.keys.push(key);
        let mut added = 8 + 4 + 4 + 4 + 40;
        for (c, cell) in cells.iter().enumerate() {
            if !self.is_child(c) {
                added += self.cols[c].push(cell);
            }
        }
        for g in &mut self.groups {
            let cnt = if cells[g.parent_col].isnull {
                0usize
            } else {
                usize::try_from(cells[g.parent_col].i.max(0)).unwrap_or(0)
            };
            let prev = *g.starts.last().unwrap_or(&0);
            let next = prev + cnt as u32;
            g.starts.push(next);
            for &c in &g.child_cols {
                let slice = elem.and_then(|e| e.get(c).copied()).unwrap_or(&[]);
                for j in 0..cnt {
                    let cell = slice.get(j).cloned().unwrap_or_else(Cell::null);
                    added += self.cols[c].push(&cell);
                }
            }
        }
        self.mem_bytes = self.mem_bytes.saturating_add(added as u64);
        Ok(())
    }

    pub fn cell(&self, col: usize, row: usize) -> Cell {
        self.cols[col].cell(row)
    }

    /// Compares non-null values of column `c` at `r1` and `r2` (`sift_rowbuf_cmp_val`).
    pub(crate) fn cmp_val(&self, c: usize, r1: usize, r2: usize) -> Ordering {
        match &self.cols[c].values {
            ColValues::Int(v) => v[r1].cmp(&v[r2]),
            ColValues::F8(v) => cmp_f8(v[r1], v[r2]),
            ColValues::Str(v) => v[r1].cmp(&v[r2]),
        }
    }

    /// Compares rows `r1` and `r2` according to `spec` sort columns + TID tie-break.
    pub(crate) fn cmp_rows(&self, spec: &PartSpec, r1: usize, r2: usize) -> Ordering {
        for (k, &col_u16) in spec.sort_cols.iter().enumerate() {
            let c = usize::from(col_u16);
            let n1 = self.cols[c].isnull[r1];
            let n2 = self.cols[c].isnull[r2];
            let flags = spec.sort_flags.get(k).copied().unwrap_or(0);
            let ord = if n1 || n2 {
                if n1 == n2 {
                    Ordering::Equal
                } else {
                    let base = if n1 {
                        Ordering::Greater
                    } else {
                        Ordering::Less
                    };
                    if (flags & (SIFT_KEY_NULLS_FIRST as u8)) != 0 {
                        base.reverse()
                    } else {
                        base
                    }
                }
            } else {
                let base = self.cmp_val(c, r1, r2);
                if (flags & (SIFT_KEY_DESC as u8)) != 0 {
                    base.reverse()
                } else {
                    base
                }
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        self.tid[r1].cmp(&self.tid[r2])
    }

    /// Computes permutation `perm` placing rows in `spec` sort order (`sift_rowbuf_sort_perm`).
    pub(crate) fn sort_perm(&self, spec: &PartSpec) -> Vec<usize> {
        let mut perm: Vec<usize> = (0..self.len()).collect();
        perm.sort_by(|&a, &b| self.cmp_rows(spec, a, b));
        perm
    }

    /// Permutes rows so new row `i` is old row `perm[i]` (`sift_rowbuf_permute`).
    pub(crate) fn permute(&mut self, perm: &[usize]) {
        self.tid = perm.iter().map(|&i| self.tid[i]).collect();
        self.xmin = perm.iter().map(|&i| self.xmin[i]).collect();
        self.cmin = perm.iter().map(|&i| self.cmin[i]).collect();
        self.subxid = perm.iter().map(|&i| self.subxid[i]).collect();
        self.keys = perm.iter().map(|&i| self.keys[i]).collect();
        for c in 0..self.ncols() {
            if !self.is_child(c) {
                self.cols[c].permute(perm);
            }
        }
        for g in &mut self.groups {
            let mut child_perm = Vec::new();
            let mut next_starts = Vec::with_capacity(perm.len() + 1);
            next_starts.push(0u32);
            for &r in perm {
                let lo = g.starts[r] as usize;
                let hi = g.starts[r + 1] as usize;
                for j in lo..hi {
                    child_perm.push(j);
                }
                next_starts.push(child_perm.len() as u32);
            }
            for &c in &g.child_cols {
                self.cols[c].permute(&child_perm);
            }
            g.starts = next_starts;
        }
    }

    /// Sorts rows in place in `spec` order; returns true if any row moved.
    pub fn sort(&mut self, spec: &PartSpec) -> bool {
        if self.len() <= 1 {
            return false;
        }
        let already = (1..self.len()).all(|r| self.cmp_rows(spec, r - 1, r) != Ordering::Greater);
        if already {
            return false;
        }
        let perm = self.sort_perm(spec);
        self.permute(&perm);
        true
    }

    /// Decodes rows `[r0..r1)` from a `GRN2` `GranuleView` into `self`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_from_granule<H: Host>(
        &mut self,
        view: &GranuleView<'_>,
        spec: &PartSpec,
        xmin: u32,
        cmin: u32,
        r0: usize,
        r1: usize,
        want_cols: Option<&[bool]>,
        host: &H,
    ) -> Result<(), SiftError> {
        let nrows = view.nrows();
        let end = r1.min(nrows);
        if r0 >= end {
            return Ok(());
        }
        let tids = view.decode_tids(host)?;
        let mut col_ints: Vec<Vec<i64>> = vec![Vec::new(); self.ncols()];
        let mut col_f8s: Vec<Vec<f64>> = vec![Vec::new(); self.ncols()];
        let mut col_strs: Vec<Vec<Vec<u8>>> = vec![Vec::new(); self.ncols()];
        let mut col_nulls: Vec<Vec<bool>> = vec![Vec::new(); self.ncols()];

        for c in 0..self.ncols() {
            let want = want_cols.is_none_or(|w| w.get(c).copied().unwrap_or(true));
            if !want || self.is_child(c) {
                col_nulls[c] = vec![true; nrows];
                continue;
            }
            match self.kinds[c] {
                ColKind::Int => {
                    let (vals, isnull) = view.decode_ints(c, host)?;
                    col_ints[c] = vals;
                    col_nulls[c] = isnull;
                }
                ColKind::F8 => {
                    let (vals, isnull) = view.decode_f8(c, host)?;
                    col_f8s[c] = vals;
                    col_nulls[c] = isnull;
                }
                ColKind::Str => {
                    let (vals, isnull) = split_str_cells(view.decode_strs(c, host)?);
                    col_strs[c] = vals;
                    col_nulls[c] = isnull;
                }
            }
        }

        for r in r0..end {
            let mut cells = Vec::with_capacity(self.ncols());
            for c in 0..self.ncols() {
                if self.is_child(c) || col_nulls[c][r] {
                    cells.push(Cell::null());
                } else {
                    let cell = match self.kinds[c] {
                        ColKind::Int => Cell::int(col_ints[c][r]),
                        ColKind::F8 => Cell::f8(col_f8s[c][r]),
                        ColKind::Str => Cell::bytes(col_strs[c][r].clone()),
                    };
                    cells.push(cell);
                }
            }
            let key = spec.row_key(&cells, tids[r]);
            self.add_row(tids[r], xmin, cmin, INVALID_SUBXID, key, &cells, None)?;
        }
        Ok(())
    }
}

/// Splits decoded granule string cells into parallel `(values, isnull)` columns.
pub(crate) fn split_str_cells(cells: Vec<sift_granule::StrCell>) -> (Vec<Vec<u8>>, Vec<bool>) {
    let mut vals = Vec::with_capacity(cells.len());
    let mut isnull = Vec::with_capacity(cells.len());
    for sc in cells {
        match sc.bytes {
            Some(b) => {
                isnull.push(false);
                vals.push(b);
            }
            None => {
                isnull.push(true);
                vals.push(Vec::new());
            }
        }
    }
    (vals, isnull)
}

/// Float comparison matching `cmp_f8` in `src/col/f2/rowbuf/sort.c` (NaN sorts last).
#[inline]
pub fn cmp_f8(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}
