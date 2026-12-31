use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN};
use crate::consts::{MAINT_HALF, SIFT_SEG_BYKEY, SIFT_SEG_UNIT, SIFT_SEG_VERS};
use crate::core::SiftColBatchC;
use crate::core::batch::{sift_cbatch_bytes, sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset};
use crate::core::batch_copy::sift_rs_cbatch_merge;
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::maint::maintenance_hooks::sift_cpg_mnt_seg_bound_cb;
use crate::maint::merge::hooks::{sift_cpg_mrg_spans_cb, sift_cpg_mrg_wbuf_decoded_cb};
use crate::maint::pick::{SbSpansC, SiftCSbSpanC, sift_rs_maint_spans_apart};
use crate::maint::pick_orch::{RewriteViewC, sift_rs_maint_seg_key_range};
use crate::maint::sift_rs_maint_is_partition;
use crate::pg::mcxt::host_mcxt_reset;
use crate::root::verify_orch::SiftDirPartC;
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::net_exports::sift_rs_cseg_net_uncovered;
use crate::table::col::api::SiftColSchema;
use crate::table::host_helpers::host_alloc;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::{opt_slice_mut, retain_prefix};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::range::{SiftBound, SiftRange, sift_range_apart};
#[derive(Debug)]
pub struct MergeWindowRs {
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    budget: usize,
    peak: usize,
    used: Vec<*mut SiftColBatchC>,
    idle: Vec<*mut SiftColBatchC>,
}
impl MergeWindowRs {
    fn take(&mut self) -> Result<*mut SiftColBatchC, SiftError> {
        if let Some(b) = self.idle.pop() {
            return Ok(b);
        }
        Ok(unsafe { sift_cbatch_create(self.cx, self.schema) })
    }
    fn give(&mut self, b: *mut SiftColBatchC) {
        unsafe { sift_cbatch_release(b) };
        self.idle.push(b);
    }
    fn bytes(&self) -> usize {
        self.used.iter().map(|&b| unsafe { sift_cbatch_bytes(b) }).sum()
    }
    fn fold(&mut self, sb: u32) -> Result<(), SiftError> {
        let done = self.take()?;
        let rows: u32 = self.used.iter().map(|&b| unsafe { (&*b).nrows }).sum();
        unsafe {
            sift_cbatch_reset(done, sb);
            sift_cbatch_reserve(done, rows);
        }
        let n = self.used.len() as i32;
        unsafe { host_result!(sift_rs_cbatch_merge(done, self.used.as_ptr(), n)) }?;
        let now = self.bytes() + unsafe { sift_cbatch_bytes(done) };
        if now > self.peak {
            self.peak = now;
        }
        let old = core::mem::take(&mut self.used);
        for b in old {
            self.give(b);
        }
        self.used.push(done);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_mw_begin(
    win_cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    inputs: c_int,
    budget: usize,
) -> *mut c_void {
    let cap = (inputs.max(0) as usize) + 1;
    let w = Box::new(MergeWindowRs {
        cx: win_cx,
        schema,
        budget,
        peak: 0,
        used: Vec::with_capacity(cap),
        idle: Vec::with_capacity(cap * 2),
    });
    Box::into_raw(w).cast()
}
pub(crate) unsafe extern "C" fn sift_rs_mw_free(w: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(w.cast::<MergeWindowRs>()) };
}
pub(crate) unsafe fn sift_rs_mw_take(w: *mut MergeWindowRs, out: &mut *mut SiftColBatchC) -> Result<(), SiftError> {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    let b = wr.take()?;
    *out = b;
    Ok(())
}
pub(crate) unsafe fn sift_rs_mw_add(w: *mut MergeWindowRs, b: *mut SiftColBatchC, sb: u32) -> Result<(), SiftError> {
    unsafe {
        let wr = &mut *w.cast::<MergeWindowRs>();
        if wr.used.len() >= 2 && wr.bytes() + sift_cbatch_bytes(b) > wr.budget {
            wr.fold(sb)?;
        }
        wr.used.push(b);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_mw_rows(
    w: *mut MergeWindowRs,
    sb: u32,
    out: &mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    if wr.used.len() > 1 {
        wr.fold(sb)?;
    }
    *out = if wr.used.len() == 1 { wr.used[0] } else { ptr::null_mut() };
    Ok(())
}
pub(crate) unsafe fn sift_rs_mw_written(w: *mut c_void) {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    wr.peak = wr.peak.max(wr.bytes());
    let old = core::mem::take(&mut wr.used);
    for b in old {
        wr.give(b);
    }
}
pub(crate) unsafe fn sift_rs_mw_discard(w: *mut c_void, b: *mut SiftColBatchC) {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    wr.give(b);
}
pub(crate) unsafe fn sift_rs_mw_peak(w: *const c_void) -> usize {
    unsafe { (&*w.cast::<MergeWindowRs>()).peak }
}
pub(crate) unsafe fn sift_rs_mw_context(w: *const MergeWindowRs) -> *mut HostMemCtx {
    unsafe { (&*w).cx }
}
pub(crate) unsafe fn sift_rs_maint_keycut_spans(
    seg: *const SiftColSegmentC,
    mcxt: *mut HostMemCtx,
    out: *mut SbSpansC,
) {
    unsafe {
        let s = &*seg;
        let nsb = s.nsb as usize;
        let r = (host_alloc(mcxt, nsb.max(1) * size_of::<SiftCSbSpanC>(), 8, false)).cast::<SiftCSbSpanC>();
        let r_sl = opt_slice_mut(r, nsb);
        let mut n = 0usize;
        for sb_ent in opt_slice(s.sbdir, nsb) {
            let id = sb_ent.id;
            if n > 0 && id <= r_sl[n - 1].hi.saturating_add(1) {
                r_sl[n - 1].hi = r_sl[n - 1].hi.max(id);
            } else {
                r_sl[n] = SiftCSbSpanC { lo: id, hi: id };
                n += 1;
            }
        }
        *out = SbSpansC { n: n as u32, _pad0: 0, r, by_tid: false, _pad1: [0; 7] };
    }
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
/// # Safety
/// `sel` are segments of the open index `index`, and nothing else uses the context `scx`.
pub(super) unsafe fn scope_chain(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    sel: &[SiftSegEntry],
    leaf: c_int,
) -> Result<ScopeChain, SiftError> {
    let mut chain = ScopeChain::default();
    let (mut lo, mut hi) = (vec![0i64; sel.len().max(1)], vec![0i64; sel.len().max(1)]);
    for (i, e) in sel.iter().enumerate() {
        if e.flags & SIFT_SEG_DIRTY != 0 {
            return Ok(chain);
        }
        chain.bytes += e.bytes;
        chain.rows += e.ndocs;
        unsafe {
            let seg = cseg_open_impl(index, e, scx)?;
            let range = sift_rs_maint_seg_key_range(seg, leaf, &mut lo[i], &mut hi[i]);
            let closed = cseg_close_impl(seg);
            range?;
            closed?;
            host_mcxt_reset(scx)?;
        }
    }
    let n = sel.len() as c_int;
    chain.chained = unsafe { crate::maint::merge::sift_rs_col_key_chain(lo.as_ptr(), hi.as_ptr(), n, &mut chain.runs) };
    Ok(chain)
}
/// Whether reads have spent more on a write buffer than its seal costs.
///
/// # Safety
/// `segs` are segments of the open index `index`, and `meta` is its metadata.
pub(super) unsafe fn wbuf_read_due(
    index: *mut HostRel,
    meta: *const c_void,
    segs: &[SiftSegEntry],
    least: f64,
) -> Result<bool, SiftError> {
    for e in segs.iter().filter(|e| e.kind == SIFT_SEG_WBUF_OPEN) {
        let paid = unsafe { sift_cpg_mrg_wbuf_decoded_cb(index, meta, e.seg_gen) } as f64 * 5900.0;
        if paid < MAINT_HALF * 18600.0 * least {
            continue;
        }
        let (mut rows, mut pages) = (0u64, 0u64);
        unsafe { sift_rs_cwbuf_summary(index, ptr::from_ref(e).cast(), &mut rows, &mut pages) }?;
        if rows as f64 >= least && paid >= MAINT_HALF * 18600.0 * rows as f64 {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Whether a merge of `sel` gains nothing: more than `vac_cap` bytes without dead rows whose key ranges are apart.
///
/// # Safety
/// `sel` are segments of the open index `index`, and `scx` is the current context.
pub(super) unsafe fn clean_apart(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    sel: &[SiftSegEntry],
    vac_cap: u64,
) -> Result<bool, SiftError> {
    let clean = sel.iter().all(|e| e.flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS) == 0);
    if !clean || sel.iter().map(|e| e.bytes).sum::<u64>() <= vac_cap {
        return Ok(false);
    }
    let mut open = Vec::with_capacity(sel.len());
    let spans: Result<Vec<SbSpansC>, SiftError> = sel
        .iter()
        .map(|e| {
            let mut spans = SbSpansC { n: 0, _pad0: 0, r: ptr::null(), by_tid: false, _pad1: [0; 7] };
            unsafe {
                let seg = cseg_open_impl(index, e, scx)?;
                open.push(seg);
                sift_cpg_mrg_spans_cb(seg, &mut spans);
            }
            Ok(spans)
        })
        .collect();
    let apart = spans.map(|spans| unsafe { sift_rs_maint_spans_apart(spans.as_ptr(), spans.len() as c_int, 1) });
    for seg in open {
        let _ = unsafe { cseg_close_impl(seg) };
    }
    apart
}
/// The segments that can become partitions as they are: their positions in `segs` and their lower bounds, in order.
///
/// # Safety
/// `segs` are segments of the open index `index`, and nothing else uses the context `scx`.
pub(super) unsafe fn adoptable_partitions(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    segs: &[SiftSegEntry],
) -> Result<Vec<(usize, SiftBound)>, SiftError> {
    let (mut ranges, mut bytes, mut found) = (Vec::<SiftRange>::new(), Vec::new(), Vec::new());
    for (i, e) in segs.iter().enumerate() {
        if e.kind != SIFT_SEG_IMMUTABLE
            || e.flags & SIFT_SEG_SCOPE != 0
            || e.flags & SIFT_SEG_BYKEY == 0
            || !sift_rs_maint_is_partition(e)
        {
            continue;
        }
        let mut range: SiftRange = FromZeros::new_zeroed();
        let bounded = unsafe {
            let seg = cseg_open_impl(index, e, scx)?;
            let bounded = (|| -> Result<bool, SiftError> {
                Ok(seg_bound(seg, false, &mut range.lo)? && seg_bound(seg, true, &mut range.hi)?)
            })();
            let closed = cseg_close_impl(seg);
            let bounded = bounded?;
            closed?;
            host_mcxt_reset(scx)?;
            bounded
        };
        if bounded {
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
unsafe fn seg_bound(seg: *mut SiftColSegmentC, high: bool, bound: &mut SiftBound) -> Result<bool, SiftError> {
    let mut known = false;
    unsafe { host_result!(sift_cpg_mnt_seg_bound_cb(seg, high, bound, &mut known)) }?;
    Ok(known)
}
pub(crate) unsafe fn sift_rs_maint_view_match_parts(
    vr: &mut RewriteViewC,
    entries: *const SiftSegEntry,
    parts: &[SiftDirPartC],

    bad_lineage_out: &mut u64,
) -> bool {
    unsafe {
        let n = vr.n.max(0) as usize;
        let imm_sl = opt_slice(vr.imm, n);
        let part_sl = opt_slice_mut(vr.part, n);
        let max_e = parts.iter().map(|pk| (pk.first + pk.n) as usize).max().unwrap_or(0);
        let entries_sl = opt_slice(entries, max_e);
        for pk in parts {
            let mut sized = false;
            for e in &entries_sl[pk.first as usize..(pk.first + pk.n) as usize] {
                sized |= sift_rs_maint_is_partition(e);
            }
            if !sized {
                continue;
            }
            let dst = vr.lo.add(vr.np as usize);
            if !sift_pg_core::sys::root::range::sift_bound_unpack(pk.lo.as_ptr(), dst) {
                *bad_lineage_out = pk.lineage;
                return false;
            }
            for e in &entries_sl[pk.first as usize..(pk.first + pk.n) as usize] {
                let egen = e.seg_gen;
                for (i, imm_e) in imm_sl.iter().enumerate() {
                    if imm_e.seg_gen == egen {
                        part_sl[i] = vr.np;
                    }
                }
            }
            vr.np += 1;
        }
        true
    }
}
/// Moves the entries that are not partitions to the front and returns their number.
pub(super) fn keep_overlays(segs: &mut [SiftSegEntry]) -> usize {
    retain_prefix(segs, |e| e.kind != SIFT_SEG_IMMUTABLE || !sift_rs_maint_is_partition(e))
}
pub(crate) unsafe fn sift_rs_maint_merge_filter_snap(
    segs: *mut SiftSegEntry,
    nsegs_io: &mut c_int,
    force: bool,
) -> c_int {
    unsafe {
        let total = (*nsegs_io).max(0) as usize;
        let entries = opt_slice_mut(segs, total);
        let mut nimm = 0;
        *nsegs_io = retain_prefix(entries, |e| {
            let live = e.flags & 0x0008 == 0;
            nimm += i32::from(live && e.kind == 1);
            live && (force || e.flags & SIFT_SEG_UNIT == 0)
        }) as i32;
        nimm
    }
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
pub(super) unsafe fn rewrite_tally(view: &RewriteViewC, by_partition: bool) -> Result<RewriteTally, SiftError> {
    let mut tally = RewriteTally::default();
    let n = view.n.max(0) as usize;
    let (entries, segs, stale, over, key_over) = unsafe {
        (
            opt_slice(view.imm, n),
            opt_slice(view.seg, n),
            opt_slice(view.stale, n),
            opt_slice(view.over, n),
            opt_slice(view.kover, n),
        )
    };
    for (i, (e, &seg)) in entries.iter().zip(segs).enumerate() {
        tally.rows += e.ndocs;
        if e.flags & SIFT_SEG_UNIT == 0 {
            let units = u64::from(unsafe { (*seg).nsb });
            tally.listed += units;
            tally.stale |= stale[i];
            if e.flags & SIFT_SEG_DIRTY != 0 {
                let mut uncovered = 0u32;
                unsafe { sift_rs_cseg_net_uncovered(seg, &mut uncovered) }?;
                tally.dirty += u64::from(uncovered);
            }
            let in_place = if by_partition { sift_rs_maint_is_partition(e) } else { !over[i] && !key_over[i] };
            if !in_place {
                tally.over_listed += units;
            }
        }
        unsafe { cseg_close_impl(seg) }?;
    }
    Ok(tally)
}
