use sift_f2_cube::pairmap::{
    MemberSpan, PairMapSource, cluster_auto_flags, cluster_flags_from_multi, diff_pair_maps,
    group_pairs_by_key, unique_keys_from_sorted_pairs,
};

use super::*;

struct FfiPairMapSrc<'a> {
    pm: &'a SiftScopePairMapC,
    err: *mut SiftErrBuf,
}

impl PairMapSource for FfiPairMapSrc<'_> {
    type Error = SiftStatus;

    #[inline]
    fn nmembers(&self) -> u32 {
        self.pm.nmembers
    }

    fn member_at(&self, pos: u32) -> Result<MemberSpan, SiftStatus> {
        let mut sp = SiftScopeMemberSpanC::default();
        // SAFETY: `self.pm` and `self.err` are valid for the duration of diffing.
        let st = unsafe { spm_member_at_res(self.pm, pos, &mut sp, self.err) };
        if !st.is_ok() {
            return Err(st);
        }
        Ok(MemberSpan {
            id: sp.id,
            first: sp.first,
            end: sp.end,
        })
    }

    fn raw_key_at(&self, pos: u64) -> Result<i64, SiftStatus> {
        let mut ord = 0u32;
        let mut out = 0i64;
        // SAFETY: reads ordinal and resolves key for `self.pm`.
        unsafe {
            let st = spm_ordinal_at_res(self.pm, pos, &mut ord, self.err);
            if !st.is_ok() {
                return Err(st);
            }
            let st = if !self.pm.probe.is_null() && probe_meta(self.pm.probe).lazy_keys {
                sift_f2a_probe_key_at(self.pm.probe, ord, &mut out, self.err)
            } else {
                spm_key_of_res(self.pm, ord, &mut out, self.err)
            };
            if !st.is_ok() {
                return Err(st);
            }
        }
        Ok(out)
    }
}

/// FFI entrypoint for `sift_spm_owners`.
///
/// # Safety
/// `pm` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_owners(
    pm: *const SiftScopePairMapC,
    member: i64,
    out: *mut SiftScopeOwnersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `out` are valid.
    unsafe { spm_owners_res(pm, member, &mut *out, err) }
}

pub(crate) unsafe fn spm_next_res(
    it: &mut SiftScopeOwnersC,
    ord: &mut u32,
    has_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if it.pm.is_null() {
        *has_out = false;
        return SiftStatus::Ok;
    }
    // SAFETY: `it.pm` is valid.
    let pm = unsafe { &*it.pm };
    while it.pos < it.end {
        let pos = it.pos;
        it.pos += 1;
        // SAFETY: reads ordinal at `pos` and maps subset key if probe-backed.
        unsafe {
            crate::try_status!(spm_ordinal_at_res(pm, pos, ord, err));
            if pm.probe.is_null() || pm.scope_keys.is_null() {
                *has_out = true;
                return SiftStatus::Ok;
            }
            let mut raw_k = 0i64;
            crate::try_status!(sift_f2a_probe_key_at(pm.probe, *ord, &mut raw_k, err));
            let mut sub = -1i32;
            crate::try_status!(spm_key_ordinal_res(pm, raw_k, &mut sub, err));
            if sub >= 0 {
                *ord = sub as u32;
                *has_out = true;
                return SiftStatus::Ok;
            }
        }
    }
    *has_out = false;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_next`.
///
/// # Safety
/// `it`, `ord`, and `has_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_next(
    it: *mut SiftScopeOwnersC,
    ord: *mut u32,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    unsafe { spm_next_res(&mut *it, &mut *ord, &mut *has_out, err) }
}

/// FFI entrypoint for `sift_spm_find`.
///
/// # Safety
/// `pm`, `lo`, `hi`, and `found_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_find(
    pm: *mut SiftScopePairMapC,
    member: i64,
    lo: *mut u64,
    hi: *mut u64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it = crate::f2a_cube_ffi::empty_owners();
    // SAFETY: looks up member owners and writes results to caller outputs.
    unsafe {
        crate::try_status!(spm_owners_res(pm, member, &mut it, err));
        *lo = it.pos;
        *hi = it.end;
        *found_out = it.pos != it.end;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_owns_key`.
///
/// # Safety
/// `pm` and `owns_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_owns_key(
    pm: *const SiftScopePairMapC,
    member: i64,
    key: i64,
    owns_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it = crate::f2a_cube_ffi::empty_owners();
    // SAFETY: looks up member owners and probes sorted range.
    unsafe {
        crate::try_status!(spm_owners_res(pm, member, &mut it, err));
        let pmr = &*pm;
        while it.end.saturating_sub(it.pos) > 8 {
            let mid = it.pos + (it.end - it.pos) / 2;
            let it_pm = &*it.pm;
            let mut raw = 0u32;
            crate::try_status!(spm_ordinal_at_res(it_pm, mid, &mut raw, err));
            let mut k = 0i64;
            crate::try_status!(if !it_pm.probe.is_null() {
                sift_f2a_probe_key_at(it_pm.probe, raw, &mut k, err)
            } else {
                spm_key_of_res(pmr, raw, &mut k, err)
            });
            if k < key {
                it.pos = mid + 1;
            } else {
                it.end = mid + 1;
            }
        }
        loop {
            match spm_iter_next_key(pmr, &mut it, err) {
                Ok(Some(v)) if v == key => {
                    *owns_out = true;
                    return SiftStatus::Ok;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(st) => return st,
            }
        }
        *owns_out = false;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_range_hits`.
///
/// # Safety
/// `pm` and `hit_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_range_hits(
    pm: *const SiftScopePairMapC,
    lo: i64,
    hi: i64,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` and `hit_out` are valid.
    unsafe {
        let pmr = &*pm;
        if pmr.probe.is_null() {
            *hit_out = csr_view(pmr).range_hits(lo, hi);
            return SiftStatus::Ok;
        }
        if probe_meta(pmr.probe).has_range_hits {
            return sift_f2a_probe_range_hits(pmr.probe, lo, hi, hit_out, err);
        }
        let mut at = 0u32;
        crate::try_status!(spm_member_lower_bound_res(pmr, lo, &mut at, err));
        if at < pmr.nmembers {
            let mut sp = SiftScopeMemberSpanC::default();
            crate::try_status!(spm_member_at_res(pmr, at, &mut sp, err));
            *hit_out = sp.id <= hi;
        } else {
            *hit_out = false;
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `pm` and `member` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_first_multi(
    pm: *const SiftScopePairMapC,
    member: *mut i64,
) -> bool {
    // SAFETY: `pm` and `member` are valid.
    unsafe {
        let pmr = &*pm;
        if !pmr.probe.is_null() {
            let meta = probe_meta(pmr.probe);
            *member = meta.first_multi;
            return meta.has_multi;
        }
        if let Some(id) = csr_view(pmr).first_multi() {
            *member = id;
            return true;
        }
    }
    false
}

/// FFI entrypoint for `sift_spm_primary_key`.
///
/// # Safety
/// `pm` and `key_out` must be valid; `multi` may be null.
pub unsafe extern "C" fn sift_rs_f2a_spm_primary_key(
    pm: *mut SiftScopePairMapC,
    member: i64,
    multi: *mut bool,
    key_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it = crate::f2a_cube_ffi::empty_owners();
    // SAFETY: looks up member owners and reads first/second key.
    unsafe {
        crate::try_status!(spm_owners_res(pm, member, &mut it, err));
        let mut first = 0u32;
        let mut found = false;
        crate::try_status!(spm_next_res(&mut it, &mut first, &mut found, err));
        if !multi.is_null() {
            let mut second = 0u32;
            let mut has_second = false;
            if found {
                crate::try_status!(spm_next_res(&mut it, &mut second, &mut has_second, err));
            }
            *multi = found && has_second;
        }
        if found {
            spm_key_of_res(&*pm, first, &mut *key_out, err)
        } else {
            *key_out = SIFT_SCOPE_UNASSIGNED_KEY;
            SiftStatus::Ok
        }
    }
}

/// # Safety
/// `pm` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_single_pct(pm: *const SiftScopePairMapC) -> u32 {
    // SAFETY: `pm` is valid.
    unsafe {
        let pmr = &*pm;
        if !pmr.probe.is_null() {
            let single = u64::from(probe_meta(pmr.probe).nsingle);
            return if pmr.nmembers == 0 {
                100
            } else {
                (single * 100 / u64::from(pmr.nmembers)) as u32
            };
        }
        csr_view(pmr).single_pct()
    }
}

/// # Safety
/// `pm` must be valid.
pub unsafe extern "C" fn sift_spm_cluster_flags(pm: *const SiftScopePairMapC) -> u32 {
    let mut member = 0i64;
    // SAFETY: `pm` is valid.
    cluster_flags_from_multi(unsafe { sift_spm_first_multi(pm, &mut member) })
}

/// # Safety
/// `pm` must be valid.
pub unsafe extern "C" fn sift_spm_has_repeat(pm: *const SiftScopePairMapC) -> bool {
    // SAFETY: `pm` is valid.
    unsafe {
        let pmr = &*pm;
        if !pmr.probe.is_null() {
            return probe_meta(pmr.probe).repeat;
        }
        csr_view(pmr).has_repeat()
    }
}

/// # Safety
/// `pm` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_cluster_auto(pm: *const SiftScopePairMapC) -> u32 {
    // SAFETY: `pm` is valid.
    unsafe {
        let pmr = &*pm;
        let pct = sift_spm_single_pct(pm);
        let rep = sift_spm_has_repeat(pm);
        let mut member = 0i64;
        let has_multi = sift_spm_first_multi(pm, &mut member);
        cluster_auto_flags(pmr.nmembers, pct, rep, has_multi)
    }
}

unsafe fn diff_ffi_pairmaps(
    a: *const SiftScopePairMapC,
    b: *const SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> Result<Vec<sift_f2_cube::pairmap::MemberKeyPair>, SiftStatus> {
    // SAFETY: `a` and `b` are valid.
    let (sa, sb) = unsafe {
        (
            FfiPairMapSrc { pm: &*a, err },
            FfiPairMapSrc { pm: &*b, err },
        )
    };
    diff_pair_maps(&sa, &sb)
}

/// FFI entrypoint for `sift_spm_diff_keys`.
///
/// # Safety
/// `a`, `b`, `keys_out`, and `n_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_diff_keys(
    a: *const SiftScopePairMapC,
    b: *const SiftScopePairMapC,
    keys_out: *mut *mut i64,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` and `b` are valid.
    let pairs = match unsafe { diff_ffi_pairmaps(a, b, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let uniq = unique_keys_from_sorted_pairs(&pairs);
    // SAFETY: allocates keys array in `CurrentMemoryContext` and copies results.
    unsafe {
        let keys = palloc(uniq.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        if !uniq.is_empty() {
            ptr::copy_nonoverlapping(uniq.as_ptr(), keys, uniq.len());
        }
        *keys_out = keys;
        *n_out = uniq.len() as u32;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_spm_diff`.
///
/// # Safety
/// `a`, `b`, `dirty_out`, and `n_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_spm_diff(
    a: *const SiftScopePairMapC,
    b: *const SiftScopePairMapC,
    dirty_out: *mut *mut SiftScopeDirtyC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` and `b` are valid.
    let pairs = match unsafe { diff_ffi_pairmaps(a, b, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let groups = group_pairs_by_key(&pairs);
    // SAFETY: allocates members and dirty arrays in `CurrentMemoryContext` and fills them.
    unsafe {
        let members = palloc(pairs.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        let dirty = palloc(groups.len().max(1) * size_of::<SiftScopeDirtyC>(), false)
            .cast::<SiftScopeDirtyC>();
        let mem_sl = slice::from_raw_parts_mut(members, pairs.len());
        for (dst, p) in mem_sl.iter_mut().zip(pairs.iter()) {
            *dst = p.member;
        }
        let dirty_sl = slice::from_raw_parts_mut(dirty, groups.len());
        for (dst, &(key, start, count)) in dirty_sl.iter_mut().zip(groups.iter()) {
            *dst = SiftScopeDirtyC {
                key,
                members: members.add(start),
                nmembers: count,
                held: ptr::null(),
                nheld: 0,
                rows_only: false,
            };
        }
        *dirty_out = dirty;
        *n_out = groups.len() as u32;
    }
    SiftStatus::Ok
}
