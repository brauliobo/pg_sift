use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT};
use crate::common::invariant_err;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::scan::{
    COL_TEST_LUT, COL_TEST_RANGE, COL_TEST_SET, ColCursor, PruneRange, SIFT_COL_CMP_PREFIX, SIFT_COLO_POINT_LAZY,
    SIFT_COLO_POINT_ROWS, SIFT_COLO_POINT_TIDS, SIFT_CORDER_MAX_KEYS, SIFT_CORDER_MAX_ROWS, SIFT_CPOINT_CHUNK_MIN,
    SIFT_CPOINT_DENSE_ROWS, SIFT_CPOINT_DENSE_SHARE, SIFT_CPOINT_MAX_KEYS, SIFT_CPOINT_MAX_RANGE, SIFT_CPOINT_MIN_KEYS,
    SIFT_CPOINT_UNIT_KEYS, SIFT_CUNIT_UNKNOWN, cseg_keyed, cseg_point_count, cseg_point_is_tid, cseg_point_nkeys,
    cseg_unit_of_block,
};

use crate::seg::gorder::{exports, scan};
use crate::seg::hooks::seg_checked;
use crate::seg::points::{point_addresses, point_rows};
use crate::seg::points_stream::{PointStream, dict_codes, point_stream_open, point_stream_open_places};
use crate::seg::segment::Segment;
use crate::wbuf::core_wbuf::corrupt_index;
use crate::wbuf::{block_sb, key_block};
use core::ffi::c_int;
use sift_abi::bits::mask_words;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, RelFields};
const SIFT_CTID_FILTER: u32 = 64;
pub fn scan_window_empty(keep: &[u64], p: &PruneRange<'_>) -> bool {
    let a = p.ulo / 64;
    let b = p.uhi.div_ceil(64);
    for w in a..b {
        let mut m = u64::MAX;
        if w == a {
            m &= u64::MAX << (p.ulo % 64);
        }
        if w == b - 1 && (p.uhi % 64) != 0 {
            m &= (1u64 << (p.uhi % 64)) - 1;
        }
        if (keep[w as usize] & m) != 0 {
            return false;
        }
    }
    true
}
unsafe fn scan_point_keys(t: &SiftCTestC) -> Option<Vec<i64>> {
    unsafe {
        match t.kind {
            COL_TEST_SET => {
                if t.nset == 0 || (t.nset as i32) > SIFT_CPOINT_MAX_KEYS {
                    return None;
                }
                let sl = crate::guard::opt_slice(t.set, t.nset as usize);
                Some(sl.to_vec())
            }
            COL_TEST_RANGE => {
                if t.lo > t.hi || (t.hi as u64).wrapping_sub(t.lo as u64) >= SIFT_CPOINT_MAX_RANGE {
                    return None;
                }
                let n = ((t.hi as u64).wrapping_sub(t.lo as u64) + 1) as usize;
                let mut keys = Vec::with_capacity(n);
                for i in 0..n {
                    keys.push((t.lo as u64).wrapping_add(i as u64) as i64);
                }
                Some(keys)
            }
            COL_TEST_LUT => {
                if t.hi < 0 || t.lo >= i64::from(t.lutbits) {
                    return None;
                }
                let lo_clamped = t.lo.max(0);
                let hi_clamped = t.hi.min(i64::from(t.lutbits - 1));
                let (w0, w1) = ((lo_clamped as u32) / 64, (hi_clamped as u32) / 64 + 1);
                let words = &crate::guard::opt_slice(t.lut, t.lutbits.div_ceil(64) as usize)[w0 as usize..w1 as usize];
                let n: u32 = words.iter().map(|w| w.count_ones()).sum();
                if n == 0 || (n as i32) > SIFT_CPOINT_MAX_KEYS {
                    return None;
                }
                let mut keys = Vec::with_capacity(n as usize);
                for (w, &mut_bits) in (w0..).zip(words) {
                    let mut bits = mut_bits;
                    while bits != 0 {
                        let k = i64::from(w) * 64 + i64::from(bits.trailing_zeros());
                        if k >= lo_clamped && k <= t.hi {
                            keys.push(k);
                        }
                        bits &= bits - 1;
                    }
                }
                if keys.is_empty() { None } else { Some(keys) }
            }
            _ => None,
        }
    }
}
fn keep_some(nsb: u32, keep: &[u64]) -> bool {
    let (whole, tail) = keep.split_at(nsb as usize / 64);
    whole.iter().any(|&w| w != 0) || (nsb % 64 != 0 && tail[0] & ((1u64 << (nsb % 64)) - 1) != 0)
}
fn listed_unit(seg: Segment<'_>, key: u64) -> Result<u32, SiftError> {
    let u = cseg_unit_of_block(seg, key_block(key));
    if u == SIFT_CUNIT_UNKNOWN {
        return Err(invariant_err("sift_col: the addresses of a segment cut by key name no unit"));
    }
    let sg = &*seg;
    if u >= sg.nsb {
        let name = unsafe { (*sg.index).name() };
        return Err(corrupt_index(format!(
            "sift_col index \"{name}\" lists the address {key:x}, which is in no unit of its segment"
        )));
    }
    Ok(u)
}
fn emit_tids(
    src: &mut SiftColSourceC,
    c: &mut ColCursor,
    i: c_int,
    keep: &mut [u64],
    tids: &[u64],
) -> Result<bool, SiftError> {
    let (nsb, flags) = (c.segment().nsb, src.flags);
    let nw = mask_words(nsb as usize);
    let emit = (flags & SIFT_COLO_POINT_TIDS) != 0;
    c.prun = src.ptid.len();
    let mut has = vec![0u64; nw];
    let mut done = vec![0u64; nw];
    src.ptid_unsorted |= tids.first().zip(src.ptid.last()).is_some_and(|(a, b)| a < b);
    let seg = c.segment();
    for run in tid_runs(tids) {
        let u = listed_unit(seg, run[0])?;
        let w = (u / 64) as usize;
        let bit = 1u64 << (u % 64);
        has[w] |= bit;
        if emit
            && keep[w] & bit != 0
            && !(c.others && run.len() > SIFT_CTID_FILTER as usize)
            && !crate::seg::core::unit_dirty(seg, u)?
        {
            src.ptid.extend_from_slice(run);
            done[w] |= bit;
        }
    }
    for w in 0..nw {
        keep[w] &= has[w] & !done[w];
    }
    c.ptids = true;
    c.ppred = i;
    Ok(true)
}
impl ColCursor {
    /// # Safety
    /// This cursor belongs to the source and releases its stream before the arena resets.
    unsafe fn start_lazy(
        &mut self,
        src: &SiftColSourceC,
        pred: c_int,
        keep: &mut [u64],
        open: impl for<'s> FnOnce(Segment<'s>, McxtRef<'s>) -> Result<Option<&'s mut PointStream<'s>>, SiftError>,
    ) -> Result<bool, SiftError> {
        if src.flags & SIFT_COLO_POINT_LAZY == 0 || self.others || !keep_some(self.segment().nsb, keep) {
            return Ok(false);
        }
        // SAFETY: scan begin drops every lazy cursor before resetting its arena. The segment outlives that arena.
        let stream = unsafe {
            let seg = Segment::from_ref(self.segment.as_ref());
            seg_checked(seg, |s| open(s, McxtRef::from_raw(src.scan)))?
        };
        let Some(stream) = stream else { return Ok(false) };
        self.lazy =
            Some(crate::scan::LazyPoints { stream: stream.into(), kept: keep.to_vec(), pending: vec![0; keep.len()] });
        keep.fill(0);
        self.ptids = true;
        self.ppred = pred;
        Ok(true)
    }
}
unsafe fn prune_point_tids(
    src: &mut SiftColSourceC,
    c: &mut ColCursor,
    i: c_int,
    col: c_int,
    keys: &[i64],
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    let seg = c.segment();
    let (seg_gen, flags) = (seg.entry.seg_gen, src.flags);
    let emit = (flags & SIFT_COLO_POINT_TIDS) != 0;
    let nkeys = keys.len() as i32;
    if emit && c.rhint != u32::MAX {
        let pnk = cseg_point_nkeys(seg, col);
        if pnk > 0 {
            let pcnt = cseg_point_count(seg, col);
            if f64::from(c.rhint) * 4.0 < f64::from(nkeys) * (pcnt as f64) / (pnk as f64) {
                return Ok(false);
            }
        }
    }
    if emit && unsafe { c.start_lazy(src, i, keep, |s, cx| point_stream_open(s, col, keys, cx))? } {
        return Ok(true);
    }
    let tids = if let Some(hit) = &c.points
        && hit.generation == seg_gen
        && hit.col == col
        && hit.keys == keys
        && hit.keep.len() == keep.len()
        && keep.iter().zip(&hit.keep).all(|(&cur, &held)| cur & !held == 0)
    {
        hit.tids.clone()
    } else {
        let Some(tids) = seg_checked(c.segment(), |s| point_addresses(s, col, keys, keep))? else { return Ok(false) };
        let tids: std::rc::Rc<[u64]> = tids.into();
        c.points = Some(crate::scan::PointCache {
            generation: seg_gen,
            col,
            keys: keys.to_vec(),
            tids: tids.clone(),
            keep: keep.to_vec(),
        });
        tids
    };
    if flags & SIFT_COLO_POINT_ROWS != 0 {
        c.ptidv = Some(tids.clone());
    }
    emit_tids(src, c, i, keep, &tids)
}
fn intersect_tids(
    src: &mut SiftColSourceC,
    c: &mut ColCursor,
    keep: &mut [u64],
    tids: &[u64],
) -> Result<bool, SiftError> {
    let seg = c.segment();
    let nw = mask_words(seg.nsb as usize);
    let mut has = vec![0u64; nw];
    for run in tid_runs(tids) {
        let u = listed_unit(seg, run[0])?;
        has[(u / 64) as usize] |= 1u64 << (u % 64);
    }
    let mut j = 0;
    let kept = sift_pg_base::guard::retain_prefix(&mut src.ptid[c.prun..], |&row| {
        j += tids[j..].iter().take_while(|&&t| t < row).count();
        tids.get(j) == Some(&row)
    });
    src.ptid.truncate(c.prun + kept);
    for (w, &mask) in has.iter().enumerate().take(nw) {
        keep[w] &= mask;
    }
    Ok(true)
}
fn tid_runs(tids: &[u64]) -> impl Iterator<Item = &[u64]> {
    tids.chunk_by(|&a, &b| block_sb(key_block(a)) == block_sb(key_block(b)))
}
fn gorder_tids_ok(src: &SiftColSourceC, c: &ColCursor, group: bool) -> Option<u32> {
    let (keyed, flags, nptid) = {
        let sg = c.segment();
        (cseg_keyed(&*sg), src.flags, src.ptid.len())
    };
    let flag_ok = if group {
        (flags & (SIFT_COLO_POINT_TIDS | SIFT_COLO_POINT_ROWS)) != 0
    } else {
        (flags & (SIFT_COLO_POINT_TIDS | SIFT_COLO_POINT_ROWS)) == SIFT_COLO_POINT_TIDS
    };
    if c.prow.is_some() || c.lazy.is_some() || keyed || !flag_ok {
        return None;
    }
    let mut limit = SIFT_CORDER_MAX_ROWS;
    if c.ptids {
        limit = limit.min(256u32.max(8u32.saturating_mul((nptid - c.prun) as u32)));
    }
    Some(limit)
}
fn gorder_tids_adopt(
    src: &mut SiftColSourceC,
    c: &mut ColCursor,
    i: c_int,
    keep: &mut [u64],
    tids: &[u64],
) -> Result<bool, SiftError> {
    if c.ptids {
        return intersect_tids(src, c, keep, tids);
    }
    if src.flags & SIFT_COLO_POINT_ROWS != 0 {
        c.ptidv = Some(tids.into());
    }
    emit_tids(src, c, i, keep, tids)
}
pub(crate) fn scan_prune_range_tids_impl(
    src: &mut SiftColSourceC,
    c: &mut ColCursor,
    i: c_int,
    col: c_int,
    lo: i64,
    hi: i64,
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    let seg = c.segment();
    let Some(limit) = gorder_tids_ok(src, c, false) else { return Ok(false) };
    let tids = match scan::gorder_tids(seg, col, false, (lo, hi), limit)? {
        Some(tids) => tids,
        None => {
            let Some(tids) = seg_checked(seg, |s| exports::gorder_tids_group_range(s, col, lo, hi, limit))? else {
                return Ok(false);
            };
            tids
        }
    };
    gorder_tids_adopt(src, c, i, keep, &tids)
}
mod entry;
pub(crate) use entry::*;
