use super::*;

/// FFI callback helper for `route_member`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_route_member(
    arg: *mut c_void,
    at: u32,
    out: *mut SiftScopeMemberSpanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` is `SiftRouteViewC`.
    unsafe { route_member_inner(&*(arg.cast::<SiftRouteViewC>()), at, &mut *out, err) }
}

/// FFI callback helper for `route_ordinal`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_route_ordinal(
    arg: *mut c_void,
    pos: u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` is `SiftRouteViewC`.
    let v = unsafe { &*(arg.cast::<SiftRouteViewC>()) };
    // SAFETY: reads ordinal word.
    let k = match unsafe { get_u32(v.s, pos * 4, 0, err) } {
        Ok(val) => val,
        Err(st) => return st,
    };
    if k >= v.h.nhome_keys {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope route: a home that is not among the keys",
        );
    }
    // SAFETY: `out` is valid.
    unsafe { *out = k };
    SiftStatus::Ok
}

/// FFI callback helper for `route_key`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_route_key(
    arg: *mut c_void,
    pos: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` is `SiftRouteViewC`.
    let v = unsafe { &*(arg.cast::<SiftRouteViewC>()) };
    // SAFETY: reads home key.
    match unsafe { get_i64(v.s, v.keys, pos, err) } {
        Ok(val) => {
            // SAFETY: `out` is valid.
            unsafe { *out = val };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn ent_route_view_homes_inner(
    v: &SiftRouteViewC,
    at: u32,
    homes: *mut i64,
    max: u32,
    count_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut span = SiftScopeMemberSpanC::default();
    // SAFETY: reads member span.
    crate::try_status!(unsafe { route_member_inner(v, at, &mut span, err) });
    let count = (span.end - span.first) as u32;
    let take = count.min(max);
    for i in 0..take {
        let mut ord = 0u32;
        // SAFETY: reads ordinal.
        crate::try_status!(unsafe {
            sift_rs_f2a_route_ordinal(
                ptr::from_ref(v).cast_mut().cast::<c_void>(),
                span.first + u64::from(i),
                &mut ord,
                err,
            )
        });
        let mut hk = 0i64;
        // SAFETY: reads home key.
        crate::try_status!(unsafe {
            sift_rs_f2a_route_key(
                ptr::from_ref(v).cast_mut().cast::<c_void>(),
                ord,
                &mut hk,
                err,
            )
        });
        // SAFETY: `i < max`.
        unsafe { *homes.add(i as usize) = hk };
    }
    *count_out = count;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_ent_route_view_homes`.
///
/// # Safety
/// `v`, `homes` (for `max` entries), and `count_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_view_homes(
    v: *const SiftRouteViewC,
    at: u32,
    homes: *mut i64,
    max: u32,
    count_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    unsafe { ent_route_view_homes_inner(&*v, at, homes, max, &mut *count_out, err) }
}

pub(crate) unsafe fn ent_route_lookup_inner(
    section: *const SiftScopeSectionC,
    entity_id: i64,
    homes: *mut i64,
    max: u32,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *out = 0;
    let mut v = SiftRouteViewC::default();
    // SAFETY: opens route view.
    let ok = match unsafe { ent_route_view_open_inner(section, &mut v, err) } {
        Ok(b) => b,
        Err(st) => return st,
    };
    if !ok || v.h.nentities == 0 {
        return SiftStatus::Ok;
    }
    let mut lo = 0u32;
    let mut hi = v.h.nfences;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads fence `mid`.
        let fv = match unsafe { get_i64(v.s, v.fences, mid, err) } {
            Ok(x) => x,
            Err(st) => return st,
        };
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
        // SAFETY: reads entity id `mid`.
        let id = match unsafe { get_i64(v.s, v.ids, mid, err) } {
            Ok(x) => x,
            Err(st) => return st,
        };
        match id.cmp(&entity_id) {
            Ordering::Equal => {
                // SAFETY: loads homes for entity `mid`.
                return unsafe { ent_route_view_homes_inner(&v, mid, homes, max, out, err) };
            }
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_ent_route_lookup`.
///
/// # Safety
/// Pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_lookup(
    section: *const SiftScopeSectionC,
    entity_id: i64,
    homes: *mut i64,
    max: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    unsafe { ent_route_lookup_inner(section, entity_id, homes, max, &mut *out, err) }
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
    // SAFETY: queries route sections from `SiftScopeMeta`.
    unsafe {
        sift_f2a_meta_route_info(
            m,
            &mut ent_route,
            &mut member_keys,
            &mut pair_ckpt_v2,
            &mut flags,
        );
    }
    (ent_route, member_keys, pair_ckpt_v2, flags)
}

/// FFI entrypoint for `sift_scope_ent_route`.
///
/// # Safety
/// Pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_ent_route(
    m: *const c_void,
    entity_id: i64,
    homes: *mut i64,
    max: u32,
    nhomes: *mut u32,
    kind_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries route sections.
    let (ent_route, _, _, _) = unsafe { meta_route_info(m) };
    let mut n = 0u32;
    // SAFETY: looks up entity in `ent_route`.
    let st = unsafe { ent_route_lookup_inner(ent_route, entity_id, homes, max, &mut n, err) };
    if st.is_ok() {
        // SAFETY: output pointers are valid.
        unsafe {
            *nhomes = n;
            *kind_out = if n == 0 {
                0
            } else if n == 1 {
                1
            } else {
                2
            };
        }
    }
    st
}

/// FFI entrypoint for `sift_scope_member_keys`.
///
/// # Safety
/// Pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_member_keys(
    m: *const c_void,
    member: i64,
    keys: *mut i64,
    max: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries route sections.
    let (_, member_keys, pair_ckpt_v2, _) = unsafe { meta_route_info(m) };
    // SAFETY: `pair_ckpt_v2` is valid.
    if unsafe { (*pair_ckpt_v2).len } > 0 {
        // SAFETY: delegates to `sift_pck2_lookup` via `SIFT_HOST_TRY`.
        return unsafe {
            sift_f2a_pck2_lookup(pair_ckpt_v2.cast::<c_void>(), member, keys, max, out, err)
        };
    }
    // SAFETY: looks up in `member_keys`.
    unsafe { ent_route_lookup_inner(member_keys, member, keys, max, &mut *out, err) }
}

/// FFI entrypoint for `sift_scope_member_keys_exact`.
///
/// # Safety
/// `m` and `exact_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_member_keys_exact(
    m: *const c_void,
    exact_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries route sections.
    let (_, member_keys, pair_ckpt_v2, flags) = unsafe { meta_route_info(m) };
    // SAFETY: `pair_ckpt_v2` is valid.
    if unsafe { (*pair_ckpt_v2).len } > 0 {
        // SAFETY: delegates to `sift_pck2_exact` via `SIFT_HOST_TRY`.
        return unsafe { sift_f2a_pck2_exact(pair_ckpt_v2.cast::<c_void>(), exact_out, err) };
    }
    let mut v = SiftRouteViewC::default();
    // SAFETY: opens `member_keys` view.
    match unsafe { ent_route_view_open_inner(member_keys, &mut v, err) } {
        Ok(true) => {
            // SAFETY: `exact_out` is valid.
            unsafe {
                *exact_out =
                    (v.h.flags & SIFT_ENT_ROUTE_EXACT) != 0 || (flags & SIFT_SMETA_MULTISET) == 0;
            }
            SiftStatus::Ok
        }
        Ok(false) => {
            // SAFETY: `exact_out` is valid.
            unsafe { *exact_out = false };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_scope_ent_route_gen`.
///
/// # Safety
/// `m`, `max_part_gen`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_ent_route_gen(
    m: *const c_void,
    max_part_gen: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries route sections.
    let (ent_route, _, _, _) = unsafe { meta_route_info(m) };
    let mut v = SiftRouteViewC::default();
    // SAFETY: opens `ent_route` view.
    match unsafe { ent_route_view_open_inner(ent_route, &mut v, err) } {
        Ok(true) => {
            // SAFETY: output pointers are valid.
            unsafe {
                *max_part_gen = v.h.max_part_gen;
                *ok_out = true;
            }
            SiftStatus::Ok
        }
        Ok(false) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_scope_member_pairmap`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_member_pairmap(
    m: *const c_void,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is valid.
    unsafe { *out = ptr::null_mut() };
    // SAFETY: queries route sections.
    let (_, member_keys, pair_ckpt_v2, _) = unsafe { meta_route_info(m) };
    // SAFETY: `pair_ckpt_v2` is valid.
    if unsafe { (*pair_ckpt_v2).len } > 0 {
        // SAFETY: delegates to `sift_pck2_pairmap` via `SIFT_HOST_TRY`.
        return unsafe { sift_f2a_pck2_pairmap(pair_ckpt_v2.cast::<c_void>(), out, err) };
    }
    let mut v = SiftRouteViewC::default();
    // SAFETY: opens `member_keys` view.
    match unsafe { ent_route_view_open_inner(member_keys, &mut v, err) } {
        Ok(true) => {}
        Ok(false) => return SiftStatus::Ok,
        Err(st) => return st,
    }
    let mut npairs = u64::from(v.h.nentities);
    let mut nsingle = v.h.nentities;
    let mut has_multi = false;
    let mut first_multi = 0i64;
    if v.h.noverflow > 0 {
        for i in 0..v.h.nentities {
            let mut span = SiftScopeMemberSpanC::default();
            // SAFETY: reads member span `i`.
            crate::try_status!(unsafe { route_member_inner(&v, i, &mut span, err) });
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
    // SAFETY: allocates `SiftScopePairMap` + `SiftRouteView` + `SiftScopePairProbe` inside `SIFT_HOST_TRY`.
    unsafe {
        sift_f2a_route_init_probe(
            &v,
            npairs,
            nsingle,
            (v.h.flags & SIFT_ENT_ROUTE_MULT) != 0,
            has_multi,
            first_multi,
            out,
            err,
        )
    }
}

unsafe fn view_expand(
    v: &SiftRouteViewC,
    out: &mut Vec<SiftEntHomeC>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut keys_owned: *mut c_char = ptr::null_mut();
    let mut keys_ptr: *const c_char = ptr::null();
    let mut over_owned: *mut c_char = ptr::null_mut();
    let mut over_ptr: *const c_char = ptr::null();
    let klen = u64::from(v.h.nhome_keys) * 8;
    let olen = u64::from(v.h.noverflow) * 4;
    // SAFETY: views home keys.
    crate::try_status!(unsafe {
        sift_f2a_bytes_view(
            v.s.cast::<c_void>(),
            v.keys,
            klen,
            &mut keys_owned,
            &mut keys_ptr,
            err,
        )
    });
    // SAFETY: views overflow pool.
    let st = unsafe {
        sift_f2a_bytes_view(
            v.s.cast::<c_void>(),
            v.over,
            olen,
            &mut over_owned,
            &mut over_ptr,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees keys view buffer.
        unsafe { pfree(keys_owned.cast::<c_void>()) };
        return st;
    }
    let kbytes = if klen == 0 {
        &[][..]
    } else {
        // SAFETY: `keys_ptr` spans `klen` bytes.
        unsafe { slice::from_raw_parts(keys_ptr.cast::<u8>(), klen as usize) }
    };
    let obytes = if olen == 0 {
        &[][..]
    } else {
        // SAFETY: `over_ptr` spans `olen` bytes.
        unsafe { slice::from_raw_parts(over_ptr.cast::<u8>(), olen as usize) }
    };
    let mut ids = [0i64; SIFT_ENT_ROUTE_FENCE as usize];
    let mut refs = [0u32; SIFT_ENT_ROUTE_FENCE as usize];
    let mut base = 0u32;
    let mut status = SiftStatus::Ok;
    while base < v.h.nentities {
        let count = SIFT_ENT_ROUTE_FENCE.min(v.h.nentities - base);
        // SAFETY: reads batch of entity ids and refs.
        let rd_res = unsafe {
            crate::f2a_cube_ffi::read_bytes(
                v.s.cast::<c_void>(),
                v.ids + u64::from(base) * 8,
                u64::from(count) * 8,
                ids.as_mut_ptr().cast::<c_void>(),
                err,
            )
            .and_then(|()| {
                crate::f2a_cube_ffi::read_bytes(
                    v.s.cast::<c_void>(),
                    v.refs + u64::from(base) * 4,
                    u64::from(count) * 4,
                    refs.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            })
        };
        if let Err(st) = rd_res {
            status = st;
            break;
        }
        for i in 0..(count as usize) {
            let r = refs[i];
            let mut cnt = 1u32;
            let mut off = 0u32;
            if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
                off = r & !SIFT_ENT_ROUTE_MULTI;
                if off >= v.h.noverflow {
                    status = set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope route: a reference outside the overflow pool",
                    );
                    break;
                }
                let bo = (off as usize) * 4;
                cnt = u32::from_ne_bytes(obytes[bo..bo + 4].try_into().unwrap_or([0; 4]));
                off += 1;
                if cnt <= 1 || u64::from(off) + u64::from(cnt) > u64::from(v.h.noverflow) {
                    status = set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope route: an overflow record that does not fit the pool",
                    );
                    break;
                }
            }
            for q in 0..cnt {
                let key = if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
                    let bo = ((off + q) as usize) * 4;
                    u32::from_ne_bytes(obytes[bo..bo + 4].try_into().unwrap_or([0; 4]))
                } else {
                    r
                };
                if key >= v.h.nhome_keys {
                    status = set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope route: a home that is not among the keys",
                    );
                    break;
                }
                let ko = (key as usize) * 8;
                let home = i64::from_ne_bytes(kbytes[ko..ko + 8].try_into().unwrap_or([0; 8]));
                out.push(SiftEntHomeC {
                    entity_id: ids[i],
                    home,
                });
            }
            if !status.is_ok() {
                break;
            }
        }
        if !status.is_ok() {
            break;
        }
        base += count;
    }
    // SAFETY: frees view buffers.
    unsafe {
        pfree(keys_owned.cast::<c_void>());
        pfree(over_owned.cast::<c_void>());
    }
    status
}

/// FFI entrypoint for `sift_ent_route_merge`.
///
/// # Safety
/// `a`, `b`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_merge(
    a: *const SiftScopeSectionC,
    b: *const SiftScopeSectionC,
    max_part_gen: u64,
    out_wr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut all = Vec::new();
    let mut v = SiftRouteViewC::default();
    // SAFETY: opens `a`.
    match unsafe { ent_route_view_open_inner(a, &mut v, err) } {
        Ok(true) => {
            // SAFETY: expands `a`.
            crate::try_status!(unsafe { view_expand(&v, &mut all, err) });
        }
        Ok(false) => {}
        Err(st) => return st,
    }
    // SAFETY: opens `b`.
    match unsafe { ent_route_view_open_inner(b, &mut v, err) } {
        Ok(true) => {
            // SAFETY: expands `b`.
            crate::try_status!(unsafe { view_expand(&v, &mut all, err) });
        }
        Ok(false) => {}
        Err(st) => return st,
    }
    // SAFETY: writes merged route body.
    unsafe {
        write_route_body(
            out_wr,
            all.as_mut_ptr(),
            all.len() as u64,
            max_part_gen,
            0,
            err,
        )
    }
}
