//! Safe typed columnar `RowBuf` (eliminating raw parallel nullable `T**` arrays),
//! sort-order key encoding, permutation, element groups, and `GRN2` granule bridge.

use core::cmp::Ordering;
use sift_granule::{
    ColHint, ColIn, ColKind, CompressTier, GranuleDesc, GranuleIn, GranuleView, encode_granule,
};
use sift_host::{Host, SiftError};

use crate::wire::{
    INVALID_SUBXID, KeyBound, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX,
};

/// Tag marking a wide-blob reference cell (`SIFT_COLTAG_WIDE_BLOB`).
pub const COLTAG_WIDE_BLOB: u8 = 0xFE;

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

    pub fn null_tagged(tag: u8, xp: Option<Vec<u8>>) -> Self {
        Self {
            isnull: true,
            tag,
            xp,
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

    pub fn str_val(v: &str) -> Self {
        Self::bytes(v.as_bytes())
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

    #[inline]
    pub fn ncols(&self) -> usize {
        self.kinds.len()
    }

    #[inline]
    pub fn is_child(&self, col: usize) -> bool {
        self.parent.get(col).copied().flatten().is_some()
    }

    /// Leading sort columns whose kind is `ColKind::Int` (`sift_spec_int_keys`).
    pub fn int_key_count(&self) -> usize {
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

    /// Computes the 40-byte sort-key prefix without trailing TID (`sift_row_key_prefix`).
    pub fn row_key_prefix(&self, cells: &[Cell]) -> KeyBound {
        let n = self.int_key_count();
        if n == 0 {
            return KeyBound::ZERO;
        }
        KeyBound::encode(&self.key_comps(cells, n), None)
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

    pub fn permute(&mut self, perm: &[usize]) {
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

/// Granule key envelope (`SiftGranuleKeyRange`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleKeyRange {
    pub lo: KeyBound,
    pub hi: KeyBound,
    pub plo: KeyBound,
    pub phi: KeyBound,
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
    pub fn ncols(&self) -> usize {
        self.cols.len()
    }

    #[inline]
    pub fn is_child(&self, col: usize) -> bool {
        self.parent.get(col).copied().flatten().is_some()
    }

    #[inline]
    pub fn drops_move_last(&self) -> bool {
        self.groups.is_empty()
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

    /// Copies row `r` from `src` into `self` with new `(xmin, cmin, subxid)`.
    pub fn copy_row_from(
        &mut self,
        src: &RowBuf,
        r: usize,
        xmin: u32,
        cmin: u32,
        subxid: u32,
    ) -> Result<(), SiftError> {
        let mut cells = Vec::with_capacity(src.ncols());
        for c in 0..src.ncols() {
            if src.is_child(c) {
                cells.push(Cell::null());
            } else {
                cells.push(src.cols[c].cell(r));
            }
        }
        if src.groups.is_empty() {
            return self.add_row(src.tid[r], xmin, cmin, subxid, src.keys[r], &cells, None);
        }
        let mut elem_vecs: Vec<Vec<Cell>> = vec![Vec::new(); src.ncols()];
        for g in &src.groups {
            let lo = g.starts[r] as usize;
            let hi = g.starts[r + 1] as usize;
            for &c in &g.child_cols {
                elem_vecs[c] = (lo..hi).map(|j| src.cols[c].cell(j)).collect();
            }
        }
        let elem_slices: Vec<&[Cell]> = elem_vecs.iter().map(Vec::as_slice).collect();
        self.add_row(
            src.tid[r],
            xmin,
            cmin,
            subxid,
            src.keys[r],
            &cells,
            Some(&elem_slices),
        )
    }

    pub fn cell(&self, col: usize, row: usize) -> Cell {
        self.cols[col].cell(row)
    }

    pub fn row_cells(&self, row: usize) -> Vec<Cell> {
        (0..self.ncols())
            .map(|c| {
                if self.is_child(c) {
                    Cell::null()
                } else {
                    self.cols[c].cell(row)
                }
            })
            .collect()
    }

    pub fn set_tid(&mut self, row: usize, tid: u64) {
        self.tid[row] = tid;
        self.keys[row].set_tid(tid);
    }

    /// Drops row `row` in O(1) by moving the last row into its place (requires no element groups).
    pub fn drop_at(&mut self, row: usize) -> Result<(), SiftError> {
        if !self.drops_move_last() {
            return Err(SiftError::InvalidParam {
                msg: "RowBuf::drop_at cannot run on buffers with element groups".to_owned(),
            });
        }
        self.tid.swap_remove(row);
        self.xmin.swap_remove(row);
        self.cmin.swap_remove(row);
        self.subxid.swap_remove(row);
        self.keys.swap_remove(row);
        for c in &mut self.cols {
            c.swap_remove(row);
        }
        Ok(())
    }

    /// Removes rows matching `pred` (preserving order), returning removed count.
    pub fn drop_if<F>(&mut self, mut pred: F) -> usize
    where
        F: FnMut(&Self, usize) -> bool,
    {
        let n = self.len();
        let mut keep = Vec::with_capacity(n);
        for r in 0..n {
            if !pred(self, r) {
                keep.push(r);
            }
        }
        let dropped = n - keep.len();
        if dropped > 0 {
            self.permute(&keep);
        }
        dropped
    }

    /// Drops rows of aborted subtransaction `sub`, or reassigns them to `to` if `to != 0`.
    pub fn drop_sub(&mut self, sub: u32, to: u32) -> usize {
        if to != INVALID_SUBXID {
            for s in &mut self.subxid {
                if *s == sub {
                    *s = to;
                }
            }
            return 0;
        }
        self.drop_if(|rb, r| rb.subxid[r] == sub)
    }

    /// Compares non-null values of column `c` at `r1` and `r2` (`sift_rowbuf_cmp_val`).
    pub fn cmp_val(&self, c: usize, r1: usize, r2: usize) -> Ordering {
        match &self.cols[c].values {
            ColValues::Int(v) => v[r1].cmp(&v[r2]),
            ColValues::F8(v) => cmp_f8(v[r1], v[r2]),
            ColValues::Str(v) => v[r1].cmp(&v[r2]),
        }
    }

    /// Compares rows `r1` and `r2` according to `spec` sort columns + TID tie-break.
    pub fn cmp_rows(&self, spec: &PartSpec, r1: usize, r2: usize) -> Ordering {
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
    pub fn sort_perm(&self, spec: &PartSpec) -> Vec<usize> {
        let mut perm: Vec<usize> = (0..self.len()).collect();
        perm.sort_by(|&a, &b| self.cmp_rows(spec, a, b));
        perm
    }

    /// Permutes rows so new row `i` is old row `perm[i]` (`sift_rowbuf_permute`).
    pub fn permute(&mut self, perm: &[usize]) {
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

    /// Computes `[lo, hi]` key and `[plo, phi]` prefix bounds for rows `[r0..r1)`.
    pub fn key_range(&self, spec: &PartSpec, r0: usize, r1: usize) -> GranuleKeyRange {
        let mut out = GranuleKeyRange::default();
        if r0 >= r1 || r1 > self.len() {
            return out;
        }
        let first_cells = self.row_cells(r0);
        out.lo = self.keys[r0];
        out.hi = self.keys[r0];
        out.plo = spec.row_key_prefix(&first_cells);
        out.phi = out.plo;
        for r in (r0 + 1)..r1 {
            let k = self.keys[r];
            if k < out.lo {
                out.lo = k;
            }
            if k > out.hi {
                out.hi = k;
            }
            let cells = self.row_cells(r);
            let p = spec.row_key_prefix(&cells);
            if p < out.plo {
                out.plo = p;
            }
            if p > out.phi {
                out.phi = p;
            }
        }
        out
    }

    /// Encodes rows `[r0..r1)` into a wire-exact `GRN2` granule record via `sift-granule`.
    pub fn encode_granule_slice<H: Host>(
        &self,
        spec: &PartSpec,
        r0: usize,
        r1: usize,
        tier: CompressTier,
        host: &H,
    ) -> Result<(Vec<u8>, GranuleDesc), SiftError> {
        if r0 >= r1 || r1 > self.len() {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid granule slice [{r0}..{r1}) for len {}", self.len()),
            });
        }
        let _ = r1 - r0;
        // Prepare owned string-slice views per column so `ColIn` borrows safely.
        let mut str_slices: Vec<Vec<&[u8]>> = Vec::with_capacity(self.ncols());
        let mut xp_slices: Vec<Vec<&[u8]>> = Vec::with_capacity(self.ncols());
        let mut eoff_vecs: Vec<Vec<u32>> = vec![Vec::new(); self.ncols()];

        for g in &self.groups {
            let base = g.starts[r0];
            eoff_vecs[g.parent_col] = g.starts[r0..=r1].iter().map(|&s| s - base).collect();
        }
        for c in 0..self.ncols() {
            let (lo, hi) = self.col_row_span(c, r0, r1)?;
            let ss = match &self.cols[c].values {
                ColValues::Str(v) => v[lo..hi].iter().map(Vec::as_slice).collect(),
                _ => Vec::new(),
            };
            str_slices.push(ss);
            let xp = if self.cols[c].has_xpay {
                self.cols[c].xpay[lo..hi]
                    .iter()
                    .map(|opt| opt.as_deref().unwrap_or(&[]))
                    .collect()
            } else {
                Vec::new()
            };
            xp_slices.push(xp);
        }

        let mut col_ins = Vec::with_capacity(self.ncols());
        for c in 0..self.ncols() {
            let (lo, hi) = self.col_row_span(c, r0, r1)?;
            let group1 = self.parent[c].map_or(0, |p| p + 1);
            let isnull = Some(&self.cols[c].isnull[lo..hi]);
            let mut ci = match &self.cols[c].values {
                ColValues::Int(v) => ColIn::int(&v[lo..hi], isnull),
                ColValues::F8(v) => ColIn::float(&v[lo..hi], isnull),
                ColValues::Str(_) => ColIn::str(&str_slices[c], isnull),
            };
            ci.hint = spec.hints.get(c).copied().unwrap_or(ColHint::Auto);
            ci.scale = spec.scales.get(c).copied().unwrap_or(0);
            ci.group1 = group1;
            if !eoff_vecs[c].is_empty() {
                ci.eoff = Some(&eoff_vecs[c]);
            }
            if self.cols[c].has_tags {
                ci.tags = Some(&self.cols[c].tags[lo..hi]);
            }
            if !xp_slices[c].is_empty() {
                ci.xpay = Some(&xp_slices[c]);
            }
            col_ins.push(ci);
        }

        let tids = &self.tid[r0..r1];
        let mut gi = GranuleIn::new(tids, &col_ins);
        gi.tier = tier;
        let mut out = Vec::new();
        let desc = encode_granule(&mut out, &gi, host)?;
        Ok((out, desc))
    }

    fn col_row_span(&self, c: usize, r0: usize, r1: usize) -> Result<(usize, usize), SiftError> {
        let Some(pcol) = self.parent[c] else {
            return Ok((r0, r1));
        };
        let p = usize::from(pcol);
        let g = self
            .groups
            .iter()
            .find(|g| g.parent_col == p)
            .ok_or_else(|| {
                SiftError::invariant(format!("missing element group for child column {c}"))
            })?;
        Ok((g.starts[r0] as usize, g.starts[r1] as usize))
    }

    /// Decodes rows `[r0..r1)` from a `GRN2` `GranuleView` into `self`.
    #[allow(clippy::too_many_arguments)]
    pub fn append_from_granule<H: Host>(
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
