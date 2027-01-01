use crate::f2::cube::abi::{
    SIFT_SCOPE_UNASSIGNED_KEY, SiftScopeDirtyC, SiftScopeMemberKeyC, SiftScopeMemberSpanC, SiftScopeOwnersC,
    SiftScopePairMapC, probe_of, sift_f2a_probe_close, sift_f2a_probe_key_at, sift_f2a_probe_lookup_member,
    sift_f2a_probe_lower_bound, sift_f2a_probe_member_at, sift_f2a_probe_ordinal_at, sift_f2a_probe_range_hits,
};
use crate::f2::cube::{palloc, palloc_huge, pfree};
use core::mem::size_of;
use core::ptr;
use sift_f2_cube::pairmap::{CsrPairMapView, build_csr, sort_dedup_keys};
pub(crate) mod diff;
pub(crate) use diff::{
    sift_rs_f2a_spm_diff, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners, sift_rs_f2a_spm_owns_key,
    sift_rs_f2a_spm_primary_key, sift_rs_f2a_spm_range_hits, sift_spm_cluster_auto, sift_spm_first_multi,
    sift_spm_has_repeat, spm_next_res,
};
pub(super) fn csr_view<'a>(pm: &'a SiftScopePairMapC) -> CsrPairMapView<'a> {
    unsafe {
        let scope_keys = if pm.nkeys == 0 || pm.scope_keys.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(pm.scope_keys, pm.nkeys as usize)
        };
        let member_ids = if pm.nmembers == 0 || pm.member_ids.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(pm.member_ids, pm.nmembers as usize)
        };
        let offsets = if pm.offsets.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(pm.offsets, (pm.nmembers as usize) + 1)
        };
        let key_ordinals = if pm.npairs == 0 || pm.key_ordinals.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(pm.key_ordinals, pm.npairs as usize)
        };
        CsrPairMapView { scope_keys, member_ids, offsets, key_ordinals }
    }
}
pub(super) unsafe fn spm_iter_next_key(
    pmr: &SiftScopePairMapC,
    it: &mut SiftScopeOwnersC,
) -> Result<Option<i64>, sift_host::SiftError> {
    let (mut ord, mut more) = (0u32, false);
    unsafe {
        diff::spm_next_res(it, &mut ord, &mut more)?;
        if !more {
            return Ok(None);
        }
        let mut kv = 0i64;
        spm_key_of_res(pmr, ord, &mut kv)?;
        Ok(Some(kv))
    }
}
pub(crate) unsafe fn for_each_owner_key(
    pm: &SiftScopePairMapC,
    member: i64,
    mut on_key: impl FnMut(i64) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut it = crate::f2::cube::empty_owners();
        spm_owners_res(pm, member, &mut it)?;
        let pmr = &*pm;
        while let Some(kv) = spm_iter_next_key(pmr, &mut it)? {
            on_key(kv)?;
        }
        Ok(())
    }
}
fn alloc_huge_copy<T: Copy>(src: &[T]) -> *mut T {
    let count = src.len().max(1);
    unsafe {
        let p = palloc_huge(count * size_of::<T>(), false).cast::<T>();
        sift_pg_base::guard::write_slice(p, src.as_ref());
        p
    }
}
pub(crate) unsafe fn sift_spm_build(pairs: *mut SiftScopeMemberKeyC, n: u64, multiset: bool) -> *mut SiftScopePairMapC {
    unsafe {
        let rows = sift_pg_base::guard::opt_slice_mut(pairs, n as usize);
        build_pairs(rows, multiset).as_ptr()
    }
}
fn build_pairs(rows: &mut [SiftScopeMemberKeyC], multiset: bool) -> core::ptr::NonNull<SiftScopePairMapC> {
    let built = build_csr(rows, multiset);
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
        core::ptr::NonNull::from(pm)
    }
}
pub unsafe fn sift_rs_f2a_spm_probed_subset(
    pmr: &SiftScopePairMapC,
    key_slice: &[i64],
) -> Result<core::ptr::NonNull<SiftScopePairMapC>, sift_host::SiftError> {
    unsafe {
        let mut kept = Vec::new();
        if probe_of(pmr).is_some_and(|pr| pr.lazy_keys) {
            kept.extend_from_slice(key_slice);
        } else {
            for &k in key_slice {
                let mut ord = -1i32;
                spm_key_ordinal_res(pmr, k, &mut ord)?;
                if ord >= 0 {
                    kept.push(k);
                }
            }
        }
        let sub = &mut *sift_pg_base::pg::alloc_typed::<SiftScopePairMapC>(1, true)?;
        sub.probe = pmr.probe;
        sub.from_btree = true;
        sub.nmembers = pmr.nmembers;
        sub.npairs = pmr.npairs;
        let alloc_n = kept.len().max(1);
        sub.scope_keys = sift_pg_base::pg::alloc_typed::<i64>(alloc_n, false)?;
        sift_pg_base::guard::write_slice(sub.scope_keys, kept.as_ref());
        sub.nkeys = kept.len() as u32;
        Ok(core::ptr::NonNull::from(sub))
    }
}
pub(crate) unsafe fn spm_member_at_res(
    pm: &SiftScopePairMapC,
    pos: u32,
    out: &mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    if let Some(pr) = probe_of(pm) {
        return unsafe { sift_f2a_probe_member_at(pr, pos, out) };
    }
    let sp = csr_view(pm).member_at(pos);
    *out = SiftScopeMemberSpanC { id: sp.id, first: sp.first, end: sp.end };
    Ok(())
}
pub unsafe fn sift_rs_f2a_spm_member_at(
    pm: &SiftScopePairMapC,
    pos: u32,
    out: &mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_member_at_res(pm, pos, out) }
}
pub(crate) unsafe fn spm_ordinal_at_res(
    pm: &SiftScopePairMapC,
    pos: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if let Some(pr) = probe_of(pm) {
            return sift_f2a_probe_ordinal_at(pr, pos, out);
        }
        *out = sift_pg_base::guard::opt_slice(pm.key_ordinals, pm.npairs as usize)[pos as usize];
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_spm_ordinal_at(
    pm: &SiftScopePairMapC,
    pos: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_ordinal_at_res(pm, pos, &mut *out) }
}
pub(crate) unsafe fn spm_member_lower_bound_res(
    pm: &SiftScopePairMapC,
    member: i64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(pr) = probe_of(pm) else {
            *out = csr_view(pm).member_lower_bound(member);
            return Ok(());
        };
        if pr.lower_bound.is_some() {
            return sift_f2a_probe_lower_bound(pr, member, out);
        }
        *out = crate::cube::common::lower_bound_u32(pm.nmembers, |mid| {
            let mut sp = SiftScopeMemberSpanC::default();
            spm_member_at_res(pm, mid, &mut sp)?;
            Ok(sp.id < member)
        })?;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_spm_member_lower_bound(
    pm: &SiftScopePairMapC,
    member: i64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_member_lower_bound_res(pm, member, &mut *out) }
}
pub(crate) unsafe fn spm_key_of_res(
    pm: &SiftScopePairMapC,
    ord: u32,
    out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !pm.base.is_null() {
            if ord < pm.base_nkeys {
                return spm_key_of_res(&*pm.base, ord, out);
            }
            *out =
                sift_pg_base::guard::opt_slice(pm.extra_keys, pm.nextra_keys as usize)[(ord - pm.base_nkeys) as usize];
            return Ok(());
        }
        if !pm.scope_keys.is_null() {
            *out = sift_pg_base::guard::opt_slice(pm.scope_keys, pm.nkeys as usize)[ord as usize];
            return Ok(());
        }
        let pr = probe_of(pm)
            .ok_or_else(|| crate::err_of(sift_abi::SiftStatus::ErrInvariant, "scope pair map: no keys and no probe"))?;
        sift_f2a_probe_key_at(pr, ord, out)
    }
}
pub unsafe fn sift_rs_f2a_spm_key_of(
    pm: &SiftScopePairMapC,
    ord: u32,
    out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_key_of_res(&*pm, ord, &mut *out) }
}
pub(crate) unsafe fn spm_key_ordinal_res(
    pm: &SiftScopePairMapC,
    key: i64,
    out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if pm.base.is_null() && !pm.scope_keys.is_null() {
            let ks = sift_pg_base::guard::opt_slice(pm.scope_keys, pm.nkeys as usize);
            *out = ks.binary_search(&key).map_or(-1, |i| i as i32);
            return Ok(());
        }
        let start = if !pm.base.is_null() {
            let mut ord = -1i32;
            spm_key_ordinal_res(&*pm.base, key, &mut ord)?;
            if ord >= 0 {
                *out = ord;
                return Ok(());
            }
            pm.base_nkeys
        } else {
            0
        };
        *out = match sift_host::sort::try_binary_search_u64(u64::from(start), u64::from(pm.nkeys), |mid| {
            let mut k = 0i64;
            spm_key_of_res(pm, mid as u32, &mut k)?;
            Ok(k.cmp(&key))
        })? {
            Ok(mid) => mid as i32,
            Err(_) => -1,
        };
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_spm_key_ordinal(
    pm: &SiftScopePairMapC,
    key: i64,
    out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_key_ordinal_res(pm, key, &mut *out) }
}
pub unsafe fn sift_rs_f2a_spm_patched(
    pm: &SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    now: *const SiftScopeMemberKeyC,
    nnow: u32,
    out: &mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pmr, now_slice) = {
            let pmr = &*pm;
            let ns =
                if nnow == 0 || now.is_null() { &[][..] } else { sift_pg_base::guard::opt_slice(now, nnow as usize) };
            (pmr, ns)
        };
        let mut extra_vec = Vec::new();
        for entry in now_slice {
            let mut ord = -1i32;
            spm_key_ordinal_res(pmr, entry.key, &mut ord)?;
            if ord < 0 {
                extra_vec.push(entry.key);
            }
        }
        sort_dedup_keys(&mut extra_vec);
        let (mut member_ids, mut offsets) = (Vec::new(), Vec::new());
        let mut key_ordinals = Vec::with_capacity(now_slice.len());
        for (k, cur) in now_slice.iter().enumerate() {
            if k == 0 || now_slice[k - 1].member != cur.member {
                member_ids.push(cur.member);
                offsets.push(k as u64);
            }
            let mut ord = -1i32;
            spm_key_ordinal_res(pmr, cur.key, &mut ord)?;
            let final_ord =
                if ord >= 0 { ord as u32 } else { pmr.nkeys + (extra_vec.binary_search(&cur.key).unwrap_or(0) as u32) };
            key_ordinals.push(final_ord);
        }
        offsets.push(now_slice.len() as u64);
        let out_ptr = palloc(size_of::<SiftScopePairMapC>(), true).cast::<SiftScopePairMapC>();
        let om = &mut *out_ptr;
        om.base = pm;
        om.base_nkeys = pmr.nkeys;
        om.extra_keys = palloc(extra_vec.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        sift_pg_base::guard::write_slice(om.extra_keys, extra_vec.as_ref());
        om.nextra_keys = extra_vec.len() as u32;
        om.nkeys = pmr.nkeys + om.nextra_keys;
        om.tomb_members = palloc((nm.max(1) as usize) * size_of::<i64>(), false).cast::<i64>();
        if nm > 0 && !members.is_null() {
            sift_pg_base::guard::copy_opt(members, om.tomb_members, nm as usize);
        }
        om.ntomb = nm;
        om.nmembers = member_ids.len() as u32;
        om.npairs = key_ordinals.len() as u64;
        om.member_ids = palloc(member_ids.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        sift_pg_base::guard::write_slice(om.member_ids, member_ids.as_ref());
        om.offsets = palloc(offsets.len() * size_of::<u64>(), false).cast::<u64>();
        sift_pg_base::guard::write_slice(om.offsets, offsets.as_ref());
        om.key_ordinals = palloc(key_ordinals.len().max(1) * size_of::<u32>(), false).cast::<u32>();
        sift_pg_base::guard::write_slice(om.key_ordinals, key_ordinals.as_ref());
        *out = out_ptr;
        Ok(())
    }
}
unsafe fn free_csr(pm: &SiftScopePairMapC) {
    unsafe {
        pfree(pm.member_ids);
        pfree(pm.offsets);
        pfree(pm.key_ordinals);
    }
}
pub unsafe fn sift_rs_f2a_spm_free(pm: *mut SiftScopePairMapC) -> Result<(), sift_host::SiftError> {
    if pm.is_null() {
        return Ok(());
    }
    unsafe {
        let pmr = &mut *pm;
        if let Some(pr) = probe_of(pmr) {
            let mut st: Result<(), sift_host::SiftError> = Ok(());
            if pmr.scope_keys.is_null() {
                st = sift_f2a_probe_close(pr);
            } else {
                pfree(pmr.scope_keys);
            }
            pfree(pm);
            return st;
        }
        free_csr(pmr);
        if !pmr.base.is_null() {
            pfree(pmr.tomb_members);
            pfree(pmr.extra_keys);
        } else {
            pfree(pmr.scope_keys);
        }
        pfree(pm);
    }
    Ok(())
}
pub(crate) unsafe fn spm_owners_res(
    pm: &SiftScopePairMapC,
    member: i64,
    out: &mut SiftScopeOwnersC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !pm.base.is_null() {
            let tomb = if pm.ntomb == 0 || pm.tomb_members.is_null() {
                &[][..]
            } else {
                sift_pg_base::guard::opt_slice(pm.tomb_members, pm.ntomb as usize)
            };
            if tomb.binary_search(&member).is_err() {
                return spm_owners_res(&*pm.base, member, out);
            }
        }
        if let Some(pr) = probe_of(pm) {
            #[cfg(feature = "testing")]
            if !pr.quiet {
                pr.lookups.set(pr.lookups.get() + 1);
            }
            if pr.lookup_member.is_some() {
                let (mut first, mut end, mut found) = (0u64, 0u64, false);
                sift_f2a_probe_lookup_member(pr, member, &mut first, &mut end, &mut found)?;
                *out = if found { SiftScopeOwnersC { pm, pos: first, end } } else { crate::f2::cube::empty_owners() };
                return Ok(());
            }
        }
        let mut at = 0u32;
        spm_member_lower_bound_res(pm, member, &mut at)?;
        if at == pm.nmembers {
            *out = crate::f2::cube::empty_owners();
            return Ok(());
        }
        let mut span = SiftScopeMemberSpanC::default();
        spm_member_at_res(pm, at, &mut span)?;
        *out = if span.id == member {
            SiftScopeOwnersC { pm, pos: span.first, end: span.end }
        } else {
            crate::f2::cube::empty_owners()
        };
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct PairSubset<'a>(
    core::ptr::NonNull<SiftScopePairMapC>,
    core::marker::PhantomData<&'a SiftScopePairMapC>,
);
impl core::ops::Deref for PairSubset<'_> {
    type Target = SiftScopePairMapC;
    fn deref(&self) -> &Self::Target {
        unsafe { self.0.as_ref() }
    }
}
impl Drop for PairSubset<'_> {
    fn drop(&mut self) {
        unsafe {
            let map = self.0.as_ref();
            if map.probe.is_null() {
                free_csr(map);
            }
            pfree(map.scope_keys);
            pfree(self.0.as_ptr());
        }
    }
}
impl<'a> PairSubset<'a> {
    pub(crate) unsafe fn select(
        pm: &'a SiftScopePairMapC,
        keys: &[i64],
        multiset: bool,
    ) -> Result<Self, sift_host::SiftError> {
        unsafe {
            let map = if pm.probe.is_null() {
                let view = csr_view(pm);
                let mut rest = keys;
                let asked: Vec<_> = view
                    .scope_keys
                    .iter()
                    .map(|key| {
                        while rest.first().is_some_and(|k| k < key) {
                            rest = &rest[1..];
                        }
                        rest.first() == Some(key)
                    })
                    .collect();
                let mut pairs = Vec::new();
                for (&member, span) in view.member_ids.iter().zip(view.offsets.windows(2)) {
                    for &ord in &view.key_ordinals[span[0] as usize..span[1] as usize] {
                        if asked[ord as usize] {
                            pairs.push(SiftScopeMemberKeyC { member, key: view.scope_keys[ord as usize] });
                        }
                    }
                }
                build_pairs(&mut pairs, multiset)
            } else {
                sift_rs_f2a_spm_probed_subset(pm, keys)?
            };
            Ok(Self(map, core::marker::PhantomData))
        }
    }
}
