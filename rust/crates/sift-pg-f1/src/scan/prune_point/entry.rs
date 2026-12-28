use super::*;
use crate::common::host_out;
use sift_pg_base::host_result;
pub(crate) struct ScanPruneGroupTidsImplArgs<'a0> {
    pub(crate) src: *mut crate::abi::src::SiftColSourceC,
    pub(crate) c: &'a0 mut ColCursorC,
    pub(crate) i: c_int,
    pub(crate) col: c_int,
    pub(crate) gcol: c_int,
    pub(crate) group: i64,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) keep: *mut u64,
}
pub(crate) unsafe fn scan_prune_group_tids_impl(
    ScanPruneGroupTidsImplArgs {
        src,
        c,
        i,
        col,
        gcol,
        group,
        lo,
        hi,
        keep,
    }: ScanPruneGroupTidsImplArgs<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(limit) = gorder_tids_ok(src, c, true) else {
            return Ok(false);
        };
        let (mut tids, mut n) = (ptr::null_mut(), 0u32);
        let ok = host_out(false, |output, err| {
            cseg_gorder_tids_group_try(CsegGorderTidsGroupTryArgs {
                seg: c.seg,
                col,
                gcol,
                group,
                lo,
                hi,
                limit,
                tids: &mut tids,
                n: &mut n,
                out: output,
                err,
            })
        })?;
        if !ok {
            return Ok(false);
        }
        gorder_tids_adopt(src, c, i, keep, tids, n)
    }
}
pub(crate) unsafe fn scan_prune_set_tids_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    set: *const i64,
    nset: u32,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    if nset > SIFT_CORDER_MAX_KEYS {
        return Ok(false);
    }
    let seg = c.seg;
    unsafe {
        super::prune_gorder_tids_with(
            src,
            c,
            i,
            keep,
            |limit, tids, n, ok, eb| {
                cseg_gorder_tids_keys_try(CsegGorderTidsKeysTryArgs {
                    seg,
                    col,
                    set,
                    nset,
                    limit,
                    tids,
                    n,
                    out: ok,
                    err: eb,
                })
            },
            |limit, tids, n, ok, eb| {
                cseg_gorder_tids_groups_try(CsegGorderTidsGroupsTryArgs {
                    seg,
                    col,
                    set,
                    nset,
                    limit,
                    tids,
                    n,
                    out: ok,
                    err: eb,
                })
            },
        )
    }
}
unsafe fn prune_keys(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    keys: &[i64],
    keep: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        if cseg_point_is_tid(seg, col) {
            return prune_point_tids(src, c, i, col, keys, keep);
        }
        let (mut rows, mut nrows) = (ptr::null_mut(), 0u32);
        let found = host_out(false, |output, err| {
            cseg_point_rows_try(CsegPointRowsTryArgs {
                seg,
                col,
                keys: keys.as_ptr(),
                nkeys: keys.len() as i32,
                rows: &mut rows,
                nrows: &mut nrows,
                out: output,
                err,
            })
        })?;
        if !found {
            return Ok(false);
        }
        if !c.prow.is_null() {
            let (mut m, mut a, mut b) = (0u32, 0u32, 0u32);
            while a < c.nprow && b < nrows {
                let (pa, rb) = (*c.prow.add(a as usize), *rows.add(b as usize));
                if pa < rb {
                    a += 1;
                } else if pa > rb {
                    b += 1;
                } else {
                    *rows.add(m as usize) = rb;
                    m += 1;
                    a += 1;
                    b += 1;
                }
            }
            nrows = m;
        }
        let (nsb, sbdir) = {
            let sg = &*(seg as *const SiftColSegmentC);
            (sg.nsb, sg.sbdir)
        };
        let nw = col_nwords(nsb as usize);
        let mut has = vec![0u64; nw];
        let mut u = 0u32;
        for k in 0..nrows {
            let rk = u64::from(*rows.add(k as usize));
            while u < nsb {
                let r = &*sbdir.add(u as usize);
                if r.rank_base + u64::from(r.nrows) <= rk {
                    u += 1;
                } else {
                    break;
                }
            }
            if u < nsb {
                has[(u >> 6) as usize] |= 1u64 << (u & 63);
            }
        }
        for (w, &hw) in has.iter().enumerate() {
            *keep.add(w) &= hw;
        }
        c.prow = rows;
        c.nprow = nrows;
        c.ppred = i;
        Ok(true)
    }
}
pub(crate) unsafe fn scan_prune_places_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    p: &SiftColPredC,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let seg = c.seg;
        let (flags, nsb, sbdir) = {
            let sg = &*(seg as *const SiftColSegmentC);
            ((*(src as *const SiftColSourceC)).flags, sg.nsb, sg.sbdir)
        };
        let op_ok = (p.op as u32) == SIFT_COL_CMP_PREFIX
            || matches!(
                p.op as u32,
                SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE
            );
        if (flags & SIFT_COLO_POINT_TIDS) == 0
            || !c.prow.is_null()
            || c.ptids
            || p.nvals != 1
            || !op_ok
        {
            return Ok(false);
        }
        let mut from = 0u32;
        let mut to = 0u32;
        let ok = host_out(false, |output, err| {
            cseg_dict_places_try(CsegDictPlacesTryArgs {
                seg,
                col,
                op: p.op,
                val: p.vals,
                from: &mut from,
                to: &mut to,
                out: output,
                err,
            })
        })?;
        if !ok {
            return Ok(false);
        }
        let n = to - from;
        let last_ref = &*sbdir.add((nsb - 1) as usize);
        let rows = last_ref.rank_base + u64::from(last_ref.nrows);
        if n == 0
            || (n as i32) > SIFT_CPOINT_MAX_KEYS
            || ((n as i32) > SIFT_CPOINT_MIN_KEYS && u64::from(n) > rows / 16)
        {
            return Ok(false);
        }
        if (flags & SIFT_COLO_POINT_LAZY) != 0
            && !c.others
            && n >= SIFT_CPOINT_CHUNK_MIN
            && keep_some(nsb, keep)
        {
            let ps: *mut c_void = host_out(ptr::null_mut(), |output, err| {
                cseg_point_stream_open_places_try(seg, col, from, to, output, err)
            })?;
            if !ps.is_null() {
                c.ps = ps;
                point_lazy_adopt(c, i, keep)?;
                return Ok(true);
            }
        }
        let mut keys = vec![0i64; n as usize];
        host_result!(cseg_dict_codes_try(seg, col, from, to, keys.as_mut_ptr()))?;
        prune_keys(src, seg, c, i, col, &keys, keep)
    }
}
unsafe fn kept_units(nsb: u32, keep: *const u64) -> u32 {
    let (mut n, mut w) = (0u32, 0u32);
    while u64::from(w) * 64 < u64::from(nsb) {
        let mut word = unsafe { *keep.add(w as usize) };
        if (w + 1) * 64 > nsb {
            word &= (1u64 << (nsb % 64)) - 1;
        }
        n += word.count_ones();
        w += 1;
    }
    n
}
pub(crate) unsafe fn scan_prune_point_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let (schema, nsb, sbdir, flags) = {
            let sg = &*(seg as *const SiftColSegmentC);
            (
                sg.schema,
                sg.nsb,
                sg.sbdir,
                (*(src as *const SiftColSourceC)).flags,
            )
        };
        let parent = (*(*schema).cols.add(col as usize)).parent;
        if (!c.prow.is_null() && parent < 0) || c.ptids {
            return Ok(false);
        }
        let Some(keys) = scan_point_keys(t) else {
            return Ok(false);
        };
        let nkeys = keys.len() as i32;
        let last_ref = &*sbdir.add((nsb - 1) as usize);
        let total_rows = last_ref.rank_base + u64::from(last_ref.nrows);
        if nkeys > SIFT_CPOINT_MIN_KEYS && (nkeys as u64) > total_rows / 16 {
            return Ok(false);
        }
        if (flags & SIFT_COLO_POINT_TIDS) == 0 {
            let pnk = cseg_point_nkeys(seg, col);
            if pnk > 0 {
                let pcnt = cseg_point_count(seg, col);
                let est = f64::from(nkeys) * (pcnt as f64) / (pnk as f64);
                let cap = f64::from(SIFT_CPOINT_DENSE_ROWS)
                    .max((total_rows as f64) / f64::from(SIFT_CPOINT_DENSE_SHARE));
                if est > cap {
                    return Ok(false);
                }
            }
            if nkeys > SIFT_CPOINT_MIN_KEYS
                && (nkeys as u64) > u64::from(kept_units(nsb, keep)) * SIFT_CPOINT_UNIT_KEYS
            {
                return Ok(false);
            }
        }
        prune_keys(src, seg, c, i, col, &keys, keep)
    }
}
pub(crate) unsafe fn scan_point_count_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    p: &SiftColPredC,
    rows: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        if cseg_point_count(seg, p.col) == 0 || cseg_point_is_tid(seg, p.col) {
            return Ok(false);
        }
        let schema = (*(seg as *const SiftColSegmentC)).schema;
        let def = (*schema).cols.add(p.col as usize);
        let mut t = SiftCTestC::default();
        if (*def).store == SIFT_COLS_STR {
            seg_test_impl(src, seg, def, p, &mut t)?;
        } else {
            (*(src as *mut SiftColSourceC)).cnt.tests_made += 1;
            host_result!(ctest_make_try(def, ptr::null_mut(), p, &mut t))?;
        }
        let Some(keys) = scan_point_keys(&t) else {
            return Ok(false);
        };
        if keys.len() != 1 {
            return Ok(false);
        }
        let (mut list, mut n) = (ptr::null_mut(), 0u32);
        let found = host_out(false, |output, err| {
            cseg_point_rows_try(CsegPointRowsTryArgs {
                seg,
                col: p.col,
                keys: keys.as_ptr(),
                nkeys: 1,
                rows: &mut list,
                nrows: &mut n,
                out: output,
                err,
            })
        })?;
        if found {
            *rows = u64::from(n);
            pg_free(list);
        }
        Ok(found)
    }
}
