use super::*;
use crate::guard::host_try;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scan_prune_group_tids_impl(
    src: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    gcol: c_int,
    group: i64,
    lo: i64,
    hi: i64,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: checks gorder eligibility.
    let Some(limit) = (unsafe { gorder_tids_ok(src, c, true) }) else {
        return Ok(false);
    };
    let mut tids: *mut u64 = ptr::null_mut();
    let mut n: u32 = 0;
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: queries grouped gorder TIDs via `SIFT_HOST_TRY`.
        unsafe {
            r3_c_cseg_gorder_tids_group_try(
                c.seg, col, gcol, group, lo, hi, limit, &mut tids, &mut n, &mut ok, eb,
            )
        }
    })?;
    if !ok {
        return Ok(false);
    }
    // SAFETY: adopts returned TIDs.
    unsafe { gorder_tids_adopt(src, c, i, keep, tids, n) }
}

pub(crate) unsafe fn scan_prune_set_tids_impl(
    src: *mut c_void,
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
    // SAFETY: queries gorder set TIDs and adopts them.
    unsafe {
        super::prune_gorder_tids_with(
            src,
            c,
            i,
            keep,
            |limit, tids, n, ok, eb| {
                r3_c_cseg_gorder_tids_keys_try(seg, col, set, nset, limit, tids, n, ok, eb)
            },
            |limit, tids, n, ok, eb| {
                r3_c_cseg_gorder_tids_groups_try(seg, col, set, nset, limit, tids, n, ok, eb)
            },
        )
    }
}

unsafe fn prune_keys(
    src: *mut c_void,
    seg: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    keys: &[i64],
    keep: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: checks point directory type.
    if unsafe { r3_c_cseg_point_is_tid(seg, col) } {
        // SAFETY: prunes by TID directory.
        return unsafe { prune_point_tids(src, c, i, col, keys, keep) };
    }
    let mut rows: *mut u32 = ptr::null_mut();
    let mut nrows: u32 = 0;
    let mut found = false;
    crate::guard::host_try(|eb| {
        // SAFETY: reads row-rank point directory via `SIFT_HOST_TRY`.
        unsafe {
            r3_c_cseg_point_rows_try(
                seg,
                col,
                keys.as_ptr(),
                keys.len() as c_int,
                &mut rows,
                &mut nrows,
                &mut found,
                eb,
            )
        }
    })?;
    if !found {
        return Ok(false);
    }
    if !c.prow.is_null() {
        let mut m = 0u32;
        let mut a = 0u32;
        let mut b = 0u32;
        while a < c.nprow && b < nrows {
            // SAFETY: `a < c.nprow` and `b < nrows`.
            let (pa, rb) = unsafe { (*c.prow.add(a as usize), *rows.add(b as usize)) };
            if pa < rb {
                a += 1;
            } else if pa > rb {
                b += 1;
            } else {
                // SAFETY: `m <= b < nrows`.
                unsafe { *rows.add(m as usize) = rb };
                m += 1;
                a += 1;
                b += 1;
            }
        }
        nrows = m;
    }
    // SAFETY: `seg` points to a valid `SiftColSegment`.
    let (nsb, sbdir) = unsafe {
        let sg = &*(seg as *const SiftColSegmentC);
        (sg.nsb, sg.sbdir)
    };
    let nw = col_nwords(nsb as usize);
    let mut has = vec![0u64; nw];
    let mut u = 0u32;
    for k in 0..nrows {
        // SAFETY: `k < nrows`.
        let rk = u64::from(unsafe { *rows.add(k as usize) });
        while u < nsb {
            // SAFETY: `u < nsb`.
            let r = unsafe { &*sbdir.add(u as usize) };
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
        // SAFETY: `keep` holds `nw` words.
        unsafe { *keep.add(w) &= hw };
    }
    c.prow = rows;
    c.nprow = nrows;
    c.ppred = i;
    Ok(true)
}

pub(crate) unsafe fn scan_prune_places_impl(
    src: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    p: &SiftColPredC,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    let seg = c.seg;
    // SAFETY: `src` and `seg` point to valid `SiftColSource` / `SiftColSegment`.
    let (flags, nsb, sbdir) = unsafe {
        let sg = &*(seg as *const SiftColSegmentC);
        ((*(src as *const SiftColSourceC)).flags, sg.nsb, sg.sbdir)
    };
    let op_ok = (p.op as u32) == SIFT_COLOP_PREFIX
        || matches!(
            p.op as u32,
            SIFT_COLOP_LT | SIFT_COLOP_LE | SIFT_COLOP_GT | SIFT_COLOP_GE
        );
    if (flags & SIFT_COLO_POINT_TIDS) == 0 || !c.prow.is_null() || c.ptids || p.nvals != 1 || !op_ok
    {
        return Ok(false);
    }
    let mut from = 0u32;
    let mut to = 0u32;
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: queries dictionary place range via `SIFT_HOST_TRY`.
        unsafe {
            r3_c_cseg_dict_places_try(seg, col, p.op, p.vals, &mut from, &mut to, &mut ok, eb)
        }
    })?;
    if !ok {
        return Ok(false);
    }
    let n = to - from;
    // SAFETY: `nsb > 0`.
    let last_ref = unsafe { &*sbdir.add((nsb - 1) as usize) };
    let rows = last_ref.rank_base + u64::from(last_ref.nrows);
    if n == 0
        || (n as c_int) > SIFT_CPOINT_MAX_KEYS
        || ((n as c_int) > SIFT_CPOINT_MIN_KEYS && u64::from(n) > rows / 16)
    {
        return Ok(false);
    }
    if (flags & SIFT_COLO_POINT_LAZY) != 0
        && !c.others
        && n >= SIFT_CPOINT_CHUNK_MIN
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `keep_some`.
        && unsafe { keep_some(nsb, keep) }
    {
        let mut ps: *mut c_void = ptr::null_mut();
        // SAFETY: opens lazy places stream via `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            r3_c_cseg_point_stream_open_places_try(seg, col, from, to, &mut ps, eb)
        })?;
        if !ps.is_null() {
            c.ps = ps;
            // SAFETY: adopts lazy stream.
            unsafe { point_lazy_adopt(c, i, keep)? };
            return Ok(true);
        }
    }
    let mut keys = vec![0i64; n as usize];
    crate::guard::host_try(|eb| {
        // SAFETY: reads dictionary codes via `SIFT_HOST_TRY`.
        unsafe { r3_c_cseg_dict_codes_try(seg, col, from, to, keys.as_mut_ptr(), eb) }
    })?;
    // SAFETY: prunes by resolved codes.
    unsafe { prune_keys(src, seg, c, i, col, &keys, keep) }
}

unsafe fn kept_units(nsb: u32, keep: *const u64) -> u32 {
    let mut n = 0u32;
    let mut w = 0u32;
    while u64::from(w) * 64 < u64::from(nsb) {
        // SAFETY: `keep[w]` is valid.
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
    src: *mut c_void,
    seg: *mut c_void,
    c: &mut ColCursorC,
    i: c_int,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` and `src` point to valid `SiftColSegment` / `SiftColSource`.
    let (schema, nsb, sbdir, flags) = unsafe {
        let sg = &*(seg as *const SiftColSegmentC);
        (
            sg.schema,
            sg.nsb,
            sg.sbdir,
            (*(src as *const SiftColSourceC)).flags,
        )
    };
    // SAFETY: `col < schema.ncols`.
    let parent = unsafe { (*(*schema).cols.add(col as usize)).parent };
    if (!c.prow.is_null() && parent < 0) || c.ptids {
        return Ok(false);
    }
    // SAFETY: extracts keys from `t`.
    let Some(keys) = (unsafe { scan_point_keys(t) }) else {
        return Ok(false);
    };
    let nkeys = keys.len() as c_int;
    // SAFETY: `nsb > 0`.
    let last_ref = unsafe { &*sbdir.add((nsb - 1) as usize) };
    let total_rows = last_ref.rank_base + u64::from(last_ref.nrows);
    if nkeys > SIFT_CPOINT_MIN_KEYS && (nkeys as u64) > total_rows / 16 {
        return Ok(false);
    }
    if (flags & SIFT_COLO_POINT_TIDS) == 0 {
        // SAFETY: queries point directory stats.
        let pnk = unsafe { r3_c_cseg_point_nkeys(seg, col) };
        if pnk > 0 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `r3_c_cseg_point_count`.
            let pcnt = unsafe { r3_c_cseg_point_count(seg, col) };
            let est = f64::from(nkeys) * (pcnt as f64) / (pnk as f64);
            let cap = f64::from(SIFT_CPOINT_DENSE_ROWS)
                .max((total_rows as f64) / f64::from(SIFT_CPOINT_DENSE_SHARE));
            if est > cap {
                return Ok(false);
            }
        }
        if nkeys > SIFT_CPOINT_MIN_KEYS
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `kept_units`.
            && (nkeys as u64) > u64::from(unsafe { kept_units(nsb, keep) }) * SIFT_CPOINT_UNIT_KEYS
        {
            return Ok(false);
        }
    }
    // SAFETY: prunes using keys.
    unsafe { prune_keys(src, seg, c, i, col, &keys, keep) }
}

pub(crate) unsafe fn scan_point_count_impl(
    src: *mut c_void,
    seg: *mut c_void,
    p: &SiftColPredC,
    rows: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: checks point directory existence and type.
    if unsafe { r3_c_cseg_point_count(seg, p.col) == 0 || r3_c_cseg_point_is_tid(seg, p.col) } {
        return Ok(false);
    }
    // SAFETY: `seg` points to a valid `SiftColSegment`.
    let schema = unsafe { (*(seg as *const SiftColSegmentC)).schema };
    // SAFETY: `p.col < schema.ncols`.
    let def = unsafe { (*schema).cols.add(p.col as usize) };
    // SAFETY: zero-init `SiftCTestC`.
    let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
    // SAFETY: `def` is valid and non-null per caller contract.
    if unsafe { (*def).store } == SIFT_COLS_STR {
        // SAFETY: builds segment-cached string test.
        unsafe { seg_test_impl(src, seg, def, p, &mut t)? };
    } else {
        // SAFETY: increments `tests_made` and builds test via `SIFT_HOST_TRY`.
        unsafe {
            (*(src as *mut SiftColSourceC)).cnt.tests_made += 1;
            host_try(|eb| r3_a_ctest_make_try(def, ptr::null_mut(), p, &mut t, eb))?;
        }
    }
    // SAFETY: extracts keys from `t`.
    let Some(keys) = (unsafe { scan_point_keys(&t) }) else {
        return Ok(false);
    };
    if keys.len() != 1 {
        return Ok(false);
    }
    let mut list: *mut u32 = ptr::null_mut();
    let mut n: u32 = 0;
    let mut found = false;
    crate::guard::host_try(|eb| {
        // SAFETY: reads point rows for single key via `SIFT_HOST_TRY`.
        unsafe {
            r3_c_cseg_point_rows_try(
                seg,
                p.col,
                keys.as_ptr(),
                1,
                &mut list,
                &mut n,
                &mut found,
                eb,
            )
        }
    })?;
    if found {
        // SAFETY: `rows` is valid and `list` is PG-allocated.
        unsafe {
            *rows = u64::from(n);
            pg_free(list.cast());
        }
    }
    Ok(found)
}
