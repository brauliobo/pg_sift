use super::*;

/// FFI entrypoint for `sift_scope_cube_live`.
///
/// # Safety
/// `m`, `r`, `q`, `e`, `out`, and `has_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st_in: *mut SiftScopeDeltaStatsC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut local = SiftScopeDeltaStatsC::default();
    let st_ptr = if st_in.is_null() { &mut local } else { st_in };
    let mut have = false;
    // SAFETY: reads live object cube.
    crate::try_status!(unsafe {
        sift_rs_f2a_scope_object_cube_live(m, r, q, e, out, st_ptr, &mut have, err)
    });
    // SAFETY: `st_ptr` is valid.
    if unsafe { (*st_ptr).aborted } {
        // SAFETY: `has_out` is valid.
        unsafe { *has_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: `r` and `q` are valid.
    let (rr, qr) = unsafe { (&*r, &*q) };
    let mut added = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut has_added = false;
    // SAFETY: fetches added cube for snapshot.
    let st = unsafe {
        sift_f2a_ent_added_cube(
            e,
            rr.scope_key,
            span_month(qr.month),
            added.as_mut_ptr(),
            &mut has_added,
            err,
        )
    };
    if !st.is_ok() {
        if have {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
        }
        return st;
    }
    if !has_added {
        // SAFETY: `has_out` is valid.
        unsafe { *has_out = have };
        return SiftStatus::Ok;
    }
    if have {
        // SAFETY: merges `added` into `out` and frees `added`.
        let st = unsafe { scube_merge_inner(out, added.as_ptr(), ptr::null(), err) };
        // SAFETY: frees `added`.
        unsafe { sift_scube_free(added.as_mut_ptr()) };
        if !st.is_ok() {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return st;
        }
    } else {
        // SAFETY: moves `added` into `out`.
        unsafe { *out = added.assume_init() };
    }
    // SAFETY: `has_out` is valid.
    unsafe { *has_out = true };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_months_live`.
///
/// # Safety
/// `m`, `r`, `e`, `months`, and `n_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_months_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    e: *const c_void,
    months: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `r` are valid.
    let (mr, rr) = unsafe { (&*m, &*r) };
    let mut nm = 0u32;
    // SAFETY: gets monthmap bucket count.
    crate::try_status!(unsafe {
        sift_rs_f2a_scope_monthmap_nmonths(m.cast::<c_void>(), r, &mut nm, err)
    });
    let mut more: *const i32 = ptr::null();
    let mut nmore = 0u32;
    // SAFETY: queries `e->added_months`.
    crate::try_status!(unsafe {
        sift_f2a_ent_added_months(e, rr.scope_key, &mut more, &mut nmore, err)
    });
    let mut excl_m: *mut i32 = ptr::null_mut();
    let mut nexcl = 0u32;
    if (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0 && mr.excl.len > 0 {
        let mut ord = u32::MAX;
        // SAFETY: finds root ordinal.
        crate::try_status!(unsafe { sift_rs_f2a_scope_root_ordinal(m, r, &mut ord, err) });
        if ord != u32::MAX {
            // SAFETY: reads excl months.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_excl_months(m.cast::<c_void>(), ord, &mut excl_m, &mut nexcl, err)
            });
        }
    }
    let mut bk = vec![SiftScopeMonthBucketC::default(); (nm as usize).max(1)];
    if nm > 0 {
        let mut got = 0u32;
        // SAFETY: reads monthmap buckets.
        let st = unsafe {
            sift_rs_f2a_scope_monthmap_buckets(
                m.cast::<c_void>(),
                r,
                bk.as_mut_ptr(),
                nm,
                &mut got,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `excl_m`.
            unsafe { pfree(excl_m.cast::<c_void>()) };
            return st;
        }
    }
    let total = (nm + nmore + nexcl) as usize;
    let mut v = Vec::with_capacity(total);
    for b in &bk[..nm as usize] {
        v.push(b.month_id);
    }
    if nmore > 0 && !more.is_null() {
        // SAFETY: `more` has `nmore` entries.
        v.extend_from_slice(unsafe { core::slice::from_raw_parts(more, nmore as usize) });
    }
    if nexcl > 0 && !excl_m.is_null() {
        // SAFETY: `excl_m` has `nexcl` entries.
        v.extend_from_slice(unsafe { core::slice::from_raw_parts(excl_m, nexcl as usize) });
    }
    // SAFETY: frees `excl_m`.
    unsafe { pfree(excl_m.cast::<c_void>()) };
    v.sort_unstable();
    v.dedup();
    // SAFETY: allocates PG-owned `int32` output array.
    let out_p = unsafe { palloc(v.len().max(1) * size_of::<i32>(), false) }.cast::<i32>();
    if !v.is_empty() {
        // SAFETY: copies deduped months into `out_p`.
        unsafe { ptr::copy_nonoverlapping(v.as_ptr(), out_p, v.len()) };
    }
    // SAFETY: writes outputs.
    unsafe {
        *months = out_p;
        *n_out = v.len() as u32;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_cube_patch`.
///
/// # Safety
/// `acc`, `q`, `e`, `added`, `removed`, and `rc_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_cube_patch(
    acc: *mut SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    added: *const i64,
    nadded: u32,
    removed: *const i64,
    nremoved: u32,
    rc_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if nadded + nremoved > SIFT_SCOPE_PATCH_MEMBERS {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope patch: more changed members than the fast path takes",
        );
    }
    // SAFETY: `q` is valid.
    let qr = unsafe { &*q };
    let add_s = if nadded > 0 {
        // SAFETY: `added` has `nadded` entries.
        unsafe { core::slice::from_raw_parts(added, nadded as usize) }
    } else {
        &[]
    };
    let rem_s = if nremoved > 0 {
        // SAFETY: `removed` has `nremoved` entries.
        unsafe { core::slice::from_raw_parts(removed, nremoved as usize) }
    } else {
        &[]
    };
    let mut all = Vec::with_capacity(add_s.len() + rem_s.len());
    all.extend_from_slice(add_s);
    all.extend_from_slice(rem_s);
    all.sort_unstable();
    all.dedup();
    let n = all.len();
    // SAFETY: fetches member cubes for `all`.
    let (cubes, has) = match unsafe { fetch_member_cubes(e, &all, span_month(qr.month), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut rc = SIFT_PATCH_OK;
    let mut status = SiftStatus::Ok;
    for &rm in rem_s {
        if rc != SIFT_PATCH_OK {
            break;
        }
        let at = all.partition_point(|&v| v < rm);
        if at < n && has[at] {
            let mut ok = false;
            // SAFETY: subtracts removed member cube.
            let st =
                unsafe { sift_rs_f2a_scope_cube_take_out(acc, cubes.add(at), q, &mut ok, err) };
            if !st.is_ok() {
                status = st;
                break;
            }
            if !ok {
                rc = SIFT_PATCH_RESCAN;
            }
        }
    }
    if status.is_ok() && rc == SIFT_PATCH_OK {
        for &ad in add_s {
            let at = all.partition_point(|&v| v < ad);
            if at < n && has[at] {
                // SAFETY: merges added member cube.
                let st = unsafe { scube_merge_inner(acc, cubes.add(at), ptr::null(), err) };
                if !st.is_ok() {
                    status = st;
                    break;
                }
            }
        }
    }
    // SAFETY: frees member cubes and buffer.
    unsafe { free_member_cubes(cubes, &has, n) };
    crate::try_status!(status);
    // SAFETY: `rc_out` is valid.
    unsafe { *rc_out = rc };
    SiftStatus::Ok
}

pub(crate) unsafe fn fetch_member_cubes(
    e: *const c_void,
    ids: &[i64],
    month: SiftScopeSpanC,
    err: *mut SiftErrBuf,
) -> Result<(*mut SiftScopeCubeAccC, Vec<bool>), SiftStatus> {
    let n = ids.len();
    // SAFETY: allocates cubes buffer in PG context (avoids large stack frame).
    let cubes = unsafe { palloc(n.max(1) * size_of::<SiftScopeCubeAccC>(), false) }
        .cast::<SiftScopeCubeAccC>();
    let mut has = vec![false; n.max(1)];
    if n > 0 {
        // SAFETY: fetches member cubes in one pass.
        let st = unsafe {
            sift_f2a_ent_member_cubes(
                e,
                ids.as_ptr(),
                n as u32,
                month,
                cubes,
                has.as_mut_ptr(),
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees temporary cubes buffer.
            unsafe { pfree(cubes.cast::<c_void>()) };
            return Err(st);
        }
    }
    Ok((cubes, has))
}

unsafe fn free_member_cubes(cubes: *mut SiftScopeCubeAccC, has: &[bool], n: usize) {
    for (i, &h) in has.iter().take(n).enumerate() {
        if h {
            // SAFETY: frees member cube `i`.
            unsafe { sift_scube_free(cubes.add(i)) };
        }
    }
    // SAFETY: frees cubes buffer.
    unsafe { pfree(cubes.cast::<c_void>()) };
}

/// FFI entrypoint for `sift_scope_cube_dedupe`.
///
/// # Safety
/// `acc`, `q`, `e`, `members`, `mult`, and `rc_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_cube_dedupe(
    acc: *mut SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    members: *const i64,
    mult: *const u32,
    n: u32,
    rc_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `q` is valid.
    let qr = unsafe { &*q };
    let mut dup: Vec<(i64, u32)> = Vec::new();
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        let mu = unsafe { *mult.add(i) };
        if mu >= 2 {
            // SAFETY: `i < n`.
            dup.push((unsafe { *members.add(i) }, mu));
        }
    }
    dup.sort_unstable_by_key(|&(m, _)| m);
    let ids: Vec<i64> = dup.iter().map(|&(m, _)| m).collect();
    // SAFETY: fetches member cubes for `ids`.
    let (cubes, has) = match unsafe { fetch_member_cubes(e, &ids, span_month(qr.month), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut rc = SIFT_PATCH_OK;
    let mut status = SiftStatus::Ok;
    for (i, &(_, mu)) in dup.iter().enumerate() {
        if has[i] {
            for _ in 1..mu {
                if !status.is_ok() || rc != SIFT_PATCH_OK {
                    break;
                }
                let mut ok = false;
                // SAFETY: subtracts duplicate copy.
                let st =
                    unsafe { sift_rs_f2a_scope_cube_take_out(acc, cubes.add(i), q, &mut ok, err) };
                if !st.is_ok() {
                    status = st;
                    break;
                }
                if !ok {
                    rc = SIFT_PATCH_RESCAN;
                }
            }
            // SAFETY: frees member cube `i`.
            unsafe { sift_scube_free(cubes.add(i)) };
        }
    }
    // SAFETY: frees cubes buffer.
    unsafe { pfree(cubes.cast::<c_void>()) };
    crate::try_status!(status);
    // SAFETY: `rc_out` is valid.
    unsafe { *rc_out = rc };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_cube_untouched`.
///
/// # Safety
/// `m`, `r`, `changed`, `out`, and `touched` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_cube_untouched(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    changed: *const i64,
    nchanged: u32,
    out: *mut SiftScopeCubeAccC,
    touched: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m`, `r`, `out` are valid.
    let (mr, rr, osh) = unsafe { (&*m, &*r, (*out).shape) };
    let l1_meas = (mr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
    let need_full = osh.ndims > 0 || osh.nrollups > 0 || osh.ndsets > 0;
    for n in 0..rr.l1_count {
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::abi::sift_f2a_scope_node_at(
                m.cast::<c_void>(),
                rr.l1_first + n,
                &mut nd,
                err,
            )
        });
        if l1_meas && need_full {
            // SAFETY: `n < rr.l1_count`.
            unsafe { *touched.add(n as usize) = true };
            continue;
        }
        let mut is_touched = false;
        for i in 0..(nchanged as usize) {
            if is_touched {
                break;
            }
            // SAFETY: `i < nchanged`.
            let ch = unsafe { *changed.add(i) };
            // SAFETY: checks whether node contains member.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_node_has_member(m, &nd, ch, &mut is_touched, err)
            });
        }
        // SAFETY: `n < rr.l1_count`.
        unsafe { *touched.add(n as usize) = is_touched };
        if !is_touched {
            let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut ok = false;
            // SAFETY: reads untouched node cube.
            crate::try_status!(unsafe {
                sift_f2a_scope_node_cube_needs(
                    m,
                    &nd,
                    month,
                    true,
                    true,
                    c.as_mut_ptr(),
                    &mut ok,
                    err,
                )
            });
            if ok {
                let mst = if l1_meas {
                    // SAFETY: merges leaf measures.
                    unsafe { sift_rs_f2a_scube_merge_leaves(out, c.as_ptr(), err) }
                } else {
                    // SAFETY: merges full cube.
                    unsafe { scube_merge_inner(out, c.as_ptr(), ptr::null(), err) }
                };
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(c.as_mut_ptr()) };
                crate::try_status!(mst);
            }
        }
    }
    SiftStatus::Ok
}

/// FFI helper for `inspect.c`: counts L2 roots with non-empty ring (`topk_count > 0`).
///
/// # Safety
/// `m` and `out` must be valid.
pub(crate) unsafe fn sift_rs_f2a_inspect_roots_with_ring(
    m: *const SiftScopeMetaC,
    out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    let mut n = 0i32;
    for k in 0..mr.hdr.nkeys {
        let mut root = SiftScopeL2RootC::default();
        // SAFETY: reads root `k`.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::abi::sift_f2a_scope_root_at(m.cast::<c_void>(), k, &mut root, err)
        });
        if root.topk_count > 0 {
            n += 1;
        }
    }
    // SAFETY: `out` is valid.
    unsafe { *out = n };
    SiftStatus::Ok
}
