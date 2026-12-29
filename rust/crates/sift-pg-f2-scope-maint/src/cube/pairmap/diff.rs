use super::*;
use sift_f2_cube::pairmap::{
    MemberSpan, PairMapSource, cluster_auto_flags, diff_pair_maps, group_pairs_by_key,
};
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
        crate::check_status(unsafe {
            crate::status_of(self.err, spm_member_at_res(self.pm, pos, &mut sp))
        })?;
        Ok(MemberSpan {
            id: sp.id,
            first: sp.first,
            end: sp.end,
        })
    }
    fn raw_key_at(&self, pos: u64) -> Result<i64, SiftStatus> {
        let mut ord = 0u32;
        let mut out = 0i64;
        unsafe {
            crate::check_status(crate::status_of(
                self.err,
                spm_ordinal_at_res(self.pm, pos, &mut ord),
            ))?;
            crate::check_status(
                if !self.pm.probe.is_null() && probe_meta(self.pm.probe).lazy_keys {
                    crate::status_of(
                        self.err,
                        sift_f2a_probe_key_at(self.pm.probe, ord, &mut out),
                    )
                } else {
                    crate::status_of(self.err, spm_key_of_res(self.pm, ord, &mut out))
                },
            )?;
        }
        Ok(out)
    }
}
pub unsafe fn sift_rs_f2a_spm_owners(
    pm: *const SiftScopePairMapC,
    member: i64,
    out: &mut SiftScopeOwnersC,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_owners_res(pm, member, &mut *out) }
}
pub(crate) unsafe fn spm_next_res(
    it: &mut SiftScopeOwnersC,
    ord: &mut u32,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if it.pm.is_null() {
            *has_out = false;
            return Ok(());
        }
        let pm = &*it.pm;
        while it.pos < it.end {
            let pos = it.pos;
            it.pos += 1;
            spm_ordinal_at_res(pm, pos, ord)?;
            if pm.probe.is_null() || pm.scope_keys.is_null() {
                *has_out = true;
                return Ok(());
            }
            let mut raw_k = 0i64;
            sift_f2a_probe_key_at(pm.probe, *ord, &mut raw_k)?;
            let mut sub = -1i32;
            spm_key_ordinal_res(pm, raw_k, &mut sub)?;
            if sub >= 0 {
                *ord = sub as u32;
                *has_out = true;
                return Ok(());
            }
        }
        *has_out = false;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_spm_next(
    it: &mut SiftScopeOwnersC,
    ord: &mut u32,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_next_res(&mut *it, &mut *ord, &mut *has_out) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub unsafe fn sift_rs_f2a_spm_find(
    pm: *mut SiftScopePairMapC,
    member: i64,
    lo: &mut u64,
    hi: &mut u64,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut it = crate::f2::cube::empty_owners();
        unsafe {
            crate::try_status!(crate::status_of(err, spm_owners_res(pm, member, &mut it)));
            *lo = it.pos;
            *hi = it.end;
            *found_out = it.pos != it.end;
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_spm_owns_key(
    pm: *const SiftScopePairMapC,
    member: i64,
    key: i64,
    owns_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut it = crate::f2::cube::empty_owners();
        unsafe {
            crate::try_status!(crate::status_of(err, spm_owners_res(pm, member, &mut it)));
            let pmr = &*pm;
            while it.end.saturating_sub(it.pos) > 8 {
                let mid = it.pos + (it.end - it.pos) / 2;
                let (it_pm, mut raw) = (&*it.pm, 0u32);
                crate::try_status!(crate::status_of(
                    err,
                    spm_ordinal_at_res(it_pm, mid, &mut raw)
                ));
                let mut k = 0i64;
                crate::try_status!(if !it_pm.probe.is_null() {
                    crate::status_of(err, sift_f2a_probe_key_at(it_pm.probe, raw, &mut k))
                } else {
                    crate::status_of(err, spm_key_of_res(pmr, raw, &mut k))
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
    })
}
pub unsafe fn sift_rs_f2a_spm_range_hits(
    pm: *const SiftScopePairMapC,
    lo: i64,
    hi: i64,
    hit_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        unsafe {
            let pmr = &*pm;
            if pmr.probe.is_null() {
                *hit_out = csr_view(pmr).range_hits(lo, hi);
                return SiftStatus::Ok;
            }
            if probe_meta(pmr.probe).has_range_hits {
                return crate::status_of(
                    err,
                    sift_f2a_probe_range_hits(pmr.probe, lo, hi, hit_out),
                );
            }
            let mut at = 0u32;
            crate::try_status!(crate::status_of(
                err,
                spm_member_lower_bound_res(pmr, lo, &mut at)
            ));
            if at < pmr.nmembers {
                let mut sp = SiftScopeMemberSpanC::default();
                crate::try_status!(crate::status_of(err, spm_member_at_res(pmr, at, &mut sp)));
                *hit_out = sp.id <= hi;
            } else {
                *hit_out = false;
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_spm_first_multi(pm: *const SiftScopePairMapC, member: &mut i64) -> bool {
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
pub unsafe fn sift_rs_f2a_spm_primary_key(
    pm: *mut SiftScopePairMapC,
    member: i64,
    multi: *mut bool,
    key_out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut it = crate::f2::cube::empty_owners();
        unsafe {
            crate::try_status!(crate::status_of(err, spm_owners_res(pm, member, &mut it)));
            let (mut first, mut found) = (0u32, false);
            crate::try_status!(crate::status_of(
                err,
                spm_next_res(&mut it, &mut first, &mut found)
            ));
            if !multi.is_null() {
                let (mut second, mut has_second) = (0u32, false);
                if found {
                    crate::try_status!(crate::status_of(
                        err,
                        spm_next_res(&mut it, &mut second, &mut has_second)
                    ));
                }
                *multi = found && has_second;
            }
            if found {
                crate::status_of(err, spm_key_of_res(&*pm, first, &mut *key_out))
            } else {
                *key_out = SIFT_SCOPE_UNASSIGNED_KEY;
                SiftStatus::Ok
            }
        }
    })
}
pub(crate) unsafe fn sift_spm_single_pct(pmr: &SiftScopePairMapC) -> u32 {
    unsafe {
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
pub unsafe fn sift_spm_has_repeat(pm: *const SiftScopePairMapC) -> bool {
    unsafe {
        let pmr = &*pm;
        if !pmr.probe.is_null() {
            return probe_meta(pmr.probe).repeat;
        }
        csr_view(pmr).has_repeat()
    }
}
pub(crate) unsafe fn sift_spm_cluster_auto(pm: *const SiftScopePairMapC) -> u32 {
    unsafe {
        let pmr = &*pm;
        let pct = sift_spm_single_pct(&*pm);
        let rep = sift_spm_has_repeat(pm);
        let mut member = 0i64;
        let has_multi = sift_spm_first_multi(pm, &mut member);
        cluster_auto_flags(pmr.nmembers, pct, rep, has_multi)
    }
}
unsafe fn diff_ffi_pairmaps(
    a: &SiftScopePairMapC,
    b: &SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> Result<Vec<sift_f2_cube::pairmap::MemberKeyPair>, SiftStatus> {
    let (sa, sb) = (FfiPairMapSrc { pm: a, err }, FfiPairMapSrc { pm: b, err });
    diff_pair_maps(&sa, &sb)
}
pub unsafe fn sift_rs_f2a_spm_diff(
    a: &SiftScopePairMapC,
    b: *const SiftScopePairMapC,
    dirty_out: &mut *mut SiftScopeDirtyC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let pairs = sift_pg_base::try_status!(value, diff_ffi_pairmaps(a, &*b, err));
        let groups = group_pairs_by_key(&pairs);
        {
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
    })
}
