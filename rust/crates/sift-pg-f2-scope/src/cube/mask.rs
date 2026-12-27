//! Thin FFI shim for `src/col/f2/cube/mask.c` delegating bitset and span math
//! to `#![forbid(unsafe_code)]` `sift_f2_cube::read_mask`.

use core::mem::size_of;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::read_mask::{
    ScopeTimeSpan, rmask_count_ones, rmask_set_bit, rmask_want_span, rmask_words,
    sorted_members_hit,
};

use crate::f2::cube::abi::{
    SiftScopeGranHeadC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeMonthBucketC, SiftScopePartMapEntryC, SiftScopeReadMaskC, SiftScopeSpanC,
    sift_f2a_gran_source_head, sift_f2a_meta_rmask_counts, sift_f2a_monthmap_bucket_granules,
    sift_f2a_monthmap_buckets, sift_f2a_monthmap_ngranules, sift_f2a_monthmap_nmonths,
    sift_f2a_scope_l2_find, sift_f2a_scope_node_at, sift_f2a_scope_node_refs,
    sift_f2a_scope_part_at, sift_f2a_scope_root_at,
};
use crate::f2::cube::palloc;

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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cap = 0u32;
    // SAFETY: queries monthmap granule count via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_f2a_monthmap_ngranules(m, r, &mut cap, err) });
    let mut buckets = vec![SiftScopeMonthBucketC::default(); nmonths as usize];
    let mut ords = vec![0u32; cap as usize];
    // SAFETY: reads monthmap buckets.
    crate::try_status!(unsafe {
        sift_f2a_monthmap_buckets(m, r, buckets.as_mut_ptr(), nmonths, err)
    });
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
            // SAFETY: reads bucket granule ordinals.
            crate::try_status!(unsafe {
                sift_f2a_monthmap_bucket_granules(m, r, b, ords.as_mut_ptr(), cap, &mut n, err)
            });
            for &ord in &ords[..n as usize] {
                rmask_set_bit(words, refs[ord as usize].global_granule_idx);
            }
        }
    }
    SiftStatus::Ok
}

unsafe fn mark_key(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    span: ScopeTimeSpan,
    words: &mut [u64],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nmonths = 0u32;
    if !span.all {
        // SAFETY: queries monthmap count.
        crate::try_status!(unsafe { sift_f2a_monthmap_nmonths(m, r, &mut nmonths, err) });
    }
    if nmonths == 0 {
        let mut buf: Vec<SiftScopeGranRefC> = Vec::with_capacity(128);
        for i in 0..r.l1_count {
            let mut nd = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node and its granule refs.
            crate::try_status!(unsafe { sift_f2a_scope_node_at(m, r.l1_first + i, &mut nd, err) });
            let nr = usize::from(nd.nrefs);
            if buf.len() < nr {
                buf.resize(nr, SiftScopeGranRefC::default());
            }
            let mut got = 0u32;
            // SAFETY: reads node granule refs into `buf`.
            crate::try_status!(unsafe {
                sift_f2a_scope_node_refs(m, &nd, buf.as_mut_ptr(), &mut got, err)
            });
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
            // SAFETY: reads L1 node.
            crate::try_status!(unsafe { sift_f2a_scope_node_at(m, r.l1_first + i, &mut nd, err) });
            let nr = usize::from(nd.nrefs);
            let old_len = refs.len();
            refs.resize(old_len + nr, SiftScopeGranRefC::default());
            let mut got = 0u32;
            // SAFETY: reads node refs into tail.
            crate::try_status!(unsafe {
                sift_f2a_scope_node_refs(m, &nd, refs.as_mut_ptr().add(old_len), &mut got, err)
            });
        }
        // SAFETY: marks granules matching `span`.
        return unsafe { mark_months(m, r, span, nmonths, &refs, words, err) };
    }
    SiftStatus::Ok
}

unsafe fn mark_changed(
    m: *const crate::cube::abi::SiftScopeMetaC,
    nparts: u32,
    changed: &[i64],
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    span: ScopeTimeSpan,
    words: &mut [u64],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for e in 0..nparts {
        let mut part = SiftScopePartMapEntryC::default();
        // SAFETY: reads part map entry `e`.
        crate::try_status!(unsafe { sift_f2a_scope_part_at(m, e, &mut part, err) });
        if part.part_gen == 0 {
            continue;
        }
        for g in part.base_granule_idx..(part.base_granule_idx + part.ngranules) {
            let mut h = SiftScopeGranHeadC::default();
            // SAFETY: calls `src->head` inside `SIFT_HOST_TRY`.
            crate::try_status!(unsafe { sift_f2a_gran_source_head(src, g, &mut h, err) });
            if !span.all && (!h.time.has_min_max || !span.meets(h.time.min, h.time.max)) {
                continue;
            }
            if !h.member.has_min_max || sorted_members_hit(changed, h.member.min, h.member.max) {
                rmask_set_bit(words, g);
            }
        }
    }
    SiftStatus::Ok
}

unsafe fn alloc_mask<'a>(total_granules: u64, out: &mut SiftScopeReadMaskC) -> &'a mut [u64] {
    let nw = rmask_words(total_granules);
    // SAFETY: allocates zeroed bitset words in `CurrentMemoryContext`.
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for &key in keys {
        let mut scratch = SiftScopeL2RootC::default();
        let mut found = false;
        // SAFETY: finds L2 root for `key` and marks granules.
        crate::try_status!(unsafe {
            sift_f2a_scope_l2_find(m, key, &mut scratch, &mut found, err)
        });
        if found {
            // SAFETY: marks granules for `scratch`.
            crate::try_status!(unsafe { mark_key(m, &scratch, span, words, err) });
        }
    }
    SiftStatus::Ok
}

#[inline]
unsafe fn opt_i64_slice<'a>(p: *const i64, n: u32) -> &'a [i64] {
    if n == 0 || p.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `p` spans `n` elements.
        unsafe { slice::from_raw_parts(p, n as usize) }
    }
}

unsafe fn prepare_rmask<'a>(
    m: *const crate::cube::abi::SiftScopeMetaC,
    out: *mut SiftScopeReadMaskC,
) -> (&'a mut SiftScopeReadMaskC, &'a mut [u64], u32, u32) {
    let (mut total_granules, mut meta_nkeys, mut nparts) = (0u64, 0u32, 0u32);
    // SAFETY: queries meta counts and allocates mask buffer.
    unsafe {
        sift_f2a_meta_rmask_counts(m, &mut total_granules, &mut meta_nkeys, &mut nparts);
        let or = &mut *out;
        let words = alloc_mask(total_granules, or);
        (or, words, meta_nkeys, nparts)
    }
}

/// FFI entrypoint for `sift_scope_rmask_build`.
///
/// # Safety
/// Pointers must be valid for their counts.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2a_scope_rmask_build(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    span: *const SiftScopeSpanC,
    out: *mut SiftScopeReadMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: prepares read mask and borrows caller span and slices.
    let ((or, words, meta_nkeys, nparts), sp, ksl, csl) = unsafe {
        (
            prepare_rmask(m, out),
            to_span(&*span),
            opt_i64_slice(keys, nkeys),
            opt_i64_slice(changed, nchanged),
        )
    };
    if !ksl.is_empty() {
        // SAFETY: marks specified keys.
        crate::try_status!(unsafe { mark_keys(m, ksl, sp, words, err) });
    } else {
        for i in 0..meta_nkeys {
            let mut root = SiftScopeL2RootC::default();
            // SAFETY: reads root `i` and marks its granules.
            crate::try_status!(unsafe { sift_f2a_scope_root_at(m, i, &mut root, err) });
            // SAFETY: marks granules for `root`.
            crate::try_status!(unsafe { mark_key(m, &root, sp, words, err) });
        }
    }
    if !csl.is_empty() {
        // SAFETY: marks granules overlapping changed members.
        crate::try_status!(unsafe { mark_changed(m, nparts, csl, src, sp, words, err) });
    }
    or.kept += rmask_count_ones(words, or.n);
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_rmask_members`.
///
/// # Safety
/// Pointers must be valid for their counts.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2a_scope_rmask_members(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    members: *const i64,
    nmembers: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut SiftScopeReadMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let all = ScopeTimeSpan {
        all: true,
        hi_open: true,
        lo: i64::MIN,
        hi: 0,
    };
    // SAFETY: prepares read mask and borrows caller slices.
    let ((or, words, _meta_nkeys, nparts), ksl, msl) = unsafe {
        (
            prepare_rmask(m, out),
            opt_i64_slice(keys, nkeys),
            opt_i64_slice(members, nmembers),
        )
    };
    if !ksl.is_empty() {
        // SAFETY: marks specified keys.
        crate::try_status!(unsafe { mark_keys(m, ksl, all, words, err) });
    }
    if !msl.is_empty() {
        // SAFETY: marks granules overlapping `members`.
        crate::try_status!(unsafe { mark_changed(m, nparts, msl, src, all, words, err) });
    }
    or.kept += rmask_count_ones(words, or.n);
    SiftStatus::Ok
}

/// # Safety
/// `k` must be valid.
pub(crate) unsafe fn sift_rmask_want_span(
    k: *const SiftScopeReadMaskC,
    first: u32,
    n: u32,
) -> bool {
    // SAFETY: `k` is valid and `k.want` holds `rmask_words(k.n)` words.
    let (words, total) = unsafe {
        let kr = &*k;
        (
            slice::from_raw_parts(kr.want, rmask_words(u64::from(kr.n))),
            kr.n,
        )
    };
    rmask_want_span(words, total, first, n)
}
