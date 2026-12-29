use super::*;
pub unsafe fn sift_rs_f2a_route_member(
    arg: *mut SiftRouteViewC,
    at: u32,
    out: &mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    unsafe { route_member_inner(&*(arg), at, out) }
}
pub unsafe fn sift_rs_f2a_route_ordinal(
    arg: *mut SiftRouteViewC,
    pos: u64,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let v = &*(arg);
        let k = sift_pg_base::try_status!(value, get_u32(v.s, pos * 4, 0, err));
        if k >= v.h.nhome_keys {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope route: a home that is not among the keys",
            );
        }
        *out = k;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_route_key(
    arg: *mut SiftRouteViewC,
    pos: u32,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let v = &*(arg);
        match get_i64(v.s, v.keys, pos, err) {
            Ok(val) => {
                *out = val;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn ent_route_view_homes_inner(
    v: &SiftRouteViewC,
    at: u32,
    homes: *mut i64,
    max: u32,
    count_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut span = SiftScopeMemberSpanC::default();
        route_member_inner(v, at, &mut span)?;
        let count = (span.end - span.first) as u32;
        let take = count.min(max);
        for i in 0..take {
            let mut ord = 0u32;
            sift_rs_f2a_route_ordinal(
                ptr::from_ref(v).cast_mut(),
                span.first + u64::from(i),
                &mut ord,
            )?;
            let mut hk = 0i64;
            sift_rs_f2a_route_key(ptr::from_ref(v).cast_mut(), ord, &mut hk)?;
            *homes.add(i as usize) = hk;
        }
        *count_out = count;
        Ok(())
    }
}
pub(crate) unsafe fn ent_route_lookup_inner(
    section: *const SiftScopeSectionC,
    entity_id: i64,
    homes: *mut i64,
    max: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = 0;
        let mut v = SiftRouteViewC::default();
        let ok = sift_pg_base::try_status!(value, ent_route_view_open_inner(section, &mut v, err));
        if !ok || v.h.nentities == 0 {
            return SiftStatus::Ok;
        }
        let (mut lo, mut hi) = (0u32, v.h.nfences);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let fv = sift_pg_base::try_status!(value, get_i64(v.s, v.fences, mid, err));
            if fv <= entity_id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return SiftStatus::Ok;
        }
        let f = lo - 1;
        lo = f * SIFT_ENT_ROUTE_FENCE;
        hi = v.h.nentities.min(lo + SIFT_ENT_ROUTE_FENCE);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let id = sift_pg_base::try_status!(value, get_i64(v.s, v.ids, mid, err));
            match id.cmp(&entity_id) {
                Ordering::Equal => {
                    return crate::status_of(
                        err,
                        ent_route_view_homes_inner(&v, mid, homes, max, out),
                    );
                }
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        SiftStatus::Ok
    })
}
unsafe fn meta_route_info(
    m: *const c_void,
) -> (
    *const SiftScopeSectionC,
    *const SiftScopeSectionC,
    *const SiftScopeSectionC,
    u32,
) {
    let (mut ent_route, mut member_keys, mut pair_ckpt_v2, mut flags) =
        (ptr::null(), ptr::null(), ptr::null(), 0u32);
    unsafe {
        sift_f2a_meta_route_info(
            m.cast(),
            &mut ent_route,
            &mut member_keys,
            &mut pair_ckpt_v2,
            &mut flags,
        );
    }
    (ent_route, member_keys, pair_ckpt_v2, flags)
}
pub unsafe fn sift_rs_f2a_scope_ent_route(
    m: *const c_void,
    entity_id: i64,
    homes: *mut i64,
    max: u32,
    nhomes: &mut u32,
    kind_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (ent_route, _, _, _) = meta_route_info(m);
        let mut n = 0u32;
        let st = crate::status_of(
            err,
            ent_route_lookup_inner(ent_route, entity_id, homes, max, &mut n),
        );
        if st.is_ok() {
            *nhomes = n;
            *kind_out = if n == 0 {
                0
            } else if n == 1 {
                1
            } else {
                2
            };
        }
        st
    })
}
pub unsafe fn sift_rs_f2a_scope_member_keys(
    m: *const c_void,
    member: i64,
    keys: *mut i64,
    max: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (_, member_keys, pair_ckpt_v2, _) = meta_route_info(m);
        if (*pair_ckpt_v2).len > 0 {
            return crate::status_of(
                err,
                crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_lookup(
                    (pair_ckpt_v2.cast::<c_void>()).cast(),
                    member,
                    keys,
                    max,
                    out,
                ),
            );
        }
        crate::status_of(
            err,
            ent_route_lookup_inner(member_keys, member, keys, max, &mut *out),
        )
    })
}
pub unsafe fn sift_rs_f2a_scope_member_keys_exact(
    m: *const c_void,
    exact_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (_, member_keys, pair_ckpt_v2, flags) = meta_route_info(m);
        if (*pair_ckpt_v2).len > 0 {
            return crate::status_of(
                err,
                crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_exact(
                    (pair_ckpt_v2.cast::<c_void>()).cast(),
                    exact_out,
                ),
            );
        }
        let mut v = SiftRouteViewC::default();
        match ent_route_view_open_inner(member_keys, &mut v, err) {
            Ok(true) => {
                *exact_out =
                    (v.h.flags & SIFT_ENT_ROUTE_EXACT) != 0 || (flags & SIFT_SMETA_MULTISET) == 0;
                SiftStatus::Ok
            }
            Ok(false) => {
                *exact_out = false;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_scope_ent_route_gen(
    m: *const c_void,
    max_part_gen: &mut u64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (ent_route, _, _, _) = meta_route_info(m);
        let mut v = SiftRouteViewC::default();
        match ent_route_view_open_inner(ent_route, &mut v, err) {
            Ok(true) => {
                *max_part_gen = v.h.max_part_gen;
                *ok_out = true;
                SiftStatus::Ok
            }
            Ok(false) => {
                *ok_out = false;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_scope_member_pairmap(
    m: *const c_void,
    out: *mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null_mut();
        let (_, member_keys, pair_ckpt_v2, _) = meta_route_info(m);
        if (*pair_ckpt_v2).len > 0 {
            return crate::status_of(
                err,
                crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_pairmap(
                    (pair_ckpt_v2.cast::<c_void>()).cast(),
                    out,
                ),
            );
        }
        let mut v = SiftRouteViewC::default();
        match ent_route_view_open_inner(member_keys, &mut v, err) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        let (mut npairs, mut nsingle) = (u64::from(v.h.nentities), v.h.nentities);
        let (mut has_multi, mut first_multi) = (false, 0i64);
        if v.h.noverflow > 0 {
            for i in 0..v.h.nentities {
                let mut span = SiftScopeMemberSpanC::default();
                crate::try_status!(crate::status_of(err, route_member_inner(&v, i, &mut span)));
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
        crate::status_of(
            err,
            sift_f2a_route_init_probe(
                &v,
                npairs,
                nsingle,
                (v.h.flags & SIFT_ENT_ROUTE_MULT) != 0,
                has_multi,
                first_multi,
                out,
            ),
        )
    })
}
