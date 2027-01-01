use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SiftColSelC, SiftColUnitC, cseg_zone, sift_r3_mcxt_reset};
use crate::consts::SIFT_COLZ_OVERFLOW;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::SiftColPruneC;
use crate::core::{SiftCZoneC, SiftColBatchC};
use crate::leaf::scan_visibility::{invariant_fail_try, vis_reset_pages};
use crate::scan::filter::make_test_impl;
use crate::scan::prune::{scan_keep_cached_impl, scan_prune_segment_impl};
use crate::scan::unit::{ScanUnit, col_super_take_impl, segments_current_impl};
use crate::scan::view_mem::sift_rs_scan_load_mem;
use crate::scan::{
    COL_TEST_CACHE, COLO_TABLE, ColCursor, DictionaryTest, ScanBatch, SiftColCountersC, bits_count, check_access_try,
    close_pg_try, cseg_dict_search_try, cseg_live_try, host_fail, jitter, set_ones,
};
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColDef;
use core::ffi::c_int;

use core::ptr;
use sift_abi::bits::mask_words;
use sift_abi::heap::{heapify, sift_down};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::free_opt;

/// C-ABI mirror of `SiftF2Bound`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF2BoundC {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}
/// # Safety
/// The source retains the batch until its scan ends.
pub(crate) unsafe fn scan_add_mem_impl(src: &mut SiftColSourceC, batch: &SiftColBatchC, lane: bool, xstamp: u32) {
    src.memseq += 1;
    src.mem.push(ScanBatch { b: core::ptr::NonNull::from(batch), id: src.memseq, lane, xstamp });
}
pub(crate) unsafe fn seg_test_impl(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    def: &SiftColDef,
    p: &SiftColPredC,
    t: &mut SiftCTestC,
) -> Result<(), SiftError> {
    unsafe {
        if p.nvals < 1 {
            let d = cseg_dict_search_try(seg, p.col, p.op)?;
            return make_test_impl(&mut src.cnt.tests_made, def, d, p, t);
        }
        let segment = core::ptr::NonNull::from(seg.record());
        if let Some(hit) = src.tests.iter().find(|entry| entry.segment == segment && entry.key.matches(p)) {
            *t = hit.test;
        } else {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(src.mcxt);
            let d = cseg_dict_search_try(seg, p.col, p.op)?;
            make_test_impl(&mut src.cnt.tests_made, def, d, p, t)?;
            let entry = DictionaryTest {
                segment,
                key: crate::scan::prune::PredicateKey::capture(p, def.store),
                test: SiftCTestC { pred: core::ptr::null(), ..*t },
            };
            if src.tests.len() < COL_TEST_CACHE {
                src.tests.push(entry);
            } else {
                let old = core::mem::replace(&mut src.tests[src.next_test], entry);
                free_opt(old.test.lut.cast_mut());
                free_opt(old.test.set.cast_mut());
                src.next_test = (src.next_test + 1) % COL_TEST_CACHE;
            }
        }
        t.pred = p;
        Ok(())
    }
}
#[inline]
fn zone_better(b: &SiftF2BoundC, x: &SiftCZoneC, y: &SiftCZoneC) -> bool {
    if b.desc { x.max > y.max } else { x.min < y.min }
}
fn best_at_end(src: &SiftColSourceC) -> Result<bool, SiftError> {
    let Some((bcol, bound)) = src.bound else { return Ok(false) };
    let bound = unsafe { bound.as_ref() };
    let mut votes = 0i32;
    for cursor in &src.cursors {
        let seg = cursor.segment();
        let nsb = seg.nsb;
        if nsb < 2 {
            continue;
        }
        let (first, last) = (cseg_zone(seg, bcol, 0)?, cseg_zone(seg, bcol, nsb - 1)?);
        votes += i32::from(zone_better(bound, &last, &first)) - i32::from(zone_better(bound, &first, &last));
    }
    Ok(votes > 0)
}
fn bound_excludes(src: &SiftColSourceC, c: &ColCursor, u: u32) -> Result<bool, SiftError> {
    let Some((bcol, bound)) = src.bound else { return Ok(false) };
    let b = unsafe { bound.as_ref() };
    if !b.active {
        return Ok(false);
    }
    let z = cseg_zone(c.segment(), bcol, u)?;
    if (z.flags & SIFT_COLZ_OVERFLOW) != 0 || z.nnull >= z.nvals || (b.nulls_first && z.nnull > 0) {
        return Ok(false);
    }
    if b.ties {
        Ok(if b.desc { z.max < b.value } else { z.min > b.value })
    } else {
        Ok(if b.desc { z.max <= b.value } else { z.min >= b.value })
    }
}
fn cursor_fwd(cnt: &mut SiftColCountersC, c: &mut ColCursor) -> bool {
    while c.cur < c.end {
        let w = (c.cur / 64) as usize;
        let b = c.cur % 64;
        let kept = c.masks().keep[w] >> b;
        if (kept & 1) != 0 {
            break;
        }
        let step = if kept != 0 { kept.trailing_zeros() } else { 64 - b };
        let run = step.min(c.end - c.cur);
        cnt.units_pruned += run as u64;
        let mask = if run == 64 { u64::MAX } else { (1u64 << run) - 1 };
        cnt.units_set += ((c.masks().setcut[w] >> b) & mask).count_ones() as u64;
        c.cur += run;
    }
    c.cur < c.end
}
fn cursor_prev(cnt: &mut SiftColCountersC, c: &mut ColCursor) -> bool {
    while c.end > c.cur {
        let u = c.end - 1;
        if sift_abi::bits::bit_test(&c.masks().keep, u as usize) {
            break;
        }
        cnt.units_pruned += 1;
        cnt.units_set += u64::from(sift_abi::bits::bit_test(&c.masks().setcut, u as usize));
        c.end -= 1;
    }
    c.end > c.cur
}
fn cursor_unit(back: bool, c: &ColCursor) -> u32 {
    if back { c.end - 1 } else { c.cur }
}
fn cursor_step(back: bool, c: &mut ColCursor) {
    if back {
        c.end -= 1;
    } else {
        c.cur += 1;
    }
}
fn walk_rank(back: bool, sb: u32) -> u32 {
    if back { u32::MAX - 1 - sb } else { sb }
}
fn cursor_head(src: &mut SiftColSourceC, i: usize) -> Option<u64> {
    let c = &mut src.cursors[i];
    let ok = if src.back { cursor_prev(&mut src.cnt, c) } else { cursor_fwd(&mut src.cnt, c) };
    if !ok {
        return None;
    }
    let u = cursor_unit(src.back, c);
    let seg = c.segment();
    let rank = walk_rank(src.back, seg.units()[u as usize].id);
    Some((u64::from(rank) << 32) | i as u64)
}
fn cursor_heap_top(src: &mut SiftColSourceC) -> Option<usize> {
    if !src.hvalid {
        src.chead.clear();
        for i in 0..src.cursors.len() {
            if let Some(head) = cursor_head(src, i) {
                src.chead.push(head);
            }
        }
        heapify(&mut src.chead, u64::lt);
        src.hvalid = true;
    } else if src.hstale {
        let i = src.chead[0] as u32 as usize;
        if let Some(head) = cursor_head(src, i) {
            src.chead[0] = head;
        } else {
            src.chead.swap_remove(0);
        }
        sift_down(&mut src.chead, 0, u64::lt);
    }
    src.hstale = false;
    src.chead.first().map(|&head| head as u32 as usize)
}
fn cursor_best(src: &mut SiftColSourceC) -> Result<Option<usize>, SiftError> {
    while let Some(i) = cursor_heap_top(src) {
        let c = &src.cursors[i];
        if !bound_excludes(src, c, cursor_unit(src.back, c))? {
            return Ok(Some(i));
        }
        src.cnt.units_pruned += 1;
        cursor_step(src.back, &mut src.cursors[i]);
        src.hstale = true;
    }
    Ok(None)
}
fn cursor_next_kept(back: bool, c: &ColCursor, u: u32) -> u32 {
    let kept = |&x: &u32| sift_abi::bits::bit_test(&c.masks().keep, x as usize);
    if back { (c.cur..u).rev().find(kept) } else { (u + 1..c.end).find(kept) }.unwrap_or(u32::MAX)
}
pub(crate) unsafe fn sift_rs_col_sel_alloc(src: &SiftColSourceC, n: u32) -> Result<SiftColSelC, SiftError> {
    use sift_pg_base::pg::McxtOps;
    let nwords = mask_words(n as usize);
    let bits = src.unit.arena().alloc_zeroed_slice::<u64>(nwords + 1)?;
    Ok(SiftColSelC { n, nwords: nwords as u32, bits: bits.as_mut_ptr(), count: 0 })
}
pub mod ops;
pub use ops::*;

impl SiftColSourceC {
    pub(crate) fn release_unit(&mut self) {
        if let Some(i) = self.unit.cursor.take() {
            crate::seg::unitbuf::unit_give_back(self.cursors[i].segment().record().state());
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ColumnScanSource(Option<OpenScanSource>);
#[derive(Debug)]
struct OpenScanSource {
    handle: core::ptr::NonNull<SiftColSourceC>,
    snapshot: core::ptr::NonNull<sift_abi::HostSnap>,
    flags: u32,
}
impl ColumnScanSource {
    /// # Safety
    /// The relations, snapshot and scan context must remain live until close.
    pub(crate) unsafe fn open(
        heap: &sift_abi::HostRel,
        index: &sift_abi::HostRel,
        snap: &sift_abi::HostSnap,
        cx: &sift_abi::HostMemCtx,
        flags: u32,
        keys: Option<&SiftKeyRangeC>,
    ) -> Result<Self, SiftError> {
        let handle = unsafe { sift_rs_col_open(heap, index, snap, cx, flags, None, keys)? };
        Ok(Self(Some(OpenScanSource {
            handle: core::ptr::NonNull::from(handle),
            snapshot: core::ptr::NonNull::from(snap),
            flags,
        })))
    }
    pub(crate) fn get(&mut self) -> Result<&mut SiftColSourceC, SiftError> {
        let open = self.0.as_mut().ok_or_else(|| SiftError::invariant("scan source is not open"))?;
        Ok(unsafe { open.handle.as_mut() })
    }
    pub(crate) unsafe fn reuse(
        &mut self,
        snap: &sift_abi::HostSnap,
        flags: u32,
        keys: Option<&SiftKeyRangeC>,
    ) -> Result<bool, SiftError> {
        let Some(open) = &mut self.0 else { return Ok(false) };
        unsafe {
            let src = open.handle.as_mut();
            Ok(sift_rs_col_current(src)?
                && open.flags == flags
                && open.snapshot == core::ptr::NonNull::from(snap)
                && sift_col_covers(src, keys))
        }
    }
    pub(crate) fn close(&mut self) -> Result<Option<i64>, SiftError> {
        let Some(mut open) = self.0.take() else { return Ok(None) };
        unsafe {
            let src = open.handle.as_mut();
            let dirty = src.cnt.dirty_rows;
            sift_pg_base::host_result!(close_pg_try(src))?;
            Ok(Some(dirty as i64))
        }
    }
}
