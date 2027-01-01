use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN};
use crate::consts::{MAINT_HALF, SIFT_SEG_BYKEY, SIFT_SEG_UNIT, SIFT_SEG_VERS};
use crate::core::SiftColBatchC;
use crate::core::batch::{sift_cbatch_bytes, sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset};
use crate::core::batch_copy::merge_batches;
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::maint::maintenance_hooks::segment_bound;
use crate::maint::merge::hooks::{seg_spans_rs, sift_cpg_mrg_wbuf_decoded_cb};
use crate::maint::pick::{SbSpansC, sift_rs_maint_spans_apart};
use crate::maint::pick_orch::{RewriteViewC, sift_rs_maint_seg_key_range};
use crate::maint::sift_rs_maint_is_partition;
use crate::root::verify_orch::SiftDirPartC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::net_exports::net_uncovered;
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::retain_prefix;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_core::sys::root::range::{SiftBound, SiftRange, sift_range_apart};
pub(crate) struct MergeWindowRs<'a> {
    cx: &'a HostMemCtx,
    schema: &'a SiftColSchema,
    budget: usize,
    pub(super) peak: usize,
    used: Vec<&'a mut SiftColBatchC>,
    idle: Vec<&'a mut SiftColBatchC>,
}
impl<'a> MergeWindowRs<'a> {
    pub(super) fn new(cx: &'a HostMemCtx, schema: &'a SiftColSchema, inputs: c_int, budget: usize) -> Self {
        let cap = inputs.max(0) as usize + 1;
        Self { cx, schema, budget, peak: 0, used: Vec::with_capacity(cap), idle: Vec::with_capacity(2 * cap) }
    }
    pub(super) fn take(&mut self) -> Result<&'a mut SiftColBatchC, SiftError> {
        if let Some(b) = self.idle.pop() {
            return Ok(b);
        }
        unsafe { sift_cbatch_create(self.cx.as_ptr(), self.schema).as_mut() }
            .ok_or_else(|| SiftError::invariant("missing merge batch"))
    }
    pub(super) fn give(&mut self, b: &'a mut SiftColBatchC) -> Result<(), SiftError> {
        unsafe { sift_cbatch_release(Some(b))? };
        self.idle.push(b);
        Ok(())
    }
    fn bytes(&self) -> usize {
        self.used.iter().map(|b| unsafe { sift_cbatch_bytes(Some(b)) }).sum()
    }
    fn fold(&mut self, sb: u32) -> Result<(), SiftError> {
        let done = self.take()?;
        let rows = self.used.iter().map(|b| b.nrows).sum();
        unsafe {
            sift_cbatch_reset(done, sb);
            sift_cbatch_reserve(Some(done), rows)?;
            merge_batches(done, self.used.iter().map(|batch| &**batch))?;
            self.peak = self.peak.max(self.bytes() + sift_cbatch_bytes(Some(done)));
        }
        self.recycle()?;
        self.used.push(done);
        Ok(())
    }
    pub(super) fn add(&mut self, b: &'a mut SiftColBatchC, sb: u32) -> Result<(), SiftError> {
        if self.used.len() >= 2 && self.bytes() + unsafe { sift_cbatch_bytes(Some(b)) } > self.budget {
            self.fold(sb)?;
        }
        self.used.push(b);
        Ok(())
    }
    pub(super) fn rows(&mut self, sb: u32) -> Result<Option<(&SiftColBatchC, usize)>, SiftError> {
        if self.used.len() > 1 {
            self.fold(sb)?;
        }
        Ok(self.used.first().map(|b| (&**b, self.peak)))
    }
    fn recycle(&mut self) -> Result<(), SiftError> {
        while let Some(b) = self.used.pop() {
            self.give(b)?;
        }
        Ok(())
    }
    pub(super) fn written(&mut self) -> Result<(), SiftError> {
        self.peak = self.peak.max(self.bytes());
        self.recycle()
    }
}
pub(crate) fn sift_rs_maint_keycut_spans(seg: Segment<'_>) -> SbSpansC {
    let mut spans = SbSpansC::default();
    for sb in seg.units() {
        if let Some((_, hi)) = spans.ranges.last_mut()
            && sb.id <= hi.saturating_add(1)
        {
            *hi = (*hi).max(sb.id);
        } else {
            spans.ranges.push((sb.id, sb.id));
        }
    }
    spans
}
/// The segments of a scope that a merge would take.
#[derive(Default)]
pub(super) struct ScopeChain {
    pub(super) bytes: u64,
    pub(super) rows: u64,
    pub(super) runs: bool,
    /// Whether the key ranges follow each other and no segment has dead rows.
    pub(super) chained: bool,
}
pub(super) fn scope_chain(
    index: &HostRel,
    scx: &mut PgMemCtx<'_>,
    sel: &[SiftSegEntry],
    leaf: c_int,
) -> Result<ScopeChain, SiftError> {
    let index = index.as_ptr();
    let mut chain = ScopeChain::default();
    let (mut lo, mut hi) = (vec![0i64; sel.len().max(1)], vec![0i64; sel.len().max(1)]);
    for (i, e) in sel.iter().enumerate() {
        if e.flags & SIFT_SEG_DIRTY != 0 {
            return Ok(chain);
        }
        chain.bytes += e.bytes;
        chain.rows += e.ndocs;
        unsafe {
            let seg = cseg_open_impl(&*index, e, scx.mcxt())?;
            let range = sift_rs_maint_seg_key_range(seg, leaf);
            let closed = cseg_close_impl(seg);
            (lo[i], hi[i]) = range?;
            closed?;
            scx.reset()?;
        }
    }
    let n = sel.len() as c_int;
    chain.chained = crate::maint::merge::sift_rs_col_key_chain(&lo[..n as usize], &hi[..n as usize], &mut chain.runs);
    Ok(chain)
}
/// Whether reads have spent more on a write buffer than its seal costs.
///
/// # Safety
/// `segs` are segments of the open index `index`, and `meta` is its metadata.
pub(super) unsafe fn wbuf_read_due(
    index: &HostRel,
    meta: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    segs: &[SiftSegEntry],
    least: f64,
) -> Result<bool, SiftError> {
    let index_ref = index;
    for e in segs.iter().filter(|e| e.kind == SIFT_SEG_WBUF_OPEN) {
        let paid = unsafe { sift_cpg_mrg_wbuf_decoded_cb(index_ref, meta, e.seg_gen) } as f64 * 5900.0;
        if paid < MAINT_HALF * 18600.0 * least {
            continue;
        }
        let (rows, _) = unsafe { sift_rs_cwbuf_summary(&*index, &*ptr::from_ref(e).cast())? };
        if rows as f64 >= least && paid >= MAINT_HALF * 18600.0 * rows as f64 {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Whether a merge of `sel` gains nothing: more than `vac_cap` bytes without dead rows whose key ranges are apart.
pub(super) fn clean_apart(
    index: &HostRel,
    scx: &HostMemCtx,
    sel: &[SiftSegEntry],
    vac_cap: u64,
) -> Result<bool, SiftError> {
    let (index, scx) = (index.as_ptr(), scx.as_ptr());
    let clean = sel.iter().all(|e| e.flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS) == 0);
    if !clean || sel.iter().map(|e| e.bytes).sum::<u64>() <= vac_cap {
        return Ok(false);
    }
    let mut open = Vec::with_capacity(sel.len());
    let spans: Result<Vec<SbSpansC>, SiftError> = sel
        .iter()
        .map(|e| {
            let mut spans = SbSpansC::default();
            unsafe {
                let seg = cseg_open_impl(&*index, e, sift_pg_base::pg::context(scx))?;
                open.push(seg);
                seg_spans_rs(seg, &mut spans)?;
            }
            Ok(spans)
        })
        .collect();
    let apart = spans.map(|spans| sift_rs_maint_spans_apart(&spans, 1));
    for seg in open {
        let _ = cseg_close_impl(seg);
    }
    apart
}
/// The segments that can become partitions as they are: their positions in `segs` and their lower bounds, in order.
///
/// # Safety
/// `segs` are segments of the open index `index`, and nothing else uses the context `scx`.
pub(super) unsafe fn adoptable_partitions(
    index: &HostRel,
    scx: &mut PgMemCtx<'_>,
    segs: &[SiftSegEntry],
) -> Result<Vec<(usize, SiftBound)>, SiftError> {
    let index = index.as_ptr();
    let (mut ranges, mut bytes, mut found) = (Vec::<SiftRange>::new(), Vec::new(), Vec::new());
    for (i, e) in segs.iter().enumerate() {
        if e.kind != SIFT_SEG_IMMUTABLE
            || e.flags & SIFT_SEG_SCOPE != 0
            || e.flags & SIFT_SEG_BYKEY == 0
            || !sift_rs_maint_is_partition(e)
        {
            continue;
        }
        let range = unsafe {
            let seg = cseg_open_impl(&*index, e, scx.mcxt())?;
            let step = segment_bound(seg, false)
                .and_then(|lo| lo.map_or(Ok(None), |lo| Ok(segment_bound(seg, true)?.map(|hi| SiftRange { lo, hi }))));
            let closed = cseg_close_impl(seg);
            let range = step?;
            closed?;
            scx.reset()?;
            range
        };
        if let Some(range) = range {
            ranges.push(range);
            bytes.push(e.bytes);
            found.push(i);
        }
    }
    if ranges.is_empty() {
        return Ok(Vec::new());
    }
    let mut pick = vec![0u32; ranges.len()];
    let n = unsafe { sift_range_apart(ranges.as_ptr(), bytes.as_ptr(), ranges.len() as u32, pick.as_mut_ptr()) };
    Ok(pick[..n as usize].iter().map(|&p| (found[p as usize], ranges[p as usize].lo)).collect())
}

pub(crate) unsafe fn sift_rs_maint_view_match_parts(
    vr: &mut RewriteViewC<'_>,
    entries_sl: &[SiftSegEntry],
    parts: &[SiftDirPartC],
    bad_lineage_out: &mut u64,
) -> bool {
    unsafe {
        let imm_sl = &vr.imm;
        let part_sl = &mut vr.part;
        for pk in parts {
            let mut sized = false;
            for e in &entries_sl[pk.first as usize..(pk.first + pk.n) as usize] {
                sized |= sift_rs_maint_is_partition(e);
            }
            if !sized {
                continue;
            }
            let mut bound = SiftBound::default();
            if !sift_pg_core::sys::root::range::sift_bound_unpack(pk.lo.as_ptr(), &mut bound) {
                *bad_lineage_out = pk.lineage;
                return false;
            }
            for e in &entries_sl[pk.first as usize..(pk.first + pk.n) as usize] {
                let egen = e.seg_gen;
                for (i, imm_e) in imm_sl.iter().enumerate() {
                    if imm_e.seg_gen == egen {
                        part_sl[i] = vr.lo.len() as i32;
                    }
                }
            }
            vr.lo.push(bound);
        }
        true
    }
}
/// Moves the entries that are not partitions to the front and returns their number.
pub(super) fn keep_overlays(segs: &mut [SiftSegEntry]) -> usize {
    retain_prefix(segs, |e| e.kind != SIFT_SEG_IMMUTABLE || !sift_rs_maint_is_partition(e))
}
pub(crate) fn sift_rs_maint_merge_filter_snap(segs: &mut [SiftSegEntry], force: bool) -> (c_int, c_int) {
    let mut nimm = 0;
    let kept = retain_prefix(segs, |e| {
        let live = e.flags & 0x0008 == 0;
        nimm += i32::from(live && e.kind == 1);
        live && (force || e.flags & SIFT_SEG_UNIT == 0)
    }) as c_int;
    (nimm, kept)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_maint_merge_par_plan(
    sel: &[SiftSegEntry],
    cut: bool,
    wk_in: c_int,
    after_build: bool,
    part_kb: u64,
    par_bytes: u64,
    dir_wide_max: u64,
    cpoint_build_rows: u64,
    wk_out: &mut c_int,
    ns_out: &mut c_int,
) -> bool {
    let (mut b, mut rw) = (0u64, 0u64);
    for e in sel {
        b += e.bytes;
        rw += e.ndocs;
    }
    let sh = (part_kb * 1024 / 4 * 3).max(1);
    let mut ns = if cut { ((b + sh - 1) / sh).clamp(1, dir_wide_max) as i32 } else { wk_in.min(2) + 1 };
    let ok = if cut { ns >= if after_build { 3 } else { 2 } } else { b >= par_bytes };
    if !ok {
        return false;
    }
    let wk = if cut && !after_build {
        wk_in.min(ns - 1)
    } else if !cut {
        wk_in.min(2)
    } else {
        wk_in
    };
    let row_ns = ((rw + cpoint_build_rows - 1) / cpoint_build_rows).min(dir_wide_max) as i32;
    ns = ns.max(row_ns);
    *wk_out = wk;
    *ns_out = ns;
    true
}
/// What the segments of an index say about a rewrite. `listed`, `dirty` and `over_listed` count units.
#[derive(Default)]
pub(super) struct RewriteTally {
    pub(super) rows: u64,
    pub(super) listed: u64,
    pub(super) dirty: u64,
    pub(super) over_listed: u64,
    pub(super) stale: bool,
}
/// Counts the segments of a view and closes them.
///
/// # Safety
/// `view` is an open view, and its segments are not used again.
pub(super) fn rewrite_tally(view: &RewriteViewC<'_>, by_partition: bool) -> Result<RewriteTally, SiftError> {
    let mut tally = RewriteTally::default();
    let (entries, segs, stale, over, key_over) = (&view.imm, &view.seg, &view.stale, &view.over, &view.kover);
    for (i, (e, &seg)) in entries.iter().zip(segs).enumerate() {
        tally.rows += e.ndocs;
        if e.flags & SIFT_SEG_UNIT == 0 {
            let units = u64::from(seg.nsb);
            tally.listed += units;
            tally.stale |= stale[i];
            if e.flags & SIFT_SEG_DIRTY != 0 {
                let uncovered = net_uncovered(seg)?;
                tally.dirty += u64::from(uncovered);
            }
            let in_place = if by_partition { sift_rs_maint_is_partition(e) } else { !over[i] && !key_over[i] };
            if !in_place {
                tally.over_listed += units;
            }
        }
        cseg_close_impl(seg)?;
    }
    Ok(tally)
}
