use crate::f2::cube::abi::{
    SiftScopeGranHeadC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeMonthBucketC, SiftScopePartMapEntryC, SiftScopeReadMaskC, SiftScopeSpanC,
    sift_f2a_gran_source_head, sift_f2a_meta_rmask_counts, sift_f2a_monthmap_bucket_granules,
    sift_f2a_monthmap_buckets, sift_f2a_monthmap_ngranules, sift_f2a_monthmap_nmonths,
    sift_f2a_scope_l2_find, sift_f2a_scope_node_at, sift_f2a_scope_node_refs,
    sift_f2a_scope_part_at, sift_f2a_scope_root_at,
};
use crate::f2::cube::palloc;
use core::mem::size_of;
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::read_mask::{
    ScopeTimeSpan, rmask_count_ones, rmask_set_bit, rmask_want_span, rmask_words,
    sorted_members_hit,
};
#[inline]
const fn to_span(s: &SiftScopeSpanC) -> ScopeTimeSpan {
    ScopeTimeSpan {
        all: s.all,
        hi_open: s.hi_open,
        lo: s.lo,
        hi: s.hi,
    }
}
unsafe fn mark_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    span: ScopeTimeSpan,
    nmonths: u32,
    refs: &[SiftScopeGranRefC],
    words: &mut [u64],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cap = 0u32;
        crate::try_status!(sift_f2a_monthmap_ngranules(m, r, &mut cap, err));
        let mut buckets = vec![SiftScopeMonthBucketC::default(); nmonths as usize];
        let mut ords = vec![0u32; cap as usize];
        crate::try_status!(sift_f2a_monthmap_buckets(
            m,
            r,
            buckets.as_mut_ptr(),
            nmonths,
            err
        ));
        let (lo, hi) = span.month_bounds(
            buckets[0].month_id,
            buckets[(nmonths - 1) as usize].month_id,
        );
        for b in &buckets {
            if b.month_id < lo {
                break;
            }
            if b.month_id <= hi {
                let mut n = 0u32;
                crate::try_status!(sift_f2a_monthmap_bucket_granules(
                    m,
                    r,
                    &*b,
                    ords.as_mut_ptr(),
                    cap,
                    &mut n,
                    err
                ));
                for &ord in &ords[..n as usize] {
                    rmask_set_bit(words, refs[ord as usize].global_granule_idx);
                }
            }
        }
        SiftStatus::Ok
    }
}
unsafe fn mark_key(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    span: ScopeTimeSpan,
    words: &mut [u64],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut nmonths = 0u32;
        if !span.all {
            crate::try_status!(sift_f2a_monthmap_nmonths(m, r, &mut nmonths, err));
        }
        if nmonths == 0 {
            let mut buf: Vec<SiftScopeGranRefC> = Vec::with_capacity(128);
            for i in 0..r.l1_count {
                let mut nd = SiftScopeL1NodeC::default();
                crate::try_status!(sift_f2a_scope_node_at(m, r.l1_first + i, &mut nd, err));
                let nr = usize::from(nd.nrefs);
                if buf.len() < nr {
                    buf.resize(nr, SiftScopeGranRefC::default());
                }
                let mut got = 0u32;
                crate::try_status!(sift_f2a_scope_node_refs(
                    m,
                    &nd,
                    buf.as_mut_ptr(),
                    &mut got,
                    err
                ));
                for gr in &buf[..nr] {
                    rmask_set_bit(words, gr.global_granule_idx);
                }
            }
            return SiftStatus::Ok;
        }
        if !span.is_empty() {
            let mut refs: Vec<SiftScopeGranRefC> =
                Vec::with_capacity((r.l1_count as usize * 64).max(64));
            for i in 0..r.l1_count {
                let mut nd = SiftScopeL1NodeC::default();
                crate::try_status!(sift_f2a_scope_node_at(m, r.l1_first + i, &mut nd, err));
                let (nr, old_len) = (usize::from(nd.nrefs), refs.len());
                refs.resize(old_len + nr, SiftScopeGranRefC::default());
                let mut got = 0u32;
                crate::try_status!(sift_f2a_scope_node_refs(
                    m,
                    &nd,
                    refs.as_mut_ptr().add(old_len),
                    &mut got,
                    err
                ));
            }
            return mark_months(m, r, span, nmonths, &refs, words, err);
        }
        SiftStatus::Ok
    }
}
unsafe fn mark_changed(
    m: *const crate::cube::abi::SiftScopeMetaC,
    nparts: u32,
    changed: &[i64],
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    span: ScopeTimeSpan,
    words: &mut [u64],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        for e in 0..nparts {
            let mut part = SiftScopePartMapEntryC::default();
            crate::try_status!(sift_f2a_scope_part_at(m, e, &mut part, err));
            if part.part_gen == 0 {
                continue;
            }
            for g in part.base_granule_idx..(part.base_granule_idx + part.ngranules) {
                let mut h = SiftScopeGranHeadC::default();
                crate::try_status!(sift_f2a_gran_source_head(src, g, &mut h, err));
                if !span.all && (!h.time.has_min_max || !span.meets(h.time.min, h.time.max)) {
                    continue;
                }
                if !h.member.has_min_max || sorted_members_hit(changed, h.member.min, h.member.max)
                {
                    rmask_set_bit(words, g);
                }
            }
        }
        SiftStatus::Ok
    }
}
fn alloc_mask<'a>(total_granules: u64, out: &mut SiftScopeReadMaskC) -> &'a mut [u64] {
    let nw = rmask_words(total_granules);
    unsafe {
        let want = palloc(nw * size_of::<u64>(), true).cast::<u64>();
        *out = SiftScopeReadMaskC {
            n: total_granules as u32,
            want,
            kept: 0,
        };
        slice::from_raw_parts_mut(want, nw)
    }
}
unsafe fn mark_keys(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: &[i64],
    span: ScopeTimeSpan,
    words: &mut [u64],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        for &key in keys {
            let (mut scratch, mut found) = (SiftScopeL2RootC::default(), false);
            crate::try_status!(sift_f2a_scope_l2_find(
                &*m,
                key,
                &mut scratch,
                &mut found,
                err
            ));
            if found {
                crate::try_status!(mark_key(m, &scratch, span, words, err));
            }
        }
        SiftStatus::Ok
    }
}
#[inline]
unsafe fn opt_i64_slice<'a>(p: *const i64, n: u32) -> &'a [i64] {
    if n == 0 || p.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(p, n as usize) }
    }
}
unsafe fn prepare_rmask(
    m: *const crate::cube::abi::SiftScopeMetaC,
    or: &mut SiftScopeReadMaskC,
) -> (&mut SiftScopeReadMaskC, &mut [u64], u32, u32) {
    let (mut total_granules, mut meta_nkeys, mut nparts) = (0u64, 0u32, 0u32);
    unsafe {
        sift_f2a_meta_rmask_counts(m, &mut total_granules, &mut meta_nkeys, &mut nparts);
        let words = alloc_mask(total_granules, or);
        (or, words, meta_nkeys, nparts)
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeRmaskBuildArgs<'a0, 'a1> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub keys: *const i64,
    pub nkeys: u32,
    pub changed: *const i64,
    pub nchanged: u32,
    pub src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub span: &'a0 SiftScopeSpanC,
    pub out: *mut SiftScopeReadMaskC,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_rmask_build(
    SiftRsF2aScopeRmaskBuildArgs {
        m,
        keys,
        nkeys,
        changed,
        nchanged,
        src,
        span,
        out,
        err,
    }: SiftRsF2aScopeRmaskBuildArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let ((or, words, meta_nkeys, nparts), sp, ksl, csl) = (
            prepare_rmask(m, &mut *out),
            to_span(span),
            opt_i64_slice(keys, nkeys),
            opt_i64_slice(changed, nchanged),
        );
        if !ksl.is_empty() {
            crate::try_status!(mark_keys(m, ksl, sp, words, err));
        } else {
            for i in 0..meta_nkeys {
                let mut root = SiftScopeL2RootC::default();
                crate::try_status!(sift_f2a_scope_root_at(m, i, &mut root, err));
                crate::try_status!(mark_key(m, &root, sp, words, err));
            }
        }
        if !csl.is_empty() {
            crate::try_status!(mark_changed(m, nparts, csl, src, sp, words, err));
        }
        or.kept += rmask_count_ones(words, or.n);
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeRmaskMembersArgs<'a0> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub keys: *const i64,
    pub nkeys: u32,
    pub members: *const i64,
    pub nmembers: u32,
    pub src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub out: *mut SiftScopeReadMaskC,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_rmask_members(
    SiftRsF2aScopeRmaskMembersArgs {
        m,
        keys,
        nkeys,
        members,
        nmembers,
        src,
        out,
        err,
    }: SiftRsF2aScopeRmaskMembersArgs<'_>,
) -> SiftStatus {
    unsafe {
        let all = ScopeTimeSpan {
            all: true,
            hi_open: true,
            lo: i64::MIN,
            hi: 0,
        };
        let ((or, words, _meta_nkeys, nparts), ksl, msl) = (
            prepare_rmask(m, &mut *out),
            opt_i64_slice(keys, nkeys),
            opt_i64_slice(members, nmembers),
        );
        if !ksl.is_empty() {
            crate::try_status!(mark_keys(m, ksl, all, words, err));
        }
        if !msl.is_empty() {
            crate::try_status!(mark_changed(m, nparts, msl, src, all, words, err));
        }
        or.kept += rmask_count_ones(words, or.n);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rmask_want_span(
    k: *const SiftScopeReadMaskC,
    first: u32,
    n: u32,
) -> bool {
    let (words, total) = unsafe {
        let kr = &*k;
        (
            slice::from_raw_parts(kr.want, rmask_words(u64::from(kr.n))),
            kr.n,
        )
    };
    rmask_want_span(words, total, first, n)
}
