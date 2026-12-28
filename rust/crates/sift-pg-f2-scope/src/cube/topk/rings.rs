use super::monthmap::{
    monthmap_bucket_granules_inner, monthmap_buckets_inner, monthmap_granules_inner,
    monthmap_ngranules_inner, monthmap_nmonths_inner,
};
use super::*;
pub unsafe fn sift_rs_f2a_scope_monthmap_granules(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    month: i32,
    out: *mut u32,
    max: u32,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { monthmap_granules_inner(m, r, month, out, max, err) } {
        Ok(n) => {
            *n_out = n;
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
        sift_newest_cmp(a, b)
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
use crate::f2::cube::overlay::span_meets as span_meets_local;
unsafe fn scan_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    e: *const sift_abi::HostScopeEntity,
    bound: Option<&SiftScopeNewestC>,
    set: &mut NewestSet<'_>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let nb_est = sift_pg_base::try_status!(value, monthmap_nmonths_inner(m, r, err));
        let mut bk = vec![SiftScopeMonthBucketC::default(); nb_est.max(1) as usize];
        let nb = match monthmap_buckets_inner(m, r, bk.as_mut_ptr(), nb_est, err) {
            Ok(v) => v as usize,
            Err(st) => return st,
        };
        let mut nrefs = 0u32;
        crate::try_status!(sift_f2a_scope_key_refs(
            m,
            r,
            ptr::null_mut(),
            &mut nrefs,
            err
        ));
        let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1) as usize];
        let mut got_refs = 0u32;
        crate::try_status!(sift_f2a_scope_key_refs(
            m,
            r,
            refs.as_mut_ptr(),
            &mut got_refs,
            err
        ));
        let ng_cap = sift_pg_base::try_status!(value, monthmap_ngranules_inner(m, r, err));
        let mut ords = vec![0u32; ng_cap.max(1) as usize];
        let mut rows = vec![SiftScopeNewestC::default(); SIFT_TSTRIDE_ROWS as usize];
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
            let ng = match monthmap_bucket_granules_inner(
                m,
                r,
                bucket,
                ords.as_mut_ptr(),
                ng_cap,
                err,
            ) {
                Ok(v) => v as usize,
                Err(st) => return st,
            };
            for &ord in &ords[..ng] {
                let gr = refs[ord as usize];
                let st = scan_granule_strides(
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
                );
                crate::try_status!(st);
            }
        }
        set.finish();
        SiftStatus::Ok
    }
}
unsafe fn read_key_refs(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    err: &mut SiftErrBuf,
) -> Result<Vec<SiftScopeGranRefC>, SiftStatus> {
    unsafe {
        let mut nrefs = 0u32;
        crate::check_status(sift_f2a_scope_key_refs(
            m,
            r,
            ptr::null_mut(),
            &mut nrefs,
            err,
        ))?;
        let mut refs = vec![SiftScopeGranRefC::default(); nrefs as usize];
        let mut got = 0u32;
        if nrefs > 0 {
            crate::check_status(sift_f2a_scope_key_refs(
                m,
                r,
                refs.as_mut_ptr(),
                &mut got,
                err,
            ))?;
        }
        Ok(refs)
    }
}
unsafe fn scan_granule_strides<C>(
    e: *const sift_abi::HostScopeEntity,
    gr: SiftScopeGranRefC,
    scope_key: i64,
    reverse: bool,
    rows: &mut [SiftScopeNewestC],
    ctx: &mut C,
    err: &mut SiftErrBuf,
    mut want_stride: impl FnMut(&C, &SiftTimeStrideC) -> bool,
    mut on_row: impl FnMut(&mut C, SiftScopeNewestC),
) -> SiftStatus {
    unsafe {
        let (mut st_ptr, mut nst) = (ptr::null(), 0u32);
        crate::try_status!(sift_f2a_ent_strides(
            e,
            gr.global_granule_idx,
            &mut st_ptr,
            &mut nst,
            err
        ));
        let strides = if nst == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(st_ptr, nst as usize)
        };
        let n = strides.len();
        for step in 0..n {
            let s = if reverse { n - 1 - step } else { step };
            if !want_stride(ctx, &strides[s]) {
                continue;
            }
            let mut nr = 0u32;
            crate::try_status!(sift_f2a_ent_scan_stride(SiftF2aEntScanStrideArgs {
                e,
                gidx: gr.global_granule_idx,
                stride: s as u32,
                impure: gr.slice_id != SIFT_SCOPE_PURE_GRANULE,
                key: scope_key,
                out: rows.as_mut_ptr(),
                n_out: &mut nr,
                err
            }));
            for &row in &rows[..nr as usize] {
                on_row(ctx, row);
            }
        }
        SiftStatus::Ok
    }
}
#[derive(Copy, Clone)]
struct RingGran {
    zmax: i64,
    gr: SiftScopeGranRefC,
}
struct RingGranulesArgs<'a0, 'a1, 'a2> {
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &'a0 SiftScopeL2RootC,
    ring: u32,
    e: *const sift_abi::HostScopeEntity,
    lo: i64,
    hi: i64,
    bound: Option<&'a1 SiftScopeNewestC>,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn ring_granules(
    RingGranulesArgs {
        m,
        r,
        ring,
        e,
        lo,
        hi,
        bound,
        err,
    }: RingGranulesArgs<'_, '_, '_>,
) -> Result<Vec<RingGran>, SiftStatus> {
    unsafe {
        let refs = read_key_refs(m, r, err)?;
        let mut g = Vec::with_capacity(refs.len());
        for &gr in &refs {
            let (mut zmin, mut zmax, mut ok) = (0i64, 0i64, false);
            crate::check_status(sift_f2a_ent_ring_zone(
                e,
                gr.global_granule_idx,
                ring,
                &mut zmin,
                &mut zmax,
                &mut ok,
                err,
            ))?;
            if !ok || zmax < lo || zmin > hi || bound.is_some_and(|b| zmin > b.time) {
                continue;
            }
            g.push(RingGran { zmax, gr });
        }
        sift_host::sort::sort_unstable_by(&mut g[..], &mut |a, b| {
            b.zmax
                .cmp(&a.zmax)
                .then_with(|| a.gr.global_granule_idx.cmp(&b.gr.global_granule_idx))
        });
        Ok(g)
    }
}
unsafe fn ring_walk(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    ring: u32,
    e: *const sift_abi::HostScopeEntity,
    bound: Option<&SiftScopeNewestC>,
    set: &mut NewestSet<'_>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g = sift_pg_base::try_status!(
            value,
            ring_granules(RingGranulesArgs {
                m,
                r,
                ring,
                e,
                lo: i64::MIN,
                hi: i64::MAX,
                bound,
                err
            })
        );
        let mut rows = vec![SiftScopeNewestC::default(); 1usize << SIFT_GRANULE_ROW_BITS];
        for rg in g {
            if set.n == set.e.len() && rg.zmax < set.e[0].time {
                break;
            }
            let mut nr = 0u32;
            crate::try_status!(sift_f2a_ent_scan_ring(SiftF2aEntScanRingArgs {
                e,
                gidx: rg.gr.global_granule_idx,
                ring,
                impure: rg.gr.slice_id != SIFT_SCOPE_PURE_GRANULE,
                key: r.scope_key,
                lo: i64::MIN,
                hi: i64::MAX,
                out: rows.as_mut_ptr(),
                n_out: &mut nr,
                err
            }));
            for &row in &rows[..nr as usize] {
                if bound.is_none_or(|b| NewestSet::cmp_item(&row, b) < 0) {
                    set.offer(row);
                }
            }
        }
        set.finish();
        SiftStatus::Ok
    }
}
struct LatestRingRawArgs<'a0, 'a1, 'a2> {
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &'a0 SiftScopeL2RootC,
    ring: u32,
    n: u32,
    filtered: bool,
    e: *const sift_abi::HostScopeEntity,
    out: *mut SiftScopeNewestC,
    from_ring: &'a1 mut u32,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn latest_ring_raw(
    LatestRingRawArgs {
        m,
        r,
        ring,
        n,
        filtered,
        e,
        out,
        from_ring,
        err,
    }: LatestRingRawArgs<'_, '_, '_>,
) -> Result<u32, SiftStatus> {
    unsafe {
        *from_ring = 0;
        if n == 0 {
            return Ok(0);
        }
        let present = if ring == 0 {
            (r.flags & SIFT_L2_HAS_TOPK) != 0
        } else {
            sift_scope_ring_present(m, r, ring)
        };
        let (mut set_n, mut last) = (0usize, SiftScopeNewestC::default());
        let (mut bounded, mut spill) = (false, true);
        if !filtered && present {
            let mut slot = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
            let mut k = 0u32;
            crate::check_status(scope_topk_get_ring_inner(
                m,
                r,
                ring,
                slot.as_mut_ptr(),
                &mut k,
                err,
            ))?;
            let excl_cov = sift_f2a_ent_meta_excl_covered(e);
            let mut excl_mask = 0u64;
            if excl_cov {
                crate::check_status(sift_rs_f2a_scope_ring_excl_mask(
                    m,
                    ptr::from_ref(r).cast(),
                    ring,
                    &mut excl_mask,
                    err,
                ))?;
            }
            let partial = sift_scope_ring_partial(r, ring);
            let mut at = 0u32;
            while set_n < (n as usize) && at < k {
                let idx = at;
                at += 1;
                if ((excl_mask >> idx) & 1) != 0 {
                    continue;
                }
                let row = slot[idx as usize];
                let mut is_live = false;
                crate::check_status(sift_f2a_ent_live(
                    e,
                    row.gidx,
                    row.row_ord,
                    &mut is_live,
                    err,
                ))?;
                if is_live {
                    *out.add(set_n) = row;
                    set_n += 1;
                }
            }
            if at > 0 {
                last = slot[(at - 1) as usize];
            }
            *from_ring = set_n as u32;
            bounded = k > 0;
            spill = set_n < (n as usize) && (k == SIFT_SCOPE_TOPK_CAP as u32 || partial);
        }
        if spill {
            let rem = (n as usize) - set_n;
            let rest_sl = slice::from_raw_parts_mut(out.add(set_n), rem);
            let mut rest = NewestSet { e: rest_sl, n: 0 };
            let b_opt = if bounded { Some(&last) } else { None };
            crate::check_status(if ring == 0 {
                let ng = monthmap_ngranules_inner(m, r, err)?;
                if ng > 0 {
                    scan_months(m, r, e, b_opt, &mut rest, err)
                } else {
                    SiftStatus::Ok
                }
            } else {
                ring_walk(m, r, ring, e, b_opt, &mut rest, err)
            })?;
            set_n += rest.n;
        }
        Ok(set_n as u32)
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeLatestArgs<'a0, 'a1, 'a2> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub r: &'a0 SiftScopeL2RootC,
    pub n: u32,
    pub filtered: bool,
    pub e: *const sift_abi::HostScopeEntity,
    pub out: *mut SiftScopeNewestC,
    pub from_ring: &'a1 mut u32,
    pub got_out: *mut u32,
    pub err: &'a2 mut SiftErrBuf,
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub unsafe fn sift_rs_f2a_scope_latest(
    SiftRsF2aScopeLatestArgs {
        m,
        r,
        n,
        filtered,
        e,
        out,
        from_ring,
        got_out,
        err,
    }: SiftRsF2aScopeLatestArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        match latest_ring_raw(LatestRingRawArgs {
            m,
            r,
            ring: 0,
            n,
            filtered,
            e,
            out,
            from_ring: &mut *from_ring,
            err,
        }) {
            Ok(got) => {
                *got_out = got;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeLatestRingArgs<'a0, 'a1, 'a2> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub r: &'a0 SiftScopeL2RootC,
    pub ring: u32,
    pub n: u32,
    pub filtered: bool,
    pub e: *const sift_abi::HostScopeEntity,
    pub out: *mut SiftScopeNewestC,
    pub from_ring: &'a1 mut u32,
    pub tie_at_cut: *mut bool,
    pub got_out: *mut u32,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_latest_ring(
    SiftRsF2aScopeLatestRingArgs {
        m,
        r,
        ring,
        n,
        filtered,
        e,
        out,
        from_ring,
        tie_at_cut,
        got_out,
        err,
    }: SiftRsF2aScopeLatestRingArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if ring >= meta_topk_info(m).ntopk_rings {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope ring: ring index out of bounds",
            );
        }
        sift_pg_base::guard::write_opt(tie_at_cut, false);
        *from_ring = 0;
        if n == 0 {
            *got_out = 0;
            return SiftStatus::Ok;
        }
        let want = if !tie_at_cut.is_null() { n + 1 } else { n };
        let mut tmp = vec![SiftScopeNewestC::default(); want as usize];
        let mut fr = 0u32;
        let got = match latest_ring_raw(LatestRingRawArgs {
            m,
            r,
            ring,
            n: want,
            filtered,
            e,
            out: tmp.as_mut_ptr(),
            from_ring: &mut fr,
            err,
        }) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let kept = got.min(n);
        if kept > 0 {
            ptr::copy_nonoverlapping(tmp.as_ptr(), out, kept as usize);
        }
        *from_ring = fr.min(kept);
        if !tie_at_cut.is_null() {
            *tie_at_cut = got > n && tmp[n as usize].time == tmp[(n - 1) as usize].time;
        }
        *got_out = kept;
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeRingTiesArgs<'a0, 'a1, 'a2> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub r: *const SiftScopeL2RootC,
    pub ring: u32,
    pub value: i64,
    pub e: *const sift_abi::HostScopeEntity,
    pub out: &'a0 mut *mut SiftScopeNewestC,
    pub n_out: &'a1 mut u32,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_ring_ties(
    SiftRsF2aScopeRingTiesArgs {
        m,
        r,
        ring,
        value,
        e,
        out,
        n_out,
        err,
    }: SiftRsF2aScopeRingTiesArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if ring >= meta_topk_info(m).ntopk_rings {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope ring: ties of ring out of bounds",
            );
        }
        let rr = &*r;
        let mut ties: Vec<SiftScopeNewestC> = Vec::with_capacity(64);
        if ring == 0 {
            let ngranules = sift_pg_base::try_status!(value, monthmap_ngranules_inner(m, rr, err));
            if ngranules > 0 {
                let refs = sift_pg_base::try_status!(value, read_key_refs(m, rr, err));
                let mut ords = vec![0u32; ngranules as usize];
                let mut rows = vec![SiftScopeNewestC::default(); SIFT_TSTRIDE_ROWS as usize];
                let ng = match monthmap_granules_inner(
                    m,
                    rr,
                    scope_month_of(value),
                    ords.as_mut_ptr(),
                    ngranules,
                    err,
                ) {
                    Ok(v) => v as usize,
                    Err(st) => return st,
                };
                for &ord in &ords[..ng] {
                    let st = scan_granule_strides(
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
                    );
                    crate::try_status!(st);
                }
            }
        } else {
            let g = sift_pg_base::try_status!(
                value,
                ring_granules(RingGranulesArgs {
                    m,
                    r: rr,
                    ring,
                    e,
                    lo: value,
                    hi: value,
                    bound: None,
                    err
                })
            );
            let mut rows = vec![SiftScopeNewestC::default(); 1usize << SIFT_GRANULE_ROW_BITS];
            for rg in g {
                let mut nr = 0u32;
                crate::try_status!(sift_f2a_ent_scan_ring(SiftF2aEntScanRingArgs {
                    e,
                    gidx: rg.gr.global_granule_idx,
                    ring,
                    impure: rg.gr.slice_id != SIFT_SCOPE_PURE_GRANULE,
                    key: rr.scope_key,
                    lo: value,
                    hi: value,
                    out: rows.as_mut_ptr(),
                    n_out: &mut nr,
                    err
                }));
                ties.extend_from_slice(&rows[..nr as usize]);
            }
        }
        let alloc_n = ties.len().max(64);
        let dst = palloc(alloc_n * size_of::<SiftScopeNewestC>(), false).cast::<SiftScopeNewestC>();
        sift_pg_base::guard::write_slice(dst, ties.as_ref());
        *out = dst;
        *n_out = ties.len() as u32;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_scope_rings_pick(
    spec: *mut sift_abi::handles::SiftAggSpec,
    cand: *const SiftScopeRingCandC,
    ncand: u32,
) -> u32 {
    unsafe {
        let (mut member_leaf, mut time_leaf) = (0i16, 0i16);
        sift_f2a_spec_rings_info(spec.cast(), &mut member_leaf, &mut time_leaf);
        let mut ok: Vec<SiftScopeRingCandC> = Vec::with_capacity(ncand as usize);
        for &c in sift_pg_base::guard::opt_slice(cand, ncand.max(0) as usize) {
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
        sift_host::sort::sort_unstable_by(&mut ok[..], &mut |x, y| {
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
                if rings >= SIFT_SCOPE_TOPK_RINGS_CAP as u32 {
                    break;
                }
                extra[(rings - 1) as usize] = c.leaf;
                rings += 1;
            }
        }
        sift_f2a_spec_rings_set(spec.cast(), rings as u8, extra.as_ptr());
        rings
    }
}
