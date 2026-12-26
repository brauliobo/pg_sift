//! Live C-ABI cutover for `src/col/f1/scan/prune_point.c`.

use crate::f1::wbuf::core_wbuf::corrupt_index;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f1::abi::src::SiftColSourceC;
use crate::f1::abi::ws::{
    SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_LE, SIFT_COLOP_LT, col_nwords, r3_a_ctest_make_try,
    sift_r3_mcxt_switch,
};
use crate::f1::common::err_from_buf;
use crate::f1::common::invariant_err;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::core::ctest::{SiftCTestC, SiftColPredC};
use crate::f1::scan::source::seg_test_impl;
use crate::f1::scan::{
    ColCursorC, PruneRangeC, SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINT_TIDS,
    SIFT_COLOP_PREFIX, SIFT_CORDER_MAX_KEYS, SIFT_CORDER_MAX_ROWS, SIFT_CPOINT_CHUNK_MIN,
    SIFT_CPOINT_DENSE_ROWS, SIFT_CPOINT_DENSE_SHARE, SIFT_CPOINT_MAX_KEYS, SIFT_CPOINT_MAX_RANGE,
    SIFT_CPOINT_MIN_KEYS, SIFT_CPOINT_UNIT_KEYS, SIFT_CT_LUT, SIFT_CT_RANGE, SIFT_CT_SET,
    SIFT_CUNIT_UNKNOWN, bit_test, r3_c_cseg_dict_codes_try, r3_c_cseg_dict_places_try,
    r3_c_cseg_dirty_try, r3_c_cseg_gorder_tids_group_range_try, r3_c_cseg_gorder_tids_group_try,
    r3_c_cseg_gorder_tids_groups_try, r3_c_cseg_gorder_tids_keys_try, r3_c_cseg_gorder_tids_try,
    r3_c_cseg_keyed, r3_c_cseg_point_count, r3_c_cseg_point_is_tid, r3_c_cseg_point_nkeys,
    r3_c_cseg_point_rows_try, r3_c_cseg_point_stream_open_places_try,
    r3_c_cseg_point_stream_open_try, r3_c_cseg_point_tids_try, r3_c_cseg_unit_of_block,
    r3_c_cseg_unit_sb, r3_c_rel_name,
};
use crate::f1::seg::SiftColSegmentC;
use crate::f1::wbuf::{SiftSegEntryC, block_sb, key_block};
use crate::flip5_agg_exec::sift_host_realloc_huge;

const SIFT_CTID_FILTER: u32 = 64;

/// Direct infallible C-ABI export of `scan_window_empty`.
///
/// # Safety
/// `keep` and `pr` must be valid pointers.
pub unsafe extern "C" fn scan_window_empty(keep: *const u64, pr: *const PruneRangeC) -> bool {
    // SAFETY: `pr` is valid.
    let p = unsafe { &*pr };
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
        // SAFETY: `keep` covers `[a, b)`.
        if (unsafe { *keep.add(w as usize) } & m) != 0 {
            return false;
        }
    }
    true
}

unsafe fn scan_point_keys(t: &SiftCTestC) -> Option<Vec<i64>> {
    match t.kind {
        SIFT_CT_SET => {
            if t.nset == 0 || (t.nset as c_int) > SIFT_CPOINT_MAX_KEYS {
                return None;
            }
            // SAFETY: `t.set` holds `t.nset` `i64` keys.
            let sl = unsafe { core::slice::from_raw_parts(t.set, t.nset as usize) };
            Some(sl.to_vec())
        }
        SIFT_CT_RANGE => {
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
        SIFT_CT_LUT => {
            if t.hi < 0 || t.lo >= i64::from(t.lutbits) {
                return None;
            }
            let lo_clamped = t.lo.max(0);
            let hi_clamped = t.hi.min(i64::from(t.lutbits - 1));
            let w0 = (lo_clamped as u32) / 64;
            let w1 = (hi_clamped as u32) / 64 + 1;
            let mut n = 0u32;
            for w in w0..w1 {
                // SAFETY: `t.lut` covers `t.lutbits` bits.
                n += unsafe { *t.lut.add(w as usize) }.count_ones();
            }
            if n == 0 || (n as c_int) > SIFT_CPOINT_MAX_KEYS {
                return None;
            }
            let mut keys = Vec::with_capacity(n as usize);
            for w in w0..w1 {
                // SAFETY: `t.lut[w]` is valid.
                let mut bits = unsafe { *t.lut.add(w as usize) };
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

unsafe fn units_within(keep: *const u64, held: *const u64, nw: usize) -> bool {
    for w in 0..nw {
        // SAFETY: `keep` and `held` hold `nw` words.
        if unsafe { *keep.add(w) & !*held.add(w) } != 0 {
            return false;
        }
    }
    true
}

unsafe fn keep_some(nsb: u32, keep: *const u64) -> bool {
    let nw = col_nwords(nsb as usize);
    let last_w = (nsb / 64) as usize;
    let last_mask = (1u64 << (nsb % 64)) - 1;
    for w in 0..nw {
        // SAFETY: `keep` holds `nw` words.
        let mut v = unsafe { *keep.add(w) };
        if w == last_w {
            v &= last_mask;
        }
        if v != 0 {
            return true;
        }
    }
    false
}

unsafe fn point_lazy_adopt(c: &mut ColCursorC, i: c_int, keep: *mut u64) -> Result<(), SiftError> {
    // SAFETY: `c.seg` points to a valid `SiftColSegment`.
    let nsb = unsafe { (*(c.seg as *const SiftColSegmentC)).nsb };
    let nw = col_nwords(nsb as usize);
    // SAFETY: allocates in CurrentMemoryContext.
    c.pkept = unsafe { pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, false)? }.cast();
    // SAFETY: copies `keep` and zeroes `ppend` and `keep`.
    unsafe {
        ptr::copy_nonoverlapping(keep, c.pkept, nw);
        c.ppend = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)?.cast();
        ptr::write_bytes(keep, 0, nw);
    }
    c.ptids = true;
    c.ppred = i;
    Ok(())
}

unsafe fn listed_unit(seg: *mut c_void, key: u64) -> Result<u32, SiftError> {
    // SAFETY: queries unit of block.
    let u = unsafe { r3_c_cseg_unit_of_block(seg, key_block(key)) };
    if u == SIFT_CUNIT_UNKNOWN {
        return Err(invariant_err(
            "sift_col: the addresses of a segment cut by key name no unit",
        ));
    }
    // SAFETY: `seg` points to a valid `SiftColSegment`.
    let sg = unsafe { &*(seg as *const SiftColSegmentC) };
    if u >= sg.nsb {
        // SAFETY: `r3_c_rel_name` returns a valid NUL-terminated C string.
        let name = unsafe { CStr::from_ptr(r3_c_rel_name(sg.index)).to_string_lossy() };
        return Err(corrupt_index(format!(
            "sift_col index \"{name}\" lists the address {key:x}, which is in no unit of its segment"
        )));
    }
    Ok(u)
}

unsafe fn emit_tids(
    src: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    keep: *mut u64,
    tids: *const u64,
    n: u32,
) -> Result<bool, SiftError> {
    let seg = c.seg;
    let sp = src as *mut SiftColSourceC;
    // SAFETY: `seg` and `sp` point to valid `SiftColSegment` / `SiftColSource`.
    let (nsb, flags, mut nptid, mut capptid, mut ptid) = unsafe {
        (
            (*(seg as *const SiftColSegmentC)).nsb,
            (*sp).flags,
            (*sp).nptid,
            (*sp).capptid,
            (*sp).ptid,
        )
    };
    let nw = col_nwords(nsb as usize);
    let emit = (flags & SIFT_COLO_POINT_TIDS) != 0;
    c.prun = nptid;
    let mut has = vec![0u64; nw];
    let mut done = vec![0u64; nw];
    if n > 0 && nptid > 0 {
        // SAFETY: `tids[0]` and `ptid[nptid - 1]` are valid.
        if unsafe { *tids < *ptid.add((nptid - 1) as usize) } {
            // SAFETY: writes `sp->ptid_unsorted`.
            unsafe { (*sp).ptid_unsorted = true };
        }
    }
    let mut last = u32::MAX;
    let mut k = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    while k < n {
        // SAFETY: advances one superblock run in `tids`.
        let (u, e) = unsafe { next_tid_unit_run(seg, tids, n, k, &mut last, &mut has)? };
        let run_len = e - k;
        // SAFETY: checks `keep` and `dirty` when emitting.
        let clean =
            if emit && unsafe { bit_test(keep, u) } && !(c.others && run_len > SIFT_CTID_FILTER) {
                let mut dirty = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: queries liveness via `SIFT_HOST_TRY`.
                    unsafe { r3_c_cseg_dirty_try(seg, u, &mut dirty, eb) }
                })?;
                !dirty
            } else {
                false
            };
        if clean {
            if nptid + run_len > capptid {
                capptid = 64u32.max((capptid * 2).max(nptid + run_len));
                let bytes = (capptid as usize) * size_of::<u64>();
                if ptid.is_null() {
                    // SAFETY: allocates in CurrentMemoryContext.
                    ptid = unsafe { pg_alloc(ptr::null_mut(), bytes, 8, false)? }.cast();
                } else {
                    // SAFETY: huge repalloc via `SIFT_HOST_TRY`.
                    let out_p = unsafe { sift_host_realloc_huge(ptid.cast(), bytes, &mut eb) };
                    if out_p.is_null() {
                        let st = if eb.status != 0 {
                            SiftStatus::from_u32(eb.status)
                        } else {
                            SiftStatus::ErrOom
                        };
                        return Err(err_from_buf(st, &eb));
                    }
                    ptid = out_p.cast();
                }
            }
            // SAFETY: copies `run_len` TIDs into `ptid + nptid`.
            unsafe {
                ptr::copy_nonoverlapping(
                    tids.add(k as usize),
                    ptid.add(nptid as usize),
                    run_len as usize,
                )
            };
            nptid += run_len;
            done[(u >> 6) as usize] |= 1u64 << (u & 63);
        }
        k = e;
    }
    // SAFETY: stores updated `ptid`, `nptid`, `capptid` and updates `keep`.
    unsafe {
        (*sp).ptid = ptid;
        (*sp).nptid = nptid;
        (*sp).capptid = capptid;
        for w in 0..nw {
            *keep.add(w) &= has[w] & !done[w];
        }
    }
    if (flags & SIFT_COLO_POINT_ROWS) != 0 {
        c.ptidv = tids as *mut u64;
        c.nptidv = n;
    }
    c.ptids = true;
    c.ppred = i;
    Ok(true)
}

unsafe fn prune_point_tids(
    src: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    keys: &[i64],
    keep: *mut u64,
) -> Result<bool, SiftError> {
    let seg = c.seg;
    // SAFETY: `seg` and `src` point to valid `SiftColSegment` / `SiftColSource`.
    let (nsb, seg_gen, flags, mcxt) = unsafe {
        let sg = &*(seg as *const SiftColSegmentC);
        let sp = &*(src as *const SiftColSourceC);
        (sg.nsb, sg.entry.seg_gen, sp.flags, sp.mcxt)
    };
    let nw = col_nwords(nsb as usize);
    let emit = (flags & SIFT_COLO_POINT_TIDS) != 0;
    let nkeys = keys.len() as c_int;
    if emit && c.rhint != u32::MAX {
        // SAFETY: queries point directory stats.
        let pnk = unsafe { r3_c_cseg_point_nkeys(seg, col) };
        if pnk > 0 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `r3_c_cseg_point_count`.
            let pcnt = unsafe { r3_c_cseg_point_count(seg, col) };
            if f64::from(c.rhint) * 4.0 < f64::from(nkeys) * (pcnt as f64) / (pnk as f64) {
                return Ok(false);
            }
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `keep_some`.
    if emit && (flags & SIFT_COLO_POINT_LAZY) != 0 && !c.others && unsafe { keep_some(nsb, keep) } {
        let mut ps: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: opens point stream via `SIFT_HOST_TRY`.
            unsafe { r3_c_cseg_point_stream_open_try(seg, col, keys.as_ptr(), nkeys, &mut ps, eb) }
        })?;
        if !ps.is_null() {
            c.ps = ps;
            // SAFETY: adopts lazy stream.
            unsafe { point_lazy_adopt(c, i, keep)? };
            return Ok(true);
        }
    }
    let cache_hit = !c.pc_tids.is_null()
        && c.pc_gen == seg_gen
        && c.pc_col == col
        && c.pc_nkeys == nkeys
        // SAFETY: `c.pc_keys` is valid and readable for the slice length.
        && unsafe { core::slice::from_raw_parts(c.pc_keys, keys.len()) == keys }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `units_within`.
        && unsafe { units_within(keep, c.pc_keep, nw) };
    let (tids, n) = if cache_hit {
        (c.pc_tids as *const u64, c.pc_n)
    } else {
        // SAFETY: switches into `src->mcxt` for cached TIDs and always restores `old`.
        let old = unsafe { sift_r3_mcxt_switch(mcxt) };
        let res = (|| -> Result<Option<(*mut u64, u32)>, SiftError> {
            let mut tids_out: *mut u64 = ptr::null_mut();
            let mut n_out: u32 = 0;
            let mut found = false;
            crate::guard::host_try(|eb| {
                // SAFETY: reads point TIDs via `SIFT_HOST_TRY`.
                unsafe {
                    r3_c_cseg_point_tids_try(
                        seg,
                        col,
                        keys.as_ptr(),
                        nkeys,
                        keep,
                        &mut tids_out,
                        &mut n_out,
                        &mut found,
                        eb,
                    )
                }
            })?;
            if !found {
                return Ok(None);
            }
            // SAFETY: replaces cached keys/keep/tids in `mcxt`.
            unsafe {
                pg_free(c.pc_tids.cast());
                pg_free(c.pc_keys.cast());
                pg_free(c.pc_keep.cast());
                c.pc_keys = pg_alloc(
                    ptr::null_mut(),
                    keys.len().max(1) * size_of::<i64>(),
                    8,
                    false,
                )?
                .cast();
                if !keys.is_empty() {
                    ptr::copy_nonoverlapping(keys.as_ptr(), c.pc_keys, keys.len());
                }
                c.pc_keep = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, false)?.cast();
                ptr::copy_nonoverlapping(keep, c.pc_keep, nw);
                c.pc_gen = seg_gen;
                c.pc_col = col;
                c.pc_nkeys = nkeys;
                c.pc_tids = if !tids_out.is_null() {
                    tids_out
                } else {
                    pg_alloc(ptr::null_mut(), size_of::<u64>(), 8, false)?.cast()
                };
                c.pc_n = n_out;
            }
            Ok(Some((c.pc_tids, n_out)))
        })();
        // SAFETY: restores previous MemoryContext.
        unsafe { sift_r3_mcxt_switch(old) };
        let Some((t, cnt)) = res? else {
            return Ok(false);
        };
        (t as *const u64, cnt)
    };
    // SAFETY: emits TIDs into `src`.
    unsafe { emit_tids(src, c, i, keep, tids, n) }
}

unsafe fn intersect_tids(
    src: *mut c_void,
    c: &mut ColCursorC,
    keep: *mut u64,
    tids: *const u64,
    n: u32,
) -> Result<bool, SiftError> {
    let seg = c.seg;
    let sp = src as *mut SiftColSourceC;
    // SAFETY: `seg` and `sp` point to valid `SiftColSegment` / `SiftColSource`.
    let (nsb, nptid, ptid) = unsafe {
        (
            (*(seg as *const SiftColSegmentC)).nsb,
            (*sp).nptid,
            (*sp).ptid,
        )
    };
    let nw = col_nwords(nsb as usize);
    let mut has = vec![0u64; nw];
    let mut last = u32::MAX;
    let mut k = 0u32;
    while k < n {
        // SAFETY: marks unit bit for each superblock run in `tids`.
        let (_, e) = unsafe { next_tid_unit_run(seg, tids, n, k, &mut last, &mut has)? };
        k = e;
    }
    let nrun = nptid - c.prun;
    // SAFETY: `ptid + c.prun` holds `nrun` sorted keys.
    let run = unsafe { ptid.add(c.prun as usize) };
    let mut m = 0u32;
    let mut j = 0u32;
    for i in 0..nrun {
        // SAFETY: `i < nrun`.
        let ri = unsafe { *run.add(i as usize) };
        // SAFETY: `tids.add` is valid and within bounds per caller contract.
        while j < n && unsafe { *tids.add(j as usize) } < ri {
            j += 1;
        }
        // SAFETY: `tids.add` is valid and within bounds per caller contract.
        if j < n && unsafe { *tids.add(j as usize) } == ri {
            // SAFETY: `m <= i < nrun`.
            unsafe { *run.add(m as usize) = ri };
            m += 1;
        }
    }
    // SAFETY: updates `sp->nptid` and intersects `keep`.
    unsafe {
        (*sp).nptid = c.prun + m;
        for (w, &mask) in has.iter().enumerate().take(nw) {
            *keep.add(w) &= mask;
        }
    }
    Ok(true)
}

unsafe fn next_tid_unit_run(
    seg: *mut c_void,
    tids: *const u64,
    n: u32,
    k: u32,
    last: &mut u32,
    has: &mut [u64],
) -> Result<(u32, u32), SiftError> {
    // SAFETY: `k < n` and `tids` covers `n` elements.
    let tk = unsafe { *tids.add(k as usize) };
    let sb = block_sb(key_block(tk));
    // SAFETY: `seg` is valid; resolves unit of `tk`.
    let u = if *last != u32::MAX && unsafe { r3_c_cseg_unit_sb(seg, *last) } == sb {
        *last
    } else {
        // SAFETY: resolves unit containing `tk`.
        unsafe { listed_unit(seg, tk)? }
    };
    let mut e = k + 1;
    // SAFETY: `tids` covers `n` elements.
    while e < n && block_sb(key_block(unsafe { *tids.add(e as usize) })) == sb {
        e += 1;
    }
    has[(u >> 6) as usize] |= 1u64 << (u & 63);
    *last = u;
    Ok((u, e))
}

unsafe fn gorder_tids_ok(src: *const c_void, c: &ColCursorC, group: bool) -> Option<u32> {
    // SAFETY: `c.seg` and `src` point to valid `SiftColSegment` / `SiftColSource`.
    let (keyed, flags, nptid) = unsafe {
        let sg = c.seg as *const SiftColSegmentC;
        let sp = &*(src as *const SiftColSourceC);
        (
            r3_c_cseg_keyed(ptr::addr_of!((*sg).entry).cast::<SiftSegEntryC>()),
            sp.flags,
            sp.nptid,
        )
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
    src: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    keep: *mut u64,
    tids: *const u64,
    n: u32,
) -> Result<bool, SiftError> {
    if c.ptids {
        // SAFETY: intersects with existing segment run.
        unsafe { intersect_tids(src, c, keep, tids, n) }
    } else {
        // SAFETY: emits new segment run.
        unsafe { emit_tids(src, c, i, keep, tids, n) }
    }
}

pub(super) unsafe fn prune_gorder_tids_with(
    src: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    keep: *mut u64,
    primary: impl FnOnce(u32, &mut *mut u64, &mut u32, &mut bool, *mut SiftErrBuf) -> SiftStatus,
    fallback: impl FnOnce(u32, &mut *mut u64, &mut u32, &mut bool, *mut SiftErrBuf) -> SiftStatus,
) -> Result<bool, SiftError> {
    // SAFETY: checks gorder eligibility.
    let Some(limit) = (unsafe { gorder_tids_ok(src, c, false) }) else {
        return Ok(false);
    };
    let mut tids: *mut u64 = ptr::null_mut();
    let mut n: u32 = 0;
    let mut ok = false;
    crate::guard::host_try(|eb| primary(limit, &mut tids, &mut n, &mut ok, eb))?;
    if !ok {
        crate::guard::host_try(|eb| fallback(limit, &mut tids, &mut n, &mut ok, eb))?;
    }
    if !ok {
        return Ok(false);
    }
    // SAFETY: adopts returned TIDs.
    unsafe { gorder_tids_adopt(src, c, i, keep, tids, n) }
}

pub(crate) unsafe fn scan_prune_range_tids_impl(
    src: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    lo: i64,
    hi: i64,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    let seg = c.seg;
    // SAFETY: queries gorder range TIDs and adopts them.
    unsafe {
        prune_gorder_tids_with(
            src,
            c,
            i,
            keep,
            |lim, t, n, ok, eb| r3_c_cseg_gorder_tids_try(seg, col, lo, hi, lim, t, n, ok, eb),
            |lim, t, n, ok, eb| {
                r3_c_cseg_gorder_tids_group_range_try(seg, col, lo, hi, lim, t, n, ok, eb)
            },
        )
    }
}

mod entry;
pub(crate) use entry::*;
