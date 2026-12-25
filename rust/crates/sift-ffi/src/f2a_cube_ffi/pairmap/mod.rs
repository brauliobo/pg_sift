//! Thin FFI shim for `src/col/f2/cube/pairmap.c` delegating CSR construction,
//! binary searches, clustering heuristics, and two-way diffing to
//! `#![forbid(unsafe_code)]` `sift_f2_cube::pairmap`.

use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::pairmap::{CsrPairMapView, PairLike, build_csr, sort_dedup_keys};

use crate::f2a_cube_ffi::abi::{
    SIFT_SCOPE_UNASSIGNED_KEY, SiftScopeDirtyC, SiftScopeMemberKeyC, SiftScopeMemberSpanC,
    SiftScopeOwnersC, SiftScopePairMapC, sift_f2a_probe_bump_lookups, sift_f2a_probe_close,
    sift_f2a_probe_key_at, sift_f2a_probe_lookup_member, sift_f2a_probe_lower_bound,
    sift_f2a_probe_member_at, sift_f2a_probe_meta, sift_f2a_probe_ordinal_at,
    sift_f2a_probe_range_hits,
};
use crate::f2a_cube_ffi::{palloc, palloc_huge, pfree};

pub(crate) mod diff;

pub(crate) use diff::spm_next_res;
pub use diff::{
    sift_rs_f2a_spm_diff, sift_rs_f2a_spm_diff_keys, sift_rs_f2a_spm_find, sift_rs_f2a_spm_next,
    sift_rs_f2a_spm_owners, sift_rs_f2a_spm_owns_key, sift_rs_f2a_spm_primary_key,
    sift_rs_f2a_spm_range_hits, sift_spm_cluster_auto, sift_spm_cluster_flags,
    sift_spm_first_multi, sift_spm_has_repeat, sift_spm_single_pct,
};

impl PairLike for SiftScopeMemberKeyC {
    #[inline]
    fn member(&self) -> i64 {
        self.member
    }

    #[inline]
    fn key(&self) -> i64 {
        self.key
    }
}

/// Borrows an in-memory CSR `SiftScopePairMapC` (when `probe.is_null()` and `base.is_null()`)
/// as a safe `CsrPairMapView`.
///
/// # Safety
/// `pm` must be a valid non-probe, non-patched CSR pair map.
pub(super) unsafe fn csr_view<'a>(pm: &'a SiftScopePairMapC) -> CsrPairMapView<'a> {
    // SAFETY: CSR arrays have lengths `nkeys`, `nmembers`, `nmembers + 1`, `npairs`.
    unsafe {
        let scope_keys = if pm.nkeys == 0 || pm.scope_keys.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(pm.scope_keys, pm.nkeys as usize)
        };
        let member_ids = if pm.nmembers == 0 || pm.member_ids.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(pm.member_ids, pm.nmembers as usize)
        };
        let offsets = if pm.offsets.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(pm.offsets, (pm.nmembers as usize) + 1)
        };
        let key_ordinals = if pm.npairs == 0 || pm.key_ordinals.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(pm.key_ordinals, pm.npairs as usize)
        };
        CsrPairMapView {
            scope_keys,
            member_ids,
            offsets,
            key_ordinals,
        }
    }
}

/// Advances `it` and returns the next owner key, or `Ok(None)` at end.
///
/// # Safety
/// `pmr`, `it`, and `err` must be valid.
pub(super) unsafe fn spm_iter_next_key(
    pmr: &SiftScopePairMapC,
    it: &mut SiftScopeOwnersC,
    err: *mut SiftErrBuf,
) -> Result<Option<i64>, SiftStatus> {
    let mut ord = 0u32;
    let mut more = false;
    // SAFETY: advances iterator and resolves key.
    unsafe {
        let st = diff::spm_next_res(it, &mut ord, &mut more, err);
        if !st.is_ok() {
            return Err(st);
        }
        if !more {
            return Ok(None);
        }
        let mut kv = 0i64;
        let st = spm_key_of_res(pmr, ord, &mut kv, err);
        if !st.is_ok() {
            return Err(st);
        }
        Ok(Some(kv))
    }
}

/// Iterates every scope key owned by `member` in `pm`, invoking `on_key` for each.
///
/// # Safety
/// `pm` and `err` must be valid.
pub(crate) unsafe fn for_each_owner_key(
    pm: *const SiftScopePairMapC,
    member: i64,
    err: *mut SiftErrBuf,
    mut on_key: impl FnMut(i64) -> SiftStatus,
) -> SiftStatus {
    let mut it = crate::f2a_cube_ffi::empty_owners();
    // SAFETY: queries owners of `member` in `pm`.
    crate::try_status!(unsafe { spm_owners_res(pm, member, &mut it, err) });
    // SAFETY: `pm` is valid.
    let pmr = unsafe { &*pm };
    loop {
        // SAFETY: advances owner iterator and resolves key.
        let kv = match unsafe { spm_iter_next_key(pmr, &mut it, err) } {
            Ok(Some(k)) => k,
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        };
        crate::try_status!(on_key(kv));
    }
}

pub(super) struct ProbeMeta {
    pub nsingle: u32,
    pub repeat: bool,
    pub has_multi: bool,
    pub lazy_keys: bool,
    pub first_multi: i64,
    pub has_lower_bound: bool,
    pub has_lookup_member: bool,
    pub has_range_hits: bool,
}

pub(super) unsafe fn probe_meta(probe: *const c_void) -> ProbeMeta {
    let mut m = ProbeMeta {
        nsingle: 0,
        repeat: false,
        has_multi: false,
        lazy_keys: false,
        first_multi: 0,
        has_lower_bound: false,
        has_lookup_member: false,
        has_range_hits: false,
    };
    // SAFETY: `probe` is non-null and valid.
    unsafe {
        sift_f2a_probe_meta(
            probe,
            &mut m.nsingle,
            &mut m.repeat,
            &mut m.has_multi,
            &mut m.lazy_keys,
            &mut m.first_multi,
            &mut m.has_lower_bound,
            &mut m.has_lookup_member,
            &mut m.has_range_hits,
        );
    }
    m
}

unsafe fn alloc_huge_copy<T: Copy>(src: &[T]) -> *mut T {
    let count = src.len().max(1);
    // SAFETY: allocates huge PG buffer and copies `src` into it.
    unsafe {
        let p = palloc_huge(count * size_of::<T>(), false).cast::<T>();
        if !src.is_empty() {
            ptr::copy_nonoverlapping(src.as_ptr(), p, src.len());
        }
        p
    }
}

/// # Safety
/// `pairs` must be valid for `n` elements when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_build(
    pairs: *mut SiftScopeMemberKeyC,
    n: u64,
    multiset: bool,
) -> *mut SiftScopePairMapC {
    let built = if n > 0 && !pairs.is_null() {
        // SAFETY: `pairs` has `n` writable elements.
        let ps = unsafe { slice::from_raw_parts_mut(pairs, n as usize) };
        build_csr(ps, multiset)
    } else {
        build_csr::<SiftScopeMemberKeyC>(&mut [], multiset)
    };
    // SAFETY: allocates `SiftScopePairMapC` and its huge CSR arrays in `CurrentMemoryContext`.
    unsafe {
        let pm_ptr = palloc(size_of::<SiftScopePairMapC>(), true).cast::<SiftScopePairMapC>();
        let pm = &mut *pm_ptr;
        pm.nkeys = built.scope_keys.len() as u32;
        pm.scope_keys = alloc_huge_copy(&built.scope_keys);
        pm.nmembers = built.member_ids.len() as u32;
        pm.npairs = built.key_ordinals.len() as u64;
        pm.member_ids = alloc_huge_copy(&built.member_ids);
        pm.offsets = alloc_huge_copy(&built.offsets);
        pm.key_ordinals = alloc_huge_copy(&built.key_ordinals);
        pm_ptr
    }
}

/// FFI entrypoint for `sift_spm_probed_subset`.
///
/// # Safety
/// `pm`, `keys` (when `nkeys > 0`), and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_probed_subset(
    pm: *const SiftScopePairMapC,
    keys: *const i64,
    nkeys: u32,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `keys` are valid for their counts.
    let (pmr, key_slice, meta) = unsafe {
        let pmr = &*pm;
        let ks = if nkeys == 0 || keys.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(keys, nkeys as usize)
        };
        (pmr, ks, probe_meta(pmr.probe))
    };
    let mut kept = Vec::new();
    if meta.lazy_keys {
        kept.extend_from_slice(key_slice);
    } else {
        for &k in key_slice {
            let mut ord = -1i32;
            // SAFETY: looks up key ordinal in `pm`.
            crate::try_status!(unsafe { spm_key_ordinal_res(pmr, k, &mut ord, err) });
            if ord >= 0 {
                kept.push(k);
            }
        }
    }
    // SAFETY: allocates subset `SiftScopePairMapC` and copies `kept` keys.
    unsafe {
        let sub_ptr = palloc(size_of::<SiftScopePairMapC>(), true).cast::<SiftScopePairMapC>();
        let sub = &mut *sub_ptr;
        sub.probe = pmr.probe;
        sub.from_btree = true;
        sub.nmembers = pmr.nmembers;
        sub.npairs = pmr.npairs;
        let alloc_n = kept.len().max(1);
        sub.scope_keys = palloc(alloc_n * size_of::<i64>(), false).cast::<i64>();
        if !kept.is_empty() {
            ptr::copy_nonoverlapping(kept.as_ptr(), sub.scope_keys, kept.len());
        }
        sub.nkeys = kept.len() as u32;
        *out = sub_ptr;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn spm_member_at_res(
    pm: &SiftScopePairMapC,
    pos: u32,
    out: &mut SiftScopeMemberSpanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !pm.probe.is_null() {
        // SAFETY: invokes probe callback via `SIFT_HOST_TRY`.
        return unsafe { sift_f2a_probe_member_at(pm.probe, pos, out, err) };
    }
    // SAFETY: `pos < pm.nmembers`.
    let sp = unsafe { csr_view(pm) }.member_at(pos);
    *out = SiftScopeMemberSpanC {
        id: sp.id,
        first: sp.first,
        end: sp.end,
    };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_member_at`.
///
/// # Safety
/// `pm` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_member_at(
    pm: *const SiftScopePairMapC,
    pos: u32,
    out: *mut SiftScopeMemberSpanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `out` are valid.
    unsafe { spm_member_at_res(&*pm, pos, &mut *out, err) }
}

pub(crate) unsafe fn spm_ordinal_at_res(
    pm: &SiftScopePairMapC,
    pos: u64,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !pm.probe.is_null() {
        // SAFETY: invokes probe callback via `SIFT_HOST_TRY`.
        return unsafe { sift_f2a_probe_ordinal_at(pm.probe, pos, out, err) };
    }
    // SAFETY: `pos < pm.npairs`.
    *out = unsafe { *pm.key_ordinals.add(pos as usize) };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_ordinal_at`.
///
/// # Safety
/// `pm` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_ordinal_at(
    pm: *const SiftScopePairMapC,
    pos: u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `out` are valid.
    unsafe { spm_ordinal_at_res(&*pm, pos, &mut *out, err) }
}

pub(crate) unsafe fn spm_member_lower_bound_res(
    pm: &SiftScopePairMapC,
    member: i64,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if pm.probe.is_null() {
        // SAFETY: in-memory CSR arrays are valid for `pm.nmembers`.
        *out = unsafe { csr_view(pm) }.member_lower_bound(member);
        return SiftStatus::Ok;
    }
    // SAFETY: `pm.probe` is non-null.
    if unsafe { probe_meta(pm.probe) }.has_lower_bound {
        // SAFETY: invokes probe callback via `SIFT_HOST_TRY`.
        return unsafe { sift_f2a_probe_lower_bound(pm.probe, member, out, err) };
    }
    let mut lo = 0u32;
    let mut hi = pm.nmembers;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut sp = SiftScopeMemberSpanC::default();
        // SAFETY: reads member span at `mid`.
        crate::try_status!(unsafe { spm_member_at_res(pm, mid, &mut sp, err) });
        if sp.id < member {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    *out = lo;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_member_lower_bound`.
///
/// # Safety
/// `pm` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_member_lower_bound(
    pm: *const SiftScopePairMapC,
    member: i64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `out` are valid.
    unsafe { spm_member_lower_bound_res(&*pm, member, &mut *out, err) }
}

pub(crate) unsafe fn spm_key_of_res(
    pm: &SiftScopePairMapC,
    ord: u32,
    out: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !pm.base.is_null() {
        if ord < pm.base_nkeys {
            // SAFETY: `pm.base` is valid.
            return unsafe { spm_key_of_res(&*pm.base, ord, out, err) };
        }
        // SAFETY: `ord - pm.base_nkeys < pm.nextra_keys`.
        *out = unsafe { *pm.extra_keys.add((ord - pm.base_nkeys) as usize) };
        return SiftStatus::Ok;
    }
    if !pm.scope_keys.is_null() {
        // SAFETY: `ord < pm.nkeys`.
        *out = unsafe { *pm.scope_keys.add(ord as usize) };
        return SiftStatus::Ok;
    }
    // SAFETY: invokes probe `key_at` via `SIFT_HOST_TRY`.
    unsafe { sift_f2a_probe_key_at(pm.probe, ord, out, err) }
}

/// FFI entrypoint for `sift_spm_key_of`.
///
/// # Safety
/// `pm` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_key_of(
    pm: *const SiftScopePairMapC,
    ord: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `out` are valid.
    unsafe { spm_key_of_res(&*pm, ord, &mut *out, err) }
}

pub(crate) unsafe fn spm_key_ordinal_res(
    pm: &SiftScopePairMapC,
    key: i64,
    out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if pm.base.is_null() && !pm.scope_keys.is_null() {
        // SAFETY: `pm.scope_keys` has `pm.nkeys` sorted entries.
        let ks = unsafe { slice::from_raw_parts(pm.scope_keys, pm.nkeys as usize) };
        *out = ks.binary_search(&key).map_or(-1, |i| i as i32);
        return SiftStatus::Ok;
    }
    let mut lo = 0u32;
    let mut hi = pm.nkeys;
    if !pm.base.is_null() {
        let mut ord = -1i32;
        // SAFETY: `pm.base` is valid.
        crate::try_status!(unsafe { spm_key_ordinal_res(&*pm.base, key, &mut ord, err) });
        if ord >= 0 {
            *out = ord;
            return SiftStatus::Ok;
        }
        lo = pm.base_nkeys;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut k = 0i64;
        // SAFETY: reads key at `mid`.
        crate::try_status!(unsafe { spm_key_of_res(pm, mid, &mut k, err) });
        match k.cmp(&key) {
            Ordering::Equal => {
                *out = mid as i32;
                return SiftStatus::Ok;
            }
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    *out = -1;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_key_ordinal`.
///
/// # Safety
/// `pm` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_key_ordinal(
    pm: *const SiftScopePairMapC,
    key: i64,
    out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `out` are valid.
    unsafe { spm_key_ordinal_res(&*pm, key, &mut *out, err) }
}

/// FFI entrypoint for `sift_spm_patched`.
///
/// # Safety
/// `pm`, `members`, `now`, and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_patched(
    pm: *const SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    now: *const SiftScopeMemberKeyC,
    nnow: u32,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `now` are valid for `nnow` entries.
    let (pmr, now_slice) = unsafe {
        let pmr = &*pm;
        let ns = if nnow == 0 || now.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(now, nnow as usize)
        };
        (pmr, ns)
    };
    let mut extra_vec = Vec::new();
    for entry in now_slice {
        let mut ord = -1i32;
        // SAFETY: checks if key exists in base `pm`.
        crate::try_status!(unsafe { spm_key_ordinal_res(pmr, entry.key, &mut ord, err) });
        if ord < 0 {
            extra_vec.push(entry.key);
        }
    }
    sort_dedup_keys(&mut extra_vec);

    let mut member_ids = Vec::new();
    let mut offsets = Vec::new();
    let mut key_ordinals = Vec::with_capacity(now_slice.len());
    for (k, cur) in now_slice.iter().enumerate() {
        if k == 0 || now_slice[k - 1].member != cur.member {
            member_ids.push(cur.member);
            offsets.push(k as u64);
        }
        let mut ord = -1i32;
        // SAFETY: resolves base ordinal via `pmr`, falling back to `extra_vec`.
        crate::try_status!(unsafe { spm_key_ordinal_res(pmr, cur.key, &mut ord, err) });
        let final_ord = if ord >= 0 {
            ord as u32
        } else {
            pmr.nkeys + (extra_vec.binary_search(&cur.key).unwrap_or(0) as u32)
        };
        key_ordinals.push(final_ord);
    }
    offsets.push(now_slice.len() as u64);

    // SAFETY: allocates patched `SiftScopePairMapC` and copies built slices into PG memory.
    unsafe {
        let out_ptr = palloc(size_of::<SiftScopePairMapC>(), true).cast::<SiftScopePairMapC>();
        let om = &mut *out_ptr;
        om.base = pm;
        om.base_nkeys = pmr.nkeys;
        om.extra_keys = palloc(extra_vec.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        if !extra_vec.is_empty() {
            ptr::copy_nonoverlapping(extra_vec.as_ptr(), om.extra_keys, extra_vec.len());
        }
        om.nextra_keys = extra_vec.len() as u32;
        om.nkeys = pmr.nkeys + om.nextra_keys;
        om.tomb_members = palloc((nm.max(1) as usize) * size_of::<i64>(), false).cast::<i64>();
        if nm > 0 && !members.is_null() {
            ptr::copy_nonoverlapping(members, om.tomb_members, nm as usize);
        }
        om.ntomb = nm;
        om.nmembers = member_ids.len() as u32;
        om.npairs = key_ordinals.len() as u64;
        om.member_ids = palloc(member_ids.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        if !member_ids.is_empty() {
            ptr::copy_nonoverlapping(member_ids.as_ptr(), om.member_ids, member_ids.len());
        }
        om.offsets = palloc(offsets.len() * size_of::<u64>(), false).cast::<u64>();
        ptr::copy_nonoverlapping(offsets.as_ptr(), om.offsets, offsets.len());
        om.key_ordinals = palloc(key_ordinals.len().max(1) * size_of::<u32>(), false).cast::<u32>();
        if !key_ordinals.is_empty() {
            ptr::copy_nonoverlapping(key_ordinals.as_ptr(), om.key_ordinals, key_ordinals.len());
        }
        *out = out_ptr;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_free`.
///
/// # Safety
/// `pm` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_spm_free(
    pm: *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if pm.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `pm` is valid; frees probe or CSR arrays in PG `MemoryContext`.
    unsafe {
        let pmr = &mut *pm;
        if !pmr.probe.is_null() {
            let mut st = SiftStatus::Ok;
            if pmr.scope_keys.is_null() {
                st = sift_f2a_probe_close(pmr.probe, err);
            } else {
                pfree(pmr.scope_keys.cast::<c_void>());
            }
            pfree(pm.cast::<c_void>());
            return st;
        }
        pfree(pmr.member_ids.cast::<c_void>());
        pfree(pmr.offsets.cast::<c_void>());
        pfree(pmr.key_ordinals.cast::<c_void>());
        if !pmr.base.is_null() {
            pfree(pmr.tomb_members.cast::<c_void>());
            pfree(pmr.extra_keys.cast::<c_void>());
        } else {
            pfree(pmr.scope_keys.cast::<c_void>());
        }
        pfree(pm.cast::<c_void>());
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn spm_owners_res(
    pm: *const SiftScopePairMapC,
    member: i64,
    out: &mut SiftScopeOwnersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` is valid.
    let pmr = unsafe { &*pm };
    if !pmr.base.is_null() {
        let tomb = if pmr.ntomb == 0 || pmr.tomb_members.is_null() {
            &[][..]
        } else {
            // SAFETY: `pmr.tomb_members` has `pmr.ntomb` sorted i64s.
            unsafe { slice::from_raw_parts(pmr.tomb_members, pmr.ntomb as usize) }
        };
        if tomb.binary_search(&member).is_err() {
            // SAFETY: delegates to base map.
            return unsafe { spm_owners_res(pmr.base, member, out, err) };
        }
    }
    if !pmr.probe.is_null() {
        // SAFETY: increments test lookup counter and queries probe metadata.
        let has_lookup = unsafe {
            sift_f2a_probe_bump_lookups(pmr.probe);
            probe_meta(pmr.probe).has_lookup_member
        };
        if has_lookup {
            let mut first = 0u64;
            let mut end = 0u64;
            let mut found = false;
            // SAFETY: invokes `lookup_member` via `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                sift_f2a_probe_lookup_member(
                    pmr.probe, member, &mut first, &mut end, &mut found, err,
                )
            });
            *out = if found {
                SiftScopeOwnersC {
                    pm,
                    pos: first,
                    end,
                }
            } else {
                crate::f2a_cube_ffi::empty_owners()
            };
            return SiftStatus::Ok;
        }
    }
    let mut at = 0u32;
    // SAFETY: searches member lower bound.
    crate::try_status!(unsafe { spm_member_lower_bound_res(pmr, member, &mut at, err) });
    if at == pmr.nmembers {
        *out = crate::f2a_cube_ffi::empty_owners();
        return SiftStatus::Ok;
    }
    let mut span = SiftScopeMemberSpanC::default();
    // SAFETY: reads member span at `at`.
    crate::try_status!(unsafe { spm_member_at_res(pmr, at, &mut span, err) });
    *out = if span.id == member {
        SiftScopeOwnersC {
            pm,
            pos: span.first,
            end: span.end,
        }
    } else {
        crate::f2a_cube_ffi::empty_owners()
    };
    SiftStatus::Ok
}
