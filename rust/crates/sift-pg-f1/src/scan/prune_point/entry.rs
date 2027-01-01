use super::*;
use sift_abi::bits::mask_words;
use sift_pg_base::host_result;
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scan_prune_group_tids_impl(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    gcol: c_int,
    group: i64,
    lo: i64,
    hi: i64,
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let Some(limit) = gorder_tids_ok(src, c, true) else {
            return Ok(false);
        };
        let seg = Segment::from_ref(&*c.seg);
        let Some(tids) = seg_checked(seg, |s| exports::gorder_tids_group(s, col, gcol, group, (lo, hi), limit))? else {
            return Ok(false);
        };
        gorder_tids_adopt(src, c, i, keep, &tids)
    }
}
pub(crate) unsafe fn scan_prune_set_tids_impl(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    set: &[i64],
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    if set.len() > SIFT_CORDER_MAX_KEYS as usize {
        return Ok(false);
    }
    unsafe {
        let Some(limit) = gorder_tids_ok(src, c, false) else { return Ok(false) };
        let seg = Segment::from_ref(&*c.seg);
        let tids = match seg_checked(seg, |s| scan::gorder_tids_keys(s, col, set, limit))? {
            Some(tids) => tids,
            None => {
                let Some(tids) = seg_checked(seg, |s| exports::gorder_tids_groups(s, col, set, limit))? else {
                    return Ok(false);
                };
                tids
            }
        };
        gorder_tids_adopt(src, c, i, keep, &tids)
    }
}
unsafe fn prune_keys(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    keys: &[i64],
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        if cseg_point_is_tid(seg, col) {
            return prune_point_tids(src, c, i, col, keys, keep);
        }
        let Some(mut rows) = seg_checked(seg, |s| point_rows(s, col, keys))? else { return Ok(false) };
        if !c.prow.is_null() {
            let mut prev = crate::guard::opt_slice(c.prow, c.nprow as usize).iter().copied().peekable();
            rows.retain(|r| {
                while prev.next_if(|v| v < r).is_some() {}
                prev.next_if_eq(r).is_some()
            });
        }
        let (nsb, sbdir) = {
            let sg = &*seg;
            (sg.nsb, sg.sbdir)
        };
        let nw = mask_words(nsb as usize);
        let mut has = vec![0u64; nw];
        let mut u = 0u32;
        for &row in &rows {
            let rk = u64::from(row);
            u += (u..nsb)
                .take_while(|&x| {
                    let r = &*sbdir.add(x as usize);
                    r.rank_base + u64::from(r.nrows) <= rk
                })
                .count() as u32;
            if u < nsb {
                has[(u >> 6) as usize] |= 1u64 << (u & 63);
            }
        }
        for (w, &hw) in has.iter().enumerate() {
            keep[w] &= hw;
        }
        c.prow = alloc_slice_current(&rows)?;
        c.nprow = rows.len() as u32;
        c.ppred = i;
        Ok(true)
    }
}
pub(crate) unsafe fn scan_prune_places_impl(
    src: &mut SiftColSourceC,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    p: &SiftColPredC,
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let seg = Segment::from_ref(&*c.seg);
        let (flags, nsb, sbdir) = {
            let sg = &*seg;
            (src.flags, sg.nsb, sg.sbdir)
        };
        let op_ok = (p.op as u32) == SIFT_COL_CMP_PREFIX
            || matches!(p.op as u32, SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE);
        if (flags & SIFT_COLO_POINT_TIDS) == 0 || !c.prow.is_null() || c.ptids || p.nvals != 1 || !op_ok {
            return Ok(false);
        }
        let Some((from, to)) =
            seg_checked(seg, |s| crate::seg::dict_search_exports::dict_places_range(s, col, p.op, &*p.vals))?
        else {
            return Ok(false);
        };
        let n = to - from;
        let last_ref = &*sbdir.add((nsb - 1) as usize);
        let rows = last_ref.rank_base + u64::from(last_ref.nrows);
        if n == 0
            || (n as i32) > SIFT_CPOINT_MAX_KEYS
            || ((n as i32) > SIFT_CPOINT_MIN_KEYS && u64::from(n) > rows / 16)
        {
            return Ok(false);
        }
        if (flags & SIFT_COLO_POINT_LAZY) != 0 && !c.others && n >= SIFT_CPOINT_CHUNK_MIN && keep_some(nsb, keep) {
            let cx = McxtRef::from_raw(ptr::null_mut());
            if let Some(ps) = seg_checked(seg, |s| point_stream_open_places(s, col, from, to, cx))? {
                c.ps = ptr::from_mut(ps).cast();
                point_lazy_adopt(c, i, keep)?;
                return Ok(true);
            }
        }
        let mut keys = vec![0i64; n as usize];
        seg_checked(seg, |s| dict_codes(s, col, from, to, &mut keys))?;
        prune_keys(src, seg, c, i, col, &keys, keep)
    }
}
fn kept_units(nsb: u32, keep: &[u64]) -> u32 {
    let mut n = 0u32;
    for w in 0..nsb.div_ceil(64) {
        let mut word = keep[w as usize];
        if (w + 1) * 64 > nsb {
            word &= (1u64 << (nsb % 64)) - 1;
        }
        n += word.count_ones();
    }
    n
}
pub(crate) unsafe fn scan_prune_point_impl(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    t: &SiftCTestC,
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let (schema, nsb, sbdir, flags) = {
            let sg = &*seg;
            (sg.schema, sg.nsb, sg.sbdir, src.flags)
        };
        let parent = ((*schema).cols()[col as usize]).parent;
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
                let cap =
                    f64::from(SIFT_CPOINT_DENSE_ROWS).max((total_rows as f64) / f64::from(SIFT_CPOINT_DENSE_SHARE));
                if est > cap {
                    return Ok(false);
                }
            }
            if nkeys > SIFT_CPOINT_MIN_KEYS && (nkeys as u64) > u64::from(kept_units(nsb, keep)) * SIFT_CPOINT_UNIT_KEYS
            {
                return Ok(false);
            }
        }
        prune_keys(src, seg, c, i, col, &keys, keep)
    }
}
pub(crate) unsafe fn scan_point_count_impl(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    p: &SiftColPredC,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        if cseg_point_count(seg, p.col) == 0 || cseg_point_is_tid(seg, p.col) {
            return Ok(None);
        }
        let schema = seg.schema();
        let def = &(*schema).cols()[p.col as usize];
        let mut t = SiftCTestC::default();
        if (*def).store == SIFT_COLS_STR {
            seg_test_impl(src, seg, def, p, &mut t)?;
        } else {
            src.cnt.tests_made += 1;
            host_result!(ctest_make_try(def, None, p, &mut t))?;
        }
        let Some(keys) = scan_point_keys(&t) else {
            return Ok(None);
        };
        if keys.len() != 1 {
            return Ok(None);
        }
        Ok(seg_checked(seg, |s| point_rows(s, p.col, &keys))?.map(|rows| rows.len() as u64))
    }
}
