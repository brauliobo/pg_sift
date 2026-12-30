use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, col_nwords, ctest_make_try,
};
use crate::common::host_out;
use crate::common::{err_from_buf, invariant_err};
use crate::common::{pg_alloc_aligned as pg_alloc, pg_free};
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::scan::source::seg_test_impl;
use crate::scan::{
    COL_TEST_LUT, COL_TEST_RANGE, COL_TEST_SET, ColCursorC, PruneRangeC, SIFT_COL_CMP_PREFIX,
    SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINT_TIDS, SIFT_CORDER_MAX_KEYS,
    SIFT_CORDER_MAX_ROWS, SIFT_CPOINT_CHUNK_MIN, SIFT_CPOINT_DENSE_ROWS, SIFT_CPOINT_DENSE_SHARE,
    SIFT_CPOINT_MAX_KEYS, SIFT_CPOINT_MAX_RANGE, SIFT_CPOINT_MIN_KEYS, SIFT_CPOINT_UNIT_KEYS,
    SIFT_CUNIT_UNKNOWN, bit_test, cseg_dict_codes_try, cseg_dict_places_try,
    cseg_gorder_tids_group_range_try, cseg_gorder_tids_group_try, cseg_gorder_tids_groups_try,
    cseg_gorder_tids_keys_try, cseg_gorder_tids_try, cseg_keyed, cseg_point_count,
    cseg_point_is_tid, cseg_point_nkeys, cseg_point_rows_try, cseg_point_stream_open_places_try,
    cseg_point_stream_open_try, cseg_point_tids_try, cseg_unit_of_block, cseg_unit_sb,
};
use crate::seg::SiftColSegmentC;
use crate::wbuf::core_wbuf::corrupt_index;
use crate::wbuf::{SiftSegEntryC, block_sb, key_block};
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::sift_host_realloc_huge;
const SIFT_CTID_FILTER: u32 = 64;
pub unsafe fn scan_window_empty(keep: *const u64, p: &PruneRangeC) -> bool {
    unsafe {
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
            if (*keep.add(w as usize) & m) != 0 {
                return false;
            }
        }
        true
    }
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
unsafe fn units_within(keep: *const u64, held: *const u64, nw: usize) -> bool {
    for w in 0..nw {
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
    unsafe {
        let nsb = (*(c.seg as *const SiftColSegmentC)).nsb;
        let nw = col_nwords(nsb as usize);
        c.pkept = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, false)?.cast();
        sift_pg_base::guard::copy_opt(keep, c.pkept, nw);
        c.ppend = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)?.cast();
        sift_pg_base::zero::zero_slice(keep, nw);
        c.ptids = true;
        c.ppred = i;
        Ok(())
    }
}
unsafe fn listed_unit(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    key: u64,
) -> Result<u32, SiftError> {
    unsafe {
        let u = cseg_unit_of_block(seg, key_block(key));
        if u == SIFT_CUNIT_UNKNOWN {
            return Err(invariant_err(
                "sift_col: the addresses of a segment cut by key name no unit",
            ));
        }
        let sg = &*(seg as *const SiftColSegmentC);
        if u >= sg.nsb {
            let name =
                sift_pg_base::cstr::cstr_lossy(crate::col::pg_prim::sift_cpg_rel_name(sg.index));
            return Err(corrupt_index(format!(
                "sift_col index \"{name}\" lists the address {key:x}, which is in no unit of its segment"
            )));
        }
        Ok(u)
    }
}
unsafe fn emit_tids(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    keep: *mut u64,
    tids: *const u64,
    n: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let seg = c.seg;
        let sp = src as *mut SiftColSourceC;
        let (nsb, flags, mut nptid, mut capptid, mut ptid) = (
            (*(seg as *const SiftColSegmentC)).nsb,
            (*sp).flags,
            (*sp).nptid,
            (*sp).capptid,
            (*sp).ptid,
        );
        let nw = col_nwords(nsb as usize);
        let emit = (flags & SIFT_COLO_POINT_TIDS) != 0;
        c.prun = nptid;
        let mut has = vec![0u64; nw];
        let mut done = vec![0u64; nw];
        if n > 0 && nptid > 0 {
            if *tids < *ptid.add((nptid - 1) as usize) {
                (*sp).ptid_unsorted = true;
            }
        }
        let mut last = u32::MAX;
        let mut k = 0u32;
        let mut eb = SiftErrBuf::default();
        loop {
            if k >= n {
                break;
            }
            let (u, e) = next_tid_unit_run(seg, tids, n, k, &mut last, &mut has)?;
            let run_len = e - k;
            let clean = if emit && bit_test(keep, u) && !(c.others && run_len > SIFT_CTID_FILTER) {
                let dirty = sift_pg_base::guard::result_out(false, |output| {
                    crate::seg::core_exports::sift_rs_unit_dirty(seg, u, output)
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
                        ptid = pg_alloc(ptr::null_mut(), bytes, 8, false)?.cast();
                    } else {
                        let out_p = sift_host_realloc_huge(ptid.cast(), bytes, &mut eb);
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
                sift_pg_base::guard::copy_opt(
                    tids.add(k as usize),
                    ptid.add(nptid as usize),
                    run_len as usize,
                );
                nptid += run_len;
                done[(u >> 6) as usize] |= 1u64 << (u & 63);
            }
            k = e;
        }
        (*sp).ptid = ptid;
        (*sp).nptid = nptid;
        (*sp).capptid = capptid;
        for w in 0..nw {
            *keep.add(w) &= has[w] & !done[w];
        }
        if (flags & SIFT_COLO_POINT_ROWS) != 0 {
            c.ptidv = tids as *mut u64;
            c.nptidv = n;
        }
        c.ptids = true;
        c.ppred = i;
        Ok(true)
    }
}
unsafe fn prune_point_tids(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    keys: &[i64],
    keep: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let seg = c.seg;
        let (nsb, seg_gen, flags, mcxt) = {
            let sg = &*(seg as *const SiftColSegmentC);
            let sp = &*(src as *const SiftColSourceC);
            (sg.nsb, sg.entry.seg_gen, sp.flags, sp.mcxt)
        };
        let nw = col_nwords(nsb as usize);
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
            let ps = cseg_point_stream_open_try(seg, col, keys.as_ptr(), nkeys)?;
            if !ps.is_null() {
                c.ps = ps;
                point_lazy_adopt(c, i, keep)?;
                return Ok(true);
            }
        }
        let cache_hit = !c.pc_tids.is_null()
            && c.pc_gen == seg_gen
            && c.pc_col == col
            && c.pc_nkeys == nkeys
            && crate::guard::opt_slice(c.pc_keys, keys.len()) == keys
            && units_within(keep, c.pc_keep, nw);
        let (tids, n) = if cache_hit {
            (c.pc_tids as *const u64, c.pc_n)
        } else {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
            let res = (|| -> Result<Option<(*mut u64, u32)>, SiftError> {
                let (mut tids_out, mut n_out) = (ptr::null_mut(), 0u32);
                if !cseg_point_tids_try(
                    seg,
                    col,
                    keys.as_ptr(),
                    nkeys,
                    keep,
                    &mut tids_out,
                    &mut n_out,
                )? {
                    return Ok(None);
                }
                pg_free(c.pc_tids);
                pg_free(c.pc_keys);
                pg_free(c.pc_keep);
                c.pc_tids = ptr::null_mut();
                c.pc_keys = ptr::null_mut();
                c.pc_keep = ptr::null_mut();
                c.pc_gen = 0;
                c.pc_nkeys = 0;
                c.pc_n = 0;
                c.pc_keys = pg_alloc(
                    ptr::null_mut(),
                    keys.len().max(1) * size_of::<i64>(),
                    8,
                    false,
                )?
                .cast();
                sift_pg_base::guard::write_slice(c.pc_keys, keys.as_ref());
                c.pc_keep = pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, false)?.cast();
                sift_pg_base::guard::copy_opt(keep, c.pc_keep, nw);
                c.pc_gen = seg_gen;
                c.pc_col = col;
                c.pc_nkeys = nkeys;
                c.pc_tids = if !tids_out.is_null() {
                    tids_out
                } else {
                    pg_alloc(ptr::null_mut(), size_of::<u64>(), 8, false)?.cast()
                };
                c.pc_n = n_out;
                Ok(Some((c.pc_tids, n_out)))
            })();
            drop(_old_mcxt);
            let Some((t, cnt)) = res? else {
                return Ok(false);
            };
            (t as *const u64, cnt)
        };
        emit_tids(src, c, i, keep, tids, n)
    }
}
unsafe fn intersect_tids(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    keep: *mut u64,
    tids: *const u64,
    n: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let (seg, sp) = (c.seg, src as *mut SiftColSourceC);
        let (nsb, nptid, ptid) = (
            (*(seg as *const SiftColSegmentC)).nsb,
            (*sp).nptid,
            (*sp).ptid,
        );
        let nw = col_nwords(nsb as usize);
        let mut has = vec![0u64; nw];
        let mut last = u32::MAX;
        let mut k = 0u32;
        loop {
            if k >= n {
                break;
            }
            let (_, e) = next_tid_unit_run(seg, tids, n, k, &mut last, &mut has)?;
            k = e;
        }
        let nrun = nptid - c.prun;
        let run = ptid.add(c.prun as usize);
        let tslice = crate::guard::opt_slice(tids, n as usize);
        let (mut m, mut j) = (0u32, 0usize);
        for i in 0..nrun {
            let ri = *run.add(i as usize);
            j += tslice[j..].iter().take_while(|&&t| t < ri).count();
            if j < tslice.len() && tslice[j] == ri {
                *run.add(m as usize) = ri;
                m += 1;
            }
        }
        (*sp).nptid = c.prun + m;
        for (w, &mask) in has.iter().enumerate().take(nw) {
            *keep.add(w) &= mask;
        }
        Ok(true)
    }
}
unsafe fn next_tid_unit_run(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    tids: *const u64,
    n: u32,
    k: u32,
    last: &mut u32,
    has: &mut [u64],
) -> Result<(u32, u32), SiftError> {
    unsafe {
        let tk = *tids.add(k as usize);
        let sb = block_sb(key_block(tk));
        let u = if *last != u32::MAX && cseg_unit_sb(seg, *last) == sb {
            *last
        } else {
            listed_unit(seg, tk)?
        };
        let tslice = crate::guard::opt_slice(tids, n as usize);
        let e = k
            + 1
            + tslice[(k + 1) as usize..]
                .iter()
                .take_while(|&&t| block_sb(key_block(t)) == sb)
                .count() as u32;
        has[(u >> 6) as usize] |= 1u64 << (u & 63);
        *last = u;
        Ok((u, e))
    }
}
unsafe fn gorder_tids_ok(
    src: *const crate::abi::src::SiftColSourceC,
    c: &ColCursorC,
    group: bool,
) -> Option<u32> {
    let (keyed, flags, nptid) = unsafe {
        let sg = c.seg as *const SiftColSegmentC;
        let sp = &*(src as *const SiftColSourceC);
        (
            cseg_keyed(ptr::addr_of!((*sg).entry).cast::<SiftSegEntryC>()),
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
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    keep: *mut u64,
    tids: *const u64,
    n: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if c.ptids {
            intersect_tids(src, c, keep, tids, n)
        } else {
            emit_tids(src, c, i, keep, tids, n)
        }
    }
}
pub(super) unsafe fn prune_gorder_tids_with(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    keep: *mut u64,
    primary: impl FnOnce(u32, &mut *mut u64, &mut u32) -> Result<bool, SiftError>,
    fallback: impl FnOnce(u32, &mut *mut u64, &mut u32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(limit) = gorder_tids_ok(src, c, false) else {
            return Ok(false);
        };
        let (mut tids, mut n) = (ptr::null_mut(), 0u32);
        let mut ok = primary(limit, &mut tids, &mut n)?;
        if !ok {
            ok = fallback(limit, &mut tids, &mut n)?;
        }
        if !ok {
            return Ok(false);
        }
        gorder_tids_adopt(src, c, i, keep, tids, n)
    }
}
pub(crate) unsafe fn scan_prune_range_tids_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    lo: i64,
    hi: i64,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    let seg = c.seg;
    unsafe {
        prune_gorder_tids_with(
            src,
            c,
            i,
            keep,
            |lim, t, n| {
                host_out(false, |ok, eb| {
                    cseg_gorder_tids_try(seg, col, lo, hi, lim, t, n, ok, eb)
                })
            },
            |lim, t, n| cseg_gorder_tids_group_range_try(seg, col, lo, hi, lim, t, n),
        )
    }
}
mod entry;
pub(crate) use entry::*;
