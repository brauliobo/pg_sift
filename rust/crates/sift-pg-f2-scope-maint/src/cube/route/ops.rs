use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::SiftScopeMetaC;
pub(crate) unsafe fn route_ordinal(v: &SiftRouteViewC<'_>, pos: u64) -> Result<u32, sift_host::SiftError> {
    let k = unsafe { get_u32(v.s, pos * 4, 0) }?;
    if k >= v.h.nhome_keys {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope route: a home that is not among the keys"));
    }
    Ok(k)
}
pub(crate) unsafe fn route_key(v: &SiftRouteViewC<'_>, pos: u32) -> Result<i64, sift_host::SiftError> {
    unsafe { get_i64(v.s, v.keys, pos) }
}
pub(crate) unsafe fn ent_route_view_homes_inner(
    v: &SiftRouteViewC<'_>,
    at: u32,
    homes: &mut [i64],
    count_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut span = SiftScopeMemberSpanC::default();
        route_member_inner(v, at, &mut span)?;
        let count = (span.end - span.first) as u32;
        for (i, home) in homes.iter_mut().take(count as usize).enumerate() {
            *home = route_key(v, route_ordinal(v, span.first + i as u64)?)?;
        }
        *count_out = count;
        Ok(())
    }
}
pub(crate) unsafe fn ent_route_lookup_inner(
    section: Section<'_>,
    entity_id: i64,
    homes: &mut [i64],
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = 0;
        let mut v = SiftRouteViewC::default();
        let ok = ent_route_view_open_inner(section, &mut v)?;
        if !ok || v.h.nentities == 0 {
            return Ok(());
        }
        let lo =
            crate::cube::common::lower_bound_u32(v.h.nfences, |mid| Ok(get_i64(v.s, v.fences, mid)? <= entity_id))?;
        if lo == 0 {
            return Ok(());
        }
        let start = (lo - 1) * SIFT_ENT_ROUTE_FENCE;
        let end = v.h.nentities.min(start + SIFT_ENT_ROUTE_FENCE);
        if let Ok(mid) = sift_host::sort::try_binary_search_u64(u64::from(start), u64::from(end), |mid| {
            Ok(get_i64(v.s, v.ids, mid as u32)?.cmp(&entity_id))
        })? {
            return ent_route_view_homes_inner(&v, mid as u32, homes, out);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scope_ent_route(
    m: &SiftScopeMetaC,
    entity_id: i64,
    homes: *mut i64,
    max: u32,
    nhomes: &mut u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        ent_route_lookup_inner(
            m.ent_route.get(),
            entity_id,
            sift_pg_base::guard::opt_slice_mut(homes, max as usize),
            nhomes,
        )
    }?;
    Ok((*nhomes).min(2))
}
pub unsafe fn sift_rs_f2a_scope_member_keys(
    m: &SiftScopeMetaC,
    member: i64,
    keys: *mut i64,
    max: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let keys = sift_pg_base::guard::opt_slice_mut(keys, max as usize);
        if !m.pair_ckpt_v2.is_empty() {
            return crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_lookup(m.pair_ckpt_v2.get(), member, keys, out);
        }
        ent_route_lookup_inner(m.member_keys.get(), member, keys, &mut *out)
    }
}
pub unsafe fn sift_rs_f2a_scope_member_keys_exact(
    m: &SiftScopeMetaC,
    exact_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !m.pair_ckpt_v2.is_empty() {
            return crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_exact(m.pair_ckpt_v2.get(), &mut *exact_out);
        }
        let mut v = SiftRouteViewC::default();
        match ent_route_view_open_inner(m.member_keys.get(), &mut v) {
            Ok(true) => {
                *exact_out = (v.h.flags & SIFT_ENT_ROUTE_EXACT) != 0 || (m.hdr.flags & SIFT_SMETA_MULTISET) == 0;
                Ok(())
            }
            Ok(false) => {
                *exact_out = false;
                Ok(())
            }
            Err(st) => Err(st),
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_ent_route_gen(
    m: &SiftScopeMetaC,
    max_part_gen: &mut u64,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut v = SiftRouteViewC::default();
        match ent_route_view_open_inner(m.ent_route.get(), &mut v) {
            Ok(true) => {
                *max_part_gen = v.h.max_part_gen;
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(st) => Err(st),
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_member_pairmap(
    m: &SiftScopeMetaC,
    out: &mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        if !m.pair_ckpt_v2.is_empty() {
            *out = crate::cube::pair_ckpt::view::sift_rs_f2a_pck2_pairmap(m.pair_ckpt_v2.get())?
                .map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
            return Ok(());
        }
        let mut v = SiftRouteViewC::default();
        match ent_route_view_open_inner(m.member_keys.get(), &mut v) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(e) => return Err(e),
        }
        let (mut npairs, mut nsingle) = (u64::from(v.h.nentities), v.h.nentities);
        let (mut has_multi, mut first_multi) = (false, 0i64);
        if v.h.noverflow > 0 {
            for i in 0..v.h.nentities {
                let mut span = SiftScopeMemberSpanC::default();
                route_member_inner(&v, i, &mut span)?;
                let cnt = span.end - span.first;
                if cnt == 1 {
                    continue;
                }
                npairs += cnt - 1;
                nsingle -= 1;
                if !has_multi {
                    has_multi = true;
                    first_multi = span.id;
                }
            }
        }
        *out = sift_f2a_route_init_probe(
            &v,
            npairs,
            nsingle,
            (v.h.flags & SIFT_ENT_ROUTE_MULT) != 0,
            has_multi,
            first_multi,
        )?
        .as_ptr();
        Ok(())
    }
}
