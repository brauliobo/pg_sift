use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, ctest_make_try};
use crate::common::{err_from_buf, invariant_err};
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::scan::source::seg_test_impl;
use crate::scan::{
    COL_TEST_LUT, COL_TEST_RANGE, COL_TEST_SET, ColCursorC, PruneRangeC, SIFT_COL_CMP_PREFIX, SIFT_COLO_POINT_LAZY,
    SIFT_COLO_POINT_ROWS, SIFT_COLO_POINT_TIDS, SIFT_CORDER_MAX_KEYS, SIFT_CORDER_MAX_ROWS, SIFT_CPOINT_CHUNK_MIN,
    SIFT_CPOINT_DENSE_ROWS, SIFT_CPOINT_DENSE_SHARE, SIFT_CPOINT_MAX_KEYS, SIFT_CPOINT_MAX_RANGE, SIFT_CPOINT_MIN_KEYS,
    SIFT_CPOINT_UNIT_KEYS, SIFT_CUNIT_UNKNOWN, cseg_keyed, cseg_point_count, cseg_point_is_tid, cseg_point_nkeys,
    cseg_unit_of_block, cseg_unit_sb,
};
use crate::seg::SiftColSegmentC;
use crate::seg::gorder::{exports, scan};
use crate::seg::hooks::seg_checked;
use crate::seg::points::{point_addresses, point_rows};
use crate::seg::points_stream::{dict_codes, point_stream_open, point_stream_open_places};
use crate::seg::segment::Segment;
use crate::wbuf::core_wbuf::corrupt_index;
use crate::wbuf::{block_sb, key_block};
use core::ffi::c_int;
use core::ptr;
use sift_abi::bits::mask_words;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::sift_host_realloc_huge;
use sift_pg_base::guard::free_opt;
use sift_pg_base::pg::mem::alloc_slice_current;
use sift_pg_base::pg::{McxtOps, McxtRef, RelFields};
const SIFT_CTID_FILTER: u32 = 64;
pub fn scan_window_empty(keep: &[u64], p: &PruneRangeC) -> bool {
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
fn scan_point_keys(t: &SiftCTestC) -> Option<Vec<i64>> {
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
                let mut n = 0u32;
                for w in w0..w1 {
                    n += (*t.lut.add(w as usize)).count_ones();
                }
                if n == 0 || (n as i32) > SIFT_CPOINT_MAX_KEYS {
                    return None;
                }
                let mut keys = Vec::with_capacity(n as usize);
                for w in w0..w1 {
                    let mut bits = *t.lut.add(w as usize);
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
unsafe fn point_lazy_adopt(c: &mut ColCursorC, i: c_int, keep: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        c.pkept = alloc_slice_current(keep)?;
        c.ppend = crate::common::pg_alloc_aligned(None, core::mem::size_of_val(keep), 8, true)?.cast();
        keep.fill(0);
        c.ptids = true;
        c.ppred = i;
        Ok(())
    }
}
unsafe fn listed_unit(seg: Segment<'_>, key: u64) -> Result<u32, SiftError> {
    unsafe {
        let u = cseg_unit_of_block(seg, key_block(key));
        if u == SIFT_CUNIT_UNKNOWN {
            return Err(invariant_err("sift_col: the addresses of a segment cut by key name no unit"));
        }
        let sg = &*seg;
        if u >= sg.nsb {
            let name = &(*sg.index).name();
            return Err(corrupt_index(format!(
                "sift_col index \"{name}\" lists the address {key:x}, which is in no unit of its segment"
            )));
        }
        Ok(u)
    }
}
unsafe fn emit_tids(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    keep: &mut [u64],
    tids: &[u64],
) -> Result<bool, SiftError> {
    unsafe {
        let n = tids.len() as u32;
        let seg = Segment::from_ref(&*c.seg);
        let (nsb, flags, mut nptid, mut capptid, mut ptid) = (seg.nsb, src.flags, src.nptid, src.capptid, src.ptid);
        let nw = mask_words(nsb as usize);
        let emit = (flags & SIFT_COLO_POINT_TIDS) != 0;
        c.prun = nptid;
        let mut has = vec![0u64; nw];
        let mut done = vec![0u64; nw];
        if n > 0 && nptid > 0 {
            if tids[0] < *ptid.add((nptid - 1) as usize) {
                src.ptid_unsorted = true;
            }
        }
        let mut last = u32::MAX;
        let mut k = 0u32;
        let mut eb = SiftErrBuf::default();
        loop {
            if k >= n {
                break;
            }
            let (u, e) = next_tid_unit_run(seg, tids, k, &mut last, &mut has)?;
            let run_len = e - k;
            let clean = if emit
                && (keep[u as usize / 64] & (1u64 << (u % 64)) != 0)
                && !(c.others && run_len > SIFT_CTID_FILTER)
            {
                let dirty = crate::seg::core::unit_dirty(seg, u)?;
                !dirty
            } else {
                false
            };
            if clean {
                if nptid + run_len > capptid {
                    capptid = 64u32.max((capptid * 2).max(nptid + run_len));
                    let bytes = (capptid as usize) * size_of::<u64>();
                    if ptid.is_null() {
                        ptid = crate::common::pg_alloc_aligned(None, bytes, 8, false)?.cast();
                    } else {
                        let out_p = sift_host_realloc_huge(ptid.cast(), bytes, &mut eb);
                        if out_p.is_null() {
                            let st = if eb.status != 0 { SiftStatus::from_u32(eb.status) } else { SiftStatus::ErrOom };
                            return Err(err_from_buf(st, &eb));
                        }
                        ptid = out_p.cast();
                    }
                }
                sift_pg_base::guard::write_slice(ptid.add(nptid as usize), &tids[k as usize..e as usize]);
                nptid += run_len;
                done[(u >> 6) as usize] |= 1u64 << (u & 63);
            }
            k = e;
        }
        src.ptid = ptid;
        src.nptid = nptid;
        src.capptid = capptid;
        for w in 0..nw {
            keep[w] &= has[w] & !done[w];
        }
        c.ptids = true;
        c.ppred = i;
        Ok(true)
    }
}
unsafe fn prune_point_tids(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    keys: &[i64],
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let seg = Segment::from_ref(&*c.seg);
        let (nsb, seg_gen, flags, mcxt) = {
            let sg = &*seg;
            (sg.nsb, sg.entry.seg_gen, src.flags, src.mcxt)
        };
        let nw = mask_words(nsb as usize);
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
        if emit && (flags & SIFT_COLO_POINT_LAZY) != 0 && !c.others && keep_some(nsb, keep) {
            let cx = McxtRef::from_raw(ptr::null_mut());
            if let Some(ps) = seg_checked(seg, |s| point_stream_open(s, col, keys, cx))? {
                c.ps = ptr::from_mut(ps).cast();
                point_lazy_adopt(c, i, keep)?;
                return Ok(true);
            }
        }
        let cache_hit = !c.pc_tids.is_null()
            && c.pc_gen == seg_gen
            && c.pc_col == col
            && c.pc_nkeys == nkeys
            && crate::guard::opt_slice(c.pc_keys, keys.len()) == keys
            && keep.iter().zip(crate::guard::opt_slice(c.pc_keep, nw)).all(|(&cur, &held)| cur & !held == 0);
        if !cache_hit {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
            let Some(tids) = seg_checked(seg, |s| point_addresses(s, col, keys, keep))? else { return Ok(false) };
            let new_keys = alloc_slice_current(keys)?;
            let new_keep = alloc_slice_current(keep)?;
            let new_tids = alloc_slice_current(&tids)?;
            free_opt(c.pc_tids);
            free_opt(c.pc_keys);
            free_opt(c.pc_keep);
            c.pc_keys = new_keys;
            c.pc_keep = new_keep;
            c.pc_gen = seg_gen;
            c.pc_col = col;
            c.pc_nkeys = nkeys;
            c.pc_tids = new_tids;
            c.pc_n = tids.len() as u32;
        }
        if flags & SIFT_COLO_POINT_ROWS != 0 {
            c.ptidv = c.pc_tids;
            c.nptidv = c.pc_n;
        }
        emit_tids(src, c, i, keep, crate::guard::opt_slice(c.pc_tids, c.pc_n as usize))
    }
}
unsafe fn intersect_tids(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    keep: &mut [u64],
    tids: &[u64],
) -> Result<bool, SiftError> {
    unsafe {
        let seg = Segment::from_ref(&*c.seg);
        let n = tids.len() as u32;
        let (nsb, nptid, ptid) = (seg.nsb, src.nptid, src.ptid);
        let nw = mask_words(nsb as usize);
        let mut has = vec![0u64; nw];
        let mut last = u32::MAX;
        let mut k = 0u32;
        loop {
            if k >= n {
                break;
            }
            let (_, e) = next_tid_unit_run(seg, tids, k, &mut last, &mut has)?;
            k = e;
        }
        let nrun = nptid - c.prun;
        let run = ptid.add(c.prun as usize);

        let (mut m, mut j) = (0u32, 0usize);
        for i in 0..nrun {
            let ri = *run.add(i as usize);
            j += tids[j..].iter().take_while(|&&t| t < ri).count();
            if j < tids.len() && tids[j] == ri {
                *run.add(m as usize) = ri;
                m += 1;
            }
        }
        src.nptid = c.prun + m;
        for (w, &mask) in has.iter().enumerate().take(nw) {
            keep[w] &= mask;
        }
        Ok(true)
    }
}
unsafe fn next_tid_unit_run(
    seg: Segment<'_>,
    tids: &[u64],
    k: u32,
    last: &mut u32,
    has: &mut [u64],
) -> Result<(u32, u32), SiftError> {
    unsafe {
        let tk = tids[k as usize];
        let sb = block_sb(key_block(tk));
        let u = if *last != u32::MAX && cseg_unit_sb(seg, *last) == sb { *last } else { listed_unit(seg, tk)? };

        let e = k + 1 + tids[(k + 1) as usize..].iter().take_while(|&&t| block_sb(key_block(t)) == sb).count() as u32;
        has[(u >> 6) as usize] |= 1u64 << (u & 63);
        *last = u;
        Ok((u, e))
    }
}
unsafe fn gorder_tids_ok(src: &SiftColSourceC, c: &ColCursorC, group: bool) -> Option<u32> {
    let (keyed, flags, nptid) = unsafe {
        let sg = c.seg as *const SiftColSegmentC;
        (cseg_keyed(&*sg), src.flags, src.nptid)
    };
    let flag_ok = if group {
        (flags & (SIFT_COLO_POINT_TIDS | SIFT_COLO_POINT_ROWS)) != 0
    } else {
        (flags & (SIFT_COLO_POINT_TIDS | SIFT_COLO_POINT_ROWS)) == SIFT_COLO_POINT_TIDS
    };
    if !c.prow.is_null() || !c.ps.is_null() || keyed || !flag_ok {
        return None;
    }
    let mut limit = SIFT_CORDER_MAX_ROWS;
    if c.ptids {
        limit = limit.min(256u32.max(8u32.saturating_mul(nptid - c.prun)));
    }
    Some(limit)
}
unsafe fn gorder_tids_adopt(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    keep: &mut [u64],
    tids: &[u64],
) -> Result<bool, SiftError> {
    unsafe {
        if c.ptids {
            return intersect_tids(src, c, keep, tids);
        }
        if src.flags & SIFT_COLO_POINT_ROWS != 0 {
            c.ptidv = alloc_slice_current(tids)?;
            c.nptidv = tids.len() as u32;
        }
        emit_tids(src, c, i, keep, tids)
    }
}
pub(crate) unsafe fn scan_prune_range_tids_impl(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    lo: i64,
    hi: i64,
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    let seg = unsafe { Segment::from_ref(&*c.seg) };
    unsafe {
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
}
mod entry;
pub(crate) use entry::*;
