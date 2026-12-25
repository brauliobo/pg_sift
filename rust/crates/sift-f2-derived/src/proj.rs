//! `sift_proj` Projection Overlay, Freshness Checks, Span Range Resolution,
//! and Scan Binding (`src/col/f2/proj/{proj.h,overlay.{h,c},fresh.c,span.h,scan.c}`).

use std::collections::HashSet;
use std::sync::Arc;

use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};

use crate::record::{DerivedListPart, INVALID_BLOCK_NUMBER, PartDesc};

pub const SIFT_PROJ_MAX_COLS: usize = 32;
pub const SIFT_PROJ_PART_ID: u32 = 1;
pub const SIFT_PROJLINK_HAS_WHERE_EXC: u32 = 1u32 << 1;

pub const SIFT_PROJ_OVERLAY_DEAD_DENOM: u64 = 16;
pub const SIFT_PROJ_SORT_DV_OVERLAY_MAX: u64 = 4096;

/// Projection link tying a base source generation to its sorted projection part (`SiftProjLink`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjLink {
    pub src_gen: u64,
    pub proj_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<ProjLink>() == 32);

/// Projection column descriptor (`SiftProjColumn`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjColumn {
    pub name: String,
    pub kind: u8,
    pub scale: u8,
    pub numeric: bool,
    pub boolean: bool,
    pub usable: bool,
}

/// Sort key specification (`SiftProjKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjKey {
    pub leaf: i16,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
}

/// Projection index definition (`SiftProjSpec`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjSpec {
    pub keys: Vec<ProjKey>,
    pub all_columns: bool,
    pub include: Vec<i16>,
}

/// Role of a column in a projection part layout (`SiftProjRole`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProjRole {
    Key,
    Include,
}

/// Projected physical column slot (`SiftProjLayoutCol`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ProjLayoutCol {
    pub role: ProjRole,
    pub kind: u8,
    pub leaf: i16,
}

/// Computes the boolean bitmap of base columns used by `spec` (`sift_proj_spec_uses`).
pub fn proj_spec_uses(spec: &ProjSpec, cols: &[ProjColumn]) -> Vec<bool> {
    let mut used = vec![false; cols.len()];
    for k in &spec.keys {
        if let Ok(idx) = usize::try_from(k.leaf)
            && idx < used.len()
        {
            used[idx] = true;
        }
    }
    for &inc in &spec.include {
        if let Ok(idx) = usize::try_from(inc)
            && idx < used.len()
        {
            used[idx] = true;
        }
    }
    if spec.all_columns {
        for (i, c) in cols.iter().enumerate() {
            used[i] |= c.usable;
        }
    }
    used
}

/// Builds the ordered layout of a projection part (`sift_proj_layout`).
pub fn proj_layout(spec: &ProjSpec, cols: &[ProjColumn]) -> Vec<ProjLayoutCol> {
    let mut out = Vec::new();
    let mut emitted = vec![false; cols.len()];
    for k in &spec.keys {
        if let Ok(idx) = usize::try_from(k.leaf)
            && idx < cols.len()
            && !emitted[idx]
        {
            emitted[idx] = true;
            out.push(ProjLayoutCol {
                role: ProjRole::Key,
                kind: cols[idx].kind,
                leaf: k.leaf,
            });
        }
    }
    for &inc in &spec.include {
        if let Ok(idx) = usize::try_from(inc)
            && idx < cols.len()
            && !emitted[idx]
        {
            emitted[idx] = true;
            out.push(ProjLayoutCol {
                role: ProjRole::Include,
                kind: cols[idx].kind,
                leaf: inc,
            });
        }
    }
    if spec.all_columns {
        for (idx, c) in cols.iter().enumerate() {
            if c.usable && !emitted[idx] {
                emitted[idx] = true;
                out.push(ProjLayoutCol {
                    role: ProjRole::Include,
                    kind: c.kind,
                    leaf: idx as i16,
                });
            }
        }
    }
    out
}

/// Binary search for the first `ProjLink` matching `src_gen` (`sift_proj_link_of` in `fresh.c`).
pub fn proj_link_of(links: &[ProjLink], src_gen: u64) -> Option<&ProjLink> {
    let idx = links.partition_point(|l| l.src_gen < src_gen);
    links.get(idx).filter(|l| l.src_gen == src_gen)
}

// ---------------------------------------------------------------------------
// Freshness & Overlay Serving Rules (`overlay.h`, `overlay.c`)
// ---------------------------------------------------------------------------

/// How a projection serves a base part (`SiftProjServe`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProjServe {
    /// Fall back to reading the base part directly.
    Base,
    /// Serve the projection part verbatim without overlay filtering.
    Exact,
    /// Serve the projection part while filtering out dead/pending TIDs.
    Overlay,
}

/// Diagnostic reason accompanying [`ProjPartServe`] (`SiftProjWhy`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProjWhy {
    Served,
    NoLink,
    NotSettled,
    DvChanged,
    ColDelta,
    WhereExc,
}

/// Host visibility classification (`SiftProjHostVis`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProjHostVis {
    Unsettled,
    Clean,
    SettledDv,
    LiveDv,
    SortInsSettled,
}

/// Visibility inputs (`SiftProjVisIn`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjVisIn {
    pub inserts_settled: bool,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub heap_host: bool,
    pub sort_kind: bool,
    pub has_envelope: bool,
    pub dirty_vm: bool,
}

/// Mirrors `sift_proj_vis_class()` in `src/col/f2/proj/overlay.c`.
pub const fn proj_vis_class(input: &ProjVisIn) -> ProjHostVis {
    if !input.inserts_settled {
        return ProjHostVis::Unsettled;
    }
    if input.heap_host && input.sort_kind {
        return if input.has_dv && !input.dv_settled {
            ProjHostVis::LiveDv
        } else {
            ProjHostVis::SortInsSettled
        };
    }
    if input.heap_host {
        if !input.has_envelope {
            return ProjHostVis::Unsettled;
        }
        if input.dirty_vm {
            return ProjHostVis::LiveDv;
        }
    }
    if !input.has_dv {
        return ProjHostVis::Clean;
    }
    if input.dv_settled {
        ProjHostVis::SettledDv
    } else {
        ProjHostVis::LiveDv
    }
}

/// Inputs to [`ProjOverlay::serve_part`] (`SiftProjServeIn`).
#[derive(Copy, Clone, Debug)]
pub struct ProjServeIn<'a> {
    pub base: &'a PartDesc,
    pub link: Option<&'a ProjLink>,
    pub vis: ProjHostVis,
    pub part_has_pend: bool,
    pub col_delta_bloom: u64,
    pub proj_att_bloom: u64,
    pub proj_key_bloom: u64,
}

/// Serving verdict for a base part (`SiftProjPartServe`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ProjPartServe {
    pub serve: ProjServe,
    pub why: ProjWhy,
    pub proj_gen: u64,
}

/// Pending delete envelope (`tid_min..=tid_max`) plus exact dead TID sets for overlay filtering.
#[derive(Clone, Debug, Default)]
pub struct ProjOverlay {
    pub dv_dead_tids: HashSet<u64>,
    pub pend_dead_tids: HashSet<u64>,
    pub pend_tid_min: u64,
    pub pend_tid_max: u64,
}

impl ProjOverlay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_dv_dead(&mut self, tid: u64) {
        self.dv_dead_tids.insert(tid);
    }

    pub fn add_pend_dead(&mut self, tid: u64) {
        if self.pend_dead_tids.is_empty() {
            self.pend_tid_min = tid;
            self.pend_tid_max = tid;
        } else {
            self.pend_tid_min = self.pend_tid_min.min(tid);
            self.pend_tid_max = self.pend_tid_max.max(tid);
        }
        self.pend_dead_tids.insert(tid);
    }

    /// Returns true if the pending delete TID envelope overlaps `base`
    /// (`sift_proj_part_meets_pend`).
    pub fn part_meets_pend(&self, base: &PartDesc) -> bool {
        !self.pend_dead_tids.is_empty() && !base.tid_excludes(self.pend_tid_min, self.pend_tid_max)
    }

    /// Returns true if `tid` is excluded by either the DV or pending-delete set
    /// (`sift_proj_sort_row_dead`).
    #[inline]
    pub fn row_is_dead(&self, tid: u64) -> bool {
        self.dv_dead_tids.contains(&tid) || self.pend_dead_tids.contains(&tid)
    }

    /// Mirrors `sift_proj_dv_unchanged()` in `src/col/f2/proj/overlay.c`.
    pub const fn dv_unchanged(base: &PartDesc, link: &ProjLink) -> bool {
        let open_to_tail = base.dv_blk != INVALID_BLOCK_NUMBER
            && (base.flags as u32 & SIFT_PART_FLAG_DV_SETTLED) == 0;
        let dv_gen = if base.dv_blk == INVALID_BLOCK_NUMBER {
            0
        } else {
            base.dv_gen
        };
        link.src_dv_gen == dv_gen && (link.src_ndead as u64) == base.ndead && !open_to_tail
    }

    /// Mirrors `sift_proj_sort_sparse()` in `src/col/f2/proj/overlay.h`.
    pub const fn sort_sparse(base: &PartDesc, baseline: u32) -> bool {
        if base.ndead < baseline as u64 {
            return false;
        }
        let added = base.ndead - baseline as u64;
        added <= SIFT_PROJ_SORT_DV_OVERLAY_MAX
            && added.saturating_mul(SIFT_PROJ_OVERLAY_DEAD_DENOM) <= base.nrows
    }

    /// Mirrors `sift_proj_serve_part()` in `src/col/f2/proj/overlay.c`.
    pub fn serve_part(input: &ProjServeIn<'_>) -> ProjPartServe {
        let verdict = |serve: ProjServe, why: ProjWhy, link: Option<&ProjLink>| ProjPartServe {
            serve,
            why,
            proj_gen: match (serve, link) {
                (ProjServe::Base, _) | (_, None) => 0,
                (_, Some(l)) => l.proj_gen,
            },
        };

        let Some(link) = input.link else {
            return verdict(ProjServe::Base, ProjWhy::NoLink, None);
        };
        let keys_patched = (input.col_delta_bloom & input.proj_key_bloom) != 0
            || (input.col_delta_bloom == 0
                && input.base.col_delta_blk != INVALID_BLOCK_NUMBER
                && input.proj_key_bloom != 0);
        if keys_patched {
            return verdict(ProjServe::Base, ProjWhy::ColDelta, Some(link));
        }
        if input.vis == ProjHostVis::Unsettled
            || (u32::from(input.base.flags) & SIFT_PART_FLAG_ALL_VISIBLE) == 0
        {
            return verdict(ProjServe::Base, ProjWhy::NotSettled, Some(link));
        }
        if (link.flags & SIFT_PROJLINK_HAS_WHERE_EXC) != 0 {
            return verdict(ProjServe::Base, ProjWhy::WhereExc, Some(link));
        }
        if link.src_ndead > 0
            && input.vis != ProjHostVis::SettledDv
            && input.vis != ProjHostVis::SortInsSettled
        {
            return verdict(ProjServe::Base, ProjWhy::NotSettled, Some(link));
        }

        let unchanged = Self::dv_unchanged(input.base, link);
        let clean = matches!(input.vis, ProjHostVis::Clean | ProjHostVis::SettledDv);
        let mut r = if unchanged && !input.part_has_pend && clean {
            verdict(ProjServe::Exact, ProjWhy::Served, Some(link))
        } else if unchanged || Self::sort_sparse(input.base, link.src_ndead) {
            verdict(ProjServe::Overlay, ProjWhy::Served, Some(link))
        } else {
            verdict(ProjServe::Base, ProjWhy::DvChanged, Some(link))
        };

        let payload_mask = input.proj_att_bloom & !input.proj_key_bloom;
        let payload_patched = payload_mask != 0
            && ((input.col_delta_bloom & payload_mask) != 0
                || (input.col_delta_bloom == 0
                    && input.base.col_delta_blk != INVALID_BLOCK_NUMBER));
        if r.serve != ProjServe::Base && payload_patched {
            r.why = ProjWhy::ColDelta;
        }
        r
    }
}

// ---------------------------------------------------------------------------
// Span Range Resolution & Scan Binding (`span.h`, `scan.c`)
// ---------------------------------------------------------------------------

/// Ascending, disjoint granule spans `[lo, hi)` walked forward or backward
/// by projection scans (`SiftProjSpans` in `src/col/f2/proj/span.h`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjSpans {
    spans: Vec<[u32; 2]>,
    at: usize,
    next: u32,
    reversed: bool,
    skipped: u32,
}

impl ProjSpans {
    pub fn whole(ngranules: u32) -> Self {
        Self::from_spans(
            if ngranules > 0 {
                vec![[0, ngranules]]
            } else {
                Vec::new()
            },
            ngranules,
        )
    }

    pub fn from_spans(spans: Vec<[u32; 2]>, ngranules: u32) -> Self {
        let mut clean: Vec<[u32; 2]> = spans
            .into_iter()
            .filter_map(|[lo, hi]| {
                let c_lo = lo.min(ngranules);
                let c_hi = hi.min(ngranules);
                (c_lo < c_hi).then_some([c_lo, c_hi])
            })
            .collect();
        clean.sort_unstable_by_key(|s| (s[0], s[1]));
        let mut merged: Vec<[u32; 2]> = Vec::with_capacity(clean.len());
        for [lo, hi] in clean {
            if let Some(last) = merged.last_mut()
                && lo <= last[1]
            {
                last[1] = last[1].max(hi);
            } else {
                merged.push([lo, hi]);
            }
        }
        let covered: u32 = merged.iter().map(|s| s[1] - s[0]).sum();
        let next = merged.first().map_or(0, |s| s[0]);
        Self {
            spans: merged,
            at: 0,
            next,
            reversed: false,
            skipped: ngranules.saturating_sub(covered),
        }
    }

    #[inline]
    pub const fn skipped(&self) -> u32 {
        self.skipped
    }

    #[inline]
    pub fn spans(&self) -> &[[u32; 2]] {
        &self.spans
    }

    pub fn next_granule(&mut self) -> Option<u32> {
        if self.reversed {
            return self.prev_granule();
        }
        while self.at < self.spans.len() && self.next >= self.spans[self.at][1] {
            self.at += 1;
            if self.at < self.spans.len() {
                self.next = self.spans[self.at][0];
            }
        }
        if self.at >= self.spans.len() {
            return None;
        }
        let g = self.next;
        self.next += 1;
        Some(g)
    }

    pub fn reverse(&mut self) {
        self.reversed = true;
        if self.spans.is_empty() {
            self.at = 0;
            self.next = 0;
        } else {
            self.at = self.spans.len() - 1;
            self.next = self.spans[self.at][1];
        }
    }

    pub fn prev_granule(&mut self) -> Option<u32> {
        if self.spans.is_empty() {
            return None;
        }
        while self.next <= self.spans[self.at][0] {
            if self.at == 0 {
                return None;
            }
            self.at -= 1;
            self.next = self.spans[self.at][1];
        }
        self.next -= 1;
        Some(self.next)
    }
}

/// Safe scan binding tying a projection verdict, granule spans, overlay filter,
/// and optional shared `Arc<DerivedListPart>` without raw borrowed pointers.
#[derive(Clone, Debug)]
pub struct ProjScanBinding {
    pub serve: ProjPartServe,
    pub spans: ProjSpans,
    pub overlay: Option<Arc<ProjOverlay>>,
    pub shared_part: Option<Arc<DerivedListPart>>,
    pub read_granules: u32,
}

impl ProjScanBinding {
    pub fn bind(
        serve: ProjPartServe,
        spans: ProjSpans,
        overlay: Option<Arc<ProjOverlay>>,
        shared_part: Option<Arc<DerivedListPart>>,
    ) -> Self {
        Self {
            serve,
            spans,
            overlay,
            shared_part,
            read_granules: 0,
        }
    }

    pub fn next_granule(&mut self) -> Option<u32> {
        let g = self.spans.next_granule()?;
        self.read_granules += 1;
        Some(g)
    }

    pub fn row_visible(&self, tid: u64) -> bool {
        match (self.serve.serve, &self.overlay) {
            (ProjServe::Overlay, Some(ov)) => !ov.row_is_dead(tid),
            (ProjServe::Exact, _) | (ProjServe::Overlay, None) => true,
            (ProjServe::Base, _) => false,
        }
    }
}
