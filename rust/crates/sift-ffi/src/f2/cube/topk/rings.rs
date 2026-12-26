use super::monthmap::{
    monthmap_bucket_granules_inner, monthmap_buckets_inner, monthmap_granules_inner,
    monthmap_ngranules_inner, monthmap_nmonths_inner,
};
use super::*;

/// FFI entrypoint for `sift_scope_monthmap_granules`.
///
/// # Safety
/// Pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_monthmap_granules(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    month: i32,
    out: *mut u32,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    match unsafe { monthmap_granules_inner(m, &*r, month, out, max, err) } {
        Ok(n) => {
            // SAFETY: `n_out` is valid.
            unsafe { *n_out = n };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/* ---- 3. Newest rows & extra rings ---- */

struct NewestSet<'a> {
    e: &'a mut [SiftScopeNewestC],
    n: usize,
}

impl<'a> NewestSet<'a> {
    #[inline]
    fn cmp_item(a: &SiftScopeNewestC, b: &SiftScopeNewestC) -> i32 {
        // SAFETY: pure comparison on valid references.
        unsafe { sift_newest_cmp(a, b) }
    }

    fn sift_up(&mut self, mut i: usize) {
        while i > 0 {
            let p = (i - 1) / 2;
            if Self::cmp_item(&self.e[i], &self.e[p]) < 0 {
                self.e.swap(i, p);
                i = p;
            } else {
                break;
            }
        }
    }

    fn sift_down_len(slice: &mut [SiftScopeNewestC], mut i: usize) {
        let n = slice.len();
        loop {
            let l = 2 * i + 1;
            let r = l + 1;
            let mut m = i;
            if l < n && Self::cmp_item(&slice[l], &slice[m]) < 0 {
                m = l;
            }
            if r < n && Self::cmp_item(&slice[r], &slice[m]) < 0 {
                m = r;
            }
            if m == i {
                return;
            }
            slice.swap(i, m);
            i = m;
        }
    }

    fn offer(&mut self, c: SiftScopeNewestC) {
        if self.n < self.e.len() {
            let idx = self.n;
            self.e[idx] = c;
            self.n += 1;
            self.sift_up(idx);
        } else if self.n > 0 && Self::cmp_item(&c, &self.e[0]) > 0 {
            self.e[0] = c;
            Self::sift_down_len(&mut self.e[..self.n], 0);
        }
    }

    fn finish(&mut self) {
        let mut n = self.n;
        while n > 1 {
            let top = self.e[0];
            self.e[0] = self.e[n - 1];
            Self::sift_down_len(&mut self.e[..n - 1], 0);
            self.e[n - 1] = top;
            n -= 1;
        }
    }
}

#[inline]
fn span_month_local(month_id: i32) -> SiftScopeSpanC {
    let end = sift_scope_month_end(month_id);
    SiftScopeSpanC {
        all: false,
        hi_open: end == i64::MAX,
        lo: sift_scope_month_start(month_id),
        hi: end,
    }
}

#[inline]
fn span_meets_local(s: &SiftScopeSpanC, lo: i64, hi: i64) -> bool {
    if s.all {
        return true;
    }
    if hi < s.lo {
        return false;
    }
    s.hi_open || lo < s.hi
}

unsafe fn scan_months(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    e: *const c_void,
    bound: Option<&SiftScopeNewestC>,
    set: &mut NewestSet<'_>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads monthmap counts.
    let nb_est = match unsafe { monthmap_nmonths_inner(m, r, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut bk = vec![SiftScopeMonthBucketC::default(); nb_est.max(1) as usize];
    // SAFETY: reads buckets.
    let nb = match unsafe { monthmap_buckets_inner(m, r, bk.as_mut_ptr(), nb_est, err) } {
        Ok(v) => v as usize,
        Err(st) => return st,
    };
    let mut nrefs = 0u32;
    // SAFETY: counts key refs.
    crate::try_status!(unsafe { sift_f2a_scope_key_refs(m, r, ptr::null_mut(), &mut nrefs, err) });
    let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1) as usize];
    let mut got_refs = 0u32;
    // SAFETY: reads key refs.
    crate::try_status!(unsafe {
        sift_f2a_scope_key_refs(m, r, refs.as_mut_ptr(), &mut got_refs, err)
    });
    // SAFETY: reads monthmap granule count.
    let ng_cap = match unsafe { monthmap_ngranules_inner(m, r, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut ords = vec![0u32; ng_cap.max(1) as usize];
    let mut rows = vec![SiftScopeNewestC::default(); SIFT_TSTRIDE_ROWS];
    for bucket in &bk[..nb] {
        let ms = span_month_local(bucket.month_id);
        if let Some(b) = bound
            && ms.lo > b.time
        {
            continue;
        }
        if set.n == set.e.len() && !ms.hi_open && ms.hi <= set.e[0].time {
            break;
        }
        // SAFETY: reads bucket granule ordinals.
        let ng = match unsafe {
            monthmap_bucket_granules_inner(m, r, bucket, ords.as_mut_ptr(), ng_cap, err)
        } {
            Ok(v) => v as usize,
            Err(st) => return st,
        };
        for &ord in &ords[..ng] {
            let gr = refs[ord as usize];
            // SAFETY: scans matching strides in reverse chronological order.
            let st = unsafe {
                scan_granule_strides(
                    e,
                    gr,
                    r.scope_key,
                    true,
                    &mut rows,
                    set,
                    err,
                    |set, ts| {
                        !(ts.time_min > ts.time_max
                            || bound.is_some_and(|b| ts.time_min > b.time)
                            || !span_meets_local(&ms, ts.time_min, ts.time_max)
                            || (set.n == set.e.len() && ts.time_max < set.e[0].time))
                    },
                    |set, row| {
                        if scope_month_of(row.time) == bucket.month_id
                            && bound.is_none_or(|b| NewestSet::cmp_item(&row, b) < 0)
                        {
                            set.offer(row);
                        }
                    },
                )
            };
            crate::try_status!(st);
        }
    }
    set.finish();
    SiftStatus::Ok
}

unsafe fn read_key_refs(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<Vec<SiftScopeGranRefC>, SiftStatus> {
    let mut nrefs = 0u32;
    // SAFETY: counts key refs.
    let st = unsafe { sift_f2a_scope_key_refs(m, r, ptr::null_mut(), &mut nrefs, err) };
    if !st.is_ok() {
        return Err(st);
    }
    let mut refs = vec![SiftScopeGranRefC::default(); nrefs as usize];
    let mut got = 0u32;
    if nrefs > 0 {
        // SAFETY: reads key refs.
        let st = unsafe { sift_f2a_scope_key_refs(m, r, refs.as_mut_ptr(), &mut got, err) };
        if !st.is_ok() {
            return Err(st);
        }
    }
    Ok(refs)
}

unsafe fn scan_granule_strides<C>(
    e: *const c_void,
    gr: SiftScopeGranRefC,
    scope_key: i64,
    reverse: bool,
    rows: &mut [SiftScopeNewestC],
    ctx: &mut C,
    err: *mut SiftErrBuf,
    mut want_stride: impl FnMut(&C, &SiftTimeStrideC) -> bool,
    mut on_row: impl FnMut(&mut C, SiftScopeNewestC),
) -> SiftStatus {
    let mut st_ptr: *const SiftTimeStrideC = ptr::null();
    let mut nst = 0u32;
    // SAFETY: reads time strides.
    crate::try_status!(unsafe {
        sift_f2a_ent_strides(e, gr.global_granule_idx, &mut st_ptr, &mut nst, err)
    });
    let strides = if nst == 0 {
        &[][..]
    } else {
        // SAFETY: `st_ptr` has `nst` entries.
        unsafe { slice::from_raw_parts(st_ptr, nst as usize) }
    };
    let n = strides.len();
    for step in 0..n {
        let s = if reverse { n - 1 - step } else { step };
        if !want_stride(ctx, &strides[s]) {
            continue;
        }
        let mut nr = 0u32;
        // SAFETY: scans stride rows.
        crate::try_status!(unsafe {
            sift_f2a_ent_scan_stride(
                e,
                gr.global_granule_idx,
                s as u32,
                gr.slice_id != SIFT_SCOPE_PURE_GRANULE,
                scope_key,
                rows.as_mut_ptr(),
                &mut nr,
                err,
            )
        });
        for &row in &rows[..nr as usize] {
            on_row(ctx, row);
        }
    }
    SiftStatus::Ok
}

#[derive(Copy, Clone)]
struct RingGran {
    zmax: i64,
    gr: SiftScopeGranRefC,
}

#[allow(clippy::too_many_arguments)]
unsafe fn ring_granules(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    ring: u32,
    e: *const c_void,
    lo: i64,
    hi: i64,
    bound: Option<&SiftScopeNewestC>,
    err: *mut SiftErrBuf,
) -> Result<Vec<RingGran>, SiftStatus> {
    // SAFETY: reads key refs.
    let refs = unsafe { read_key_refs(m, r, err)? };
    let mut g = Vec::with_capacity(refs.len());
    for &gr in &refs {
        let mut zmin = 0i64;
        let mut zmax = 0i64;
        let mut ok = false;
        // SAFETY: queries granule ring zone.
        let st = unsafe {
            sift_f2a_ent_ring_zone(
                e,
                gr.global_granule_idx,
                ring,
                &mut zmin,
                &mut zmax,
                &mut ok,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if !ok || zmax < lo || zmin > hi || bound.is_some_and(|b| zmin > b.time) {
            continue;
        }
        g.push(RingGran { zmax, gr });
    }
    g.sort_unstable_by(|a, b| {
        b.zmax
            .cmp(&a.zmax)
            .then_with(|| a.gr.global_granule_idx.cmp(&b.gr.global_granule_idx))
    });
    Ok(g)
}

unsafe fn ring_walk(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    ring: u32,
    e: *const c_void,
    bound: Option<&SiftScopeNewestC>,
    set: &mut NewestSet<'_>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: collects candidate granules sorted by descending `zmax`.
    let g = match unsafe { ring_granules(m, r, ring, e, i64::MIN, i64::MAX, bound, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut rows = vec![SiftScopeNewestC::default(); 1usize << SIFT_GRANULE_ROW_BITS];
    for rg in g {
        if set.n == set.e.len() && rg.zmax < set.e[0].time {
            break;
        }
        let mut nr = 0u32;
        // SAFETY: scans ring granule rows.
        crate::try_status!(unsafe {
            sift_f2a_ent_scan_ring(
                e,
                rg.gr.global_granule_idx,
                ring,
                rg.gr.slice_id != SIFT_SCOPE_PURE_GRANULE,
                r.scope_key,
                i64::MIN,
                i64::MAX,
                rows.as_mut_ptr(),
                &mut nr,
                err,
            )
        });
        for &row in &rows[..nr as usize] {
            if bound.is_none_or(|b| NewestSet::cmp_item(&row, b) < 0) {
                set.offer(row);
            }
        }
    }
    set.finish();
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn latest_ring_raw(
    m: *const c_void,
    r: &SiftScopeL2RootC,
    ring: u32,
    n: u32,
    filtered: bool,
    e: *const c_void,
    out: *mut SiftScopeNewestC,
    from_ring: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    *from_ring = 0;
    if n == 0 {
        return Ok(0);
    }
    let present = if ring == 0 {
        (r.flags & SIFT_L2_HAS_TOPK) != 0
    } else {
        // SAFETY: checks ring presence.
        unsafe { sift_scope_ring_present(m, r, ring) }
    };
    let mut set_n = 0usize;
    let mut last = SiftScopeNewestC::default();
    let mut bounded = false;
    let mut spill = true;
    if !filtered && present {
        let mut slot = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP as usize];
        let mut k = 0u32;
        // SAFETY: reads ring entries.
        let st = unsafe { scope_topk_get_ring_inner(m, r, ring, slot.as_mut_ptr(), &mut k, err) };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: checks `e->meta_excl_covered`.
        let excl_cov = unsafe { sift_f2a_ent_meta_excl_covered(e) };
        let mut excl_mask = 0u64;
        if excl_cov {
            // SAFETY: reads ring exclusion mask.
            let st = unsafe {
                sift_rs_f2a_scope_ring_excl_mask(
                    m,
                    ptr::from_ref(r).cast::<c_void>(),
                    ring,
                    &mut excl_mask,
                    err,
                )
            };
            if !st.is_ok() {
                return Err(st);
            }
        }
        // SAFETY: checks partial flag.
        let partial = unsafe { sift_scope_ring_partial(r, ring) };
        let mut at = 0u32;
        while set_n < (n as usize) && at < k {
            let idx = at;
            at += 1;
            if ((excl_mask >> idx) & 1) != 0 {
                continue;
            }
            let row = slot[idx as usize];
            let mut is_live = false;
            // SAFETY: checks liveness.
            let st = unsafe { sift_f2a_ent_live(e, row.gidx, row.row_ord, &mut is_live, err) };
            if !st.is_ok() {
                return Err(st);
            }
            if is_live {
                // SAFETY: `set_n < n`.
                unsafe { *out.add(set_n) = row };
                set_n += 1;
            }
        }
        if at > 0 {
            last = slot[(at - 1) as usize];
        }
        *from_ring = set_n as u32;
        bounded = k > 0;
        spill = set_n < (n as usize) && (k == SIFT_SCOPE_TOPK_CAP || partial);
    }
    if spill {
        let rem = (n as usize) - set_n;
        // SAFETY: `out + set_n` has `rem` writable slots.
        let rest_sl = unsafe { slice::from_raw_parts_mut(out.add(set_n), rem) };
        let mut rest = NewestSet { e: rest_sl, n: 0 };
        let b_opt = if bounded { Some(&last) } else { None };
        let st = if ring == 0 {
            // SAFETY: checks monthmap granule count.
            let ng = unsafe { monthmap_ngranules_inner(m, r, err)? };
            if ng > 0 {
                // SAFETY: scans months.
                unsafe { scan_months(m, r, e, b_opt, &mut rest, err) }
            } else {
                SiftStatus::Ok
            }
        } else {
            // SAFETY: walks extra ring granules.
            unsafe { ring_walk(m, r, ring, e, b_opt, &mut rest, err) }
        };
        if !st.is_ok() {
            return Err(st);
        }
        set_n += rest.n;
    }
    Ok(set_n as u32)
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// FFI entrypoint for `sift_scope_latest`.
///
/// # Safety
/// Pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_latest(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    n: u32,
    filtered: bool,
    e: *const c_void,
    out: *mut SiftScopeNewestC,
    from_ring: *mut u32,
    got_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    match unsafe { latest_ring_raw(m, &*r, 0, n, filtered, e, out, &mut *from_ring, err) } {
        Ok(got) => {
            // SAFETY: `got_out` is valid.
            unsafe { *got_out = got };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_scope_latest_ring`.
///
/// # Safety
/// Pointers must be valid (`tie_at_cut` may be null).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_latest_ring(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    ring: u32,
    n: u32,
    filtered: bool,
    e: *const c_void,
    out: *mut SiftScopeNewestC,
    from_ring: *mut u32,
    tie_at_cut: *mut bool,
    got_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries `ntopk_rings`.
    if ring >= unsafe { meta_topk_info(m) }.ntopk_rings {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope ring: ring index out of bounds",
        );
    }
    if !tie_at_cut.is_null() {
        // SAFETY: `tie_at_cut` is non-null.
        unsafe { *tie_at_cut = false };
    }
    // SAFETY: `from_ring` is valid.
    unsafe { *from_ring = 0 };
    if n == 0 {
        // SAFETY: `got_out` is valid.
        unsafe { *got_out = 0 };
        return SiftStatus::Ok;
    }
    let want = if !tie_at_cut.is_null() { n + 1 } else { n };
    let mut tmp = vec![SiftScopeNewestC::default(); want as usize];
    let mut fr = 0u32;
    // SAFETY: reads `want` rows.
    let got = match unsafe {
        latest_ring_raw(
            m,
            &*r,
            ring,
            want,
            filtered,
            e,
            tmp.as_mut_ptr(),
            &mut fr,
            err,
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let kept = got.min(n);
    if kept > 0 {
        // SAFETY: copies `kept` rows to `out`.
        unsafe { ptr::copy_nonoverlapping(tmp.as_ptr(), out, kept as usize) };
    }
    // SAFETY: writes outputs.
    unsafe {
        *from_ring = fr.min(kept);
        if !tie_at_cut.is_null() {
            *tie_at_cut = got > n && tmp[n as usize].time == tmp[(n - 1) as usize].time;
        }
        *got_out = kept;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_ring_ties`.
///
/// # Safety
/// Pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_ring_ties(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    ring: u32,
    value: i64,
    e: *const c_void,
    out: *mut *mut SiftScopeNewestC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries `ntopk_rings`.
    if ring >= unsafe { meta_topk_info(m) }.ntopk_rings {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope ring: ties of ring out of bounds",
        );
    }
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    let mut ties: Vec<SiftScopeNewestC> = Vec::with_capacity(64);
    if ring == 0 {
        // SAFETY: reads monthmap granule count.
        let ngranules = match unsafe { monthmap_ngranules_inner(m, rr, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if ngranules > 0 {
            // SAFETY: reads key refs.
            let refs = match unsafe { read_key_refs(m, rr, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut ords = vec![0u32; ngranules as usize];
            let mut rows = vec![SiftScopeNewestC::default(); SIFT_TSTRIDE_ROWS];
            // SAFETY: reads granules for month of `value`.
            let ng = match unsafe {
                monthmap_granules_inner(
                    m,
                    rr,
                    scope_month_of(value),
                    ords.as_mut_ptr(),
                    ngranules,
                    err,
                )
            } {
                Ok(v) => v as usize,
                Err(st) => return st,
            };
            for &ord in &ords[..ng] {
                // SAFETY: scans strides overlapping `value`.
                let st = unsafe {
                    scan_granule_strides(
                        e,
                        refs[ord as usize],
                        rr.scope_key,
                        false,
                        &mut rows,
                        &mut ties,
                        err,
                        |_, ts| ts.time_min <= value && ts.time_max >= value,
                        |ties, row| {
                            if row.time == value {
                                ties.push(row);
                            }
                        },
                    )
                };
                crate::try_status!(st);
            }
        }
    } else {
        // SAFETY: collects candidate granules matching `value`.
        let g = match unsafe { ring_granules(m, rr, ring, e, value, value, None, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut rows = vec![SiftScopeNewestC::default(); 1usize << SIFT_GRANULE_ROW_BITS];
        for rg in g {
            let mut nr = 0u32;
            // SAFETY: scans ring granule for exact `value`.
            crate::try_status!(unsafe {
                sift_f2a_ent_scan_ring(
                    e,
                    rg.gr.global_granule_idx,
                    ring,
                    rg.gr.slice_id != SIFT_SCOPE_PURE_GRANULE,
                    rr.scope_key,
                    value,
                    value,
                    rows.as_mut_ptr(),
                    &mut nr,
                    err,
                )
            });
            ties.extend_from_slice(&rows[..nr as usize]);
        }
    }
    let alloc_n = ties.len().max(64);
    // SAFETY: allocates output buffer in `CurrentMemoryContext`.
    let dst = unsafe { palloc(alloc_n * size_of::<SiftScopeNewestC>(), false) }
        .cast::<SiftScopeNewestC>();
    if !ties.is_empty() {
        // SAFETY: copies tie entries.
        unsafe { ptr::copy_nonoverlapping(ties.as_ptr(), dst, ties.len()) };
    }
    // SAFETY: writes outputs.
    unsafe {
        *out = dst;
        *n_out = ties.len() as u32;
    }
    SiftStatus::Ok
}

/// # Safety
/// `spec` and `cand` (for `ncand`) must be valid.
pub(crate) unsafe fn sift_scope_rings_pick(
    spec: *mut c_void,
    cand: *const SiftScopeRingCandC,
    ncand: u32,
) -> u32 {
    let mut member_leaf = 0i16;
    let mut time_leaf = 0i16;
    // SAFETY: reads `member_leaf` and `time_leaf` from `spec`.
    unsafe { sift_f2a_spec_rings_info(spec, &mut member_leaf, &mut time_leaf) };
    let mut ok: Vec<SiftScopeRingCandC> = Vec::with_capacity(ncand as usize);
    for i in 0..ncand {
        // SAFETY: `i < ncand`.
        let c = unsafe { *cand.add(i as usize) };
        if c.leaf >= 0
            && c.leaf != member_leaf
            && c.leaf != time_leaf
            && (SIFT_RING_KIND_TIMESTAMP..=SIFT_RING_KIND_ORDINAL).contains(&c.kind)
            && c.nrows > 0
            && (c.nrows - c.nnull) * 100 >= c.nrows * SIFT_SCOPE_RING_NONNULL_PCT
        {
            ok.push(c);
        }
    }
    ok.sort_unstable_by(|x, y| {
        let xs = u128::from(x.nrows - x.nnull) * u128::from(y.nrows);
        let ys = u128::from(y.nrows - y.nnull) * u128::from(x.nrows);
        x.kind
            .cmp(&y.kind)
            .then_with(|| ys.cmp(&xs))
            .then_with(|| x.leaf.cmp(&y.leaf))
    });
    let mut extra = [-1i16; 3];
    let mut rings = 1u32;
    if time_leaf >= 0 {
        for c in &ok {
            if rings >= SIFT_SCOPE_TOPK_RINGS_CAP {
                break;
            }
            extra[(rings - 1) as usize] = c.leaf;
            rings += 1;
        }
    }
    // SAFETY: updates `spec->extra_leaf` and `spec->ntopk_rings`.
    unsafe { sift_f2a_spec_rings_set(spec, rings as u8, extra.as_ptr()) };
    rings
}
