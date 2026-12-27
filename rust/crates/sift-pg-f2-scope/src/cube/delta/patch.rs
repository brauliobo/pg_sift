use super::*;

/// FFI entrypoint for `sift_scope_cube_live`.
///
/// # Safety
/// `m`, `r`, `q`, `e`, `out`, and `has_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_scope_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    out: *mut SiftScopeCubeAccC,
    st_in: *mut SiftScopeDeltaStatsC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut local = SiftScopeDeltaStatsC::default();
        let st_ptr = if st_in.is_null() { &mut local } else { st_in };
        let mut have = false;
        crate::try_status!(sift_rs_f2a_scope_object_cube_live(
            m, r, q, e, out, st_ptr, &mut have, err
        ));
        if (*st_ptr).aborted {
            *has_out = false;
            return SiftStatus::Ok;
        }
        let (rr, qr) = (&*r, &*q);
        let mut added = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let mut has_added = false;
        let st = sift_f2a_ent_added_cube(
            e,
            rr.scope_key,
            span_month(qr.month),
            added.as_mut_ptr(),
            &mut has_added,
            err,
        );
        if !st.is_ok() {
            if have {
                sift_scube_free(out);
            }
            return st;
        }
        if !has_added {
            *has_out = have;
            return SiftStatus::Ok;
        }
        if have {
            let st = scube_merge_inner(out, added.as_ptr(), ptr::null(), err);
            sift_scube_free(added.as_mut_ptr());
            if !st.is_ok() {
                sift_scube_free(out);
                return st;
            }
        } else {
            *out = added.assume_init();
        }
        *has_out = true;
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_scope_months_live`.
///
/// # Safety
/// `m`, `r`, `e`, `months`, and `n_out` must be valid.
pub unsafe fn sift_rs_f2a_scope_months_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    e: *const sift_abi::HostScopeEntity,
    months: *mut *mut i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (mr, rr) = (&*m, &*r);
        let mut nm = 0u32;
        crate::try_status!(sift_rs_f2a_scope_monthmap_nmonths(m, r, &mut nm, err));
        let mut more = ptr::null();
        let mut nmore = 0u32;
        crate::try_status!(sift_f2a_ent_added_months(
            e,
            rr.scope_key,
            &mut more,
            &mut nmore,
            err
        ));
        let mut excl_m = ptr::null_mut();
        let mut nexcl = 0u32;
        if (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0 && mr.excl.len > 0 {
            let mut ord = u32::MAX;
            crate::try_status!(sift_rs_f2a_scope_root_ordinal(m, r, &mut ord, err));
            if ord != u32::MAX {
                crate::try_status!(sift_rs_f2a_scope_excl_months(
                    m,
                    ord,
                    &mut excl_m,
                    &mut nexcl,
                    err
                ));
            }
        }
        let mut bk = vec![SiftScopeMonthBucketC::default(); (nm as usize).max(1)];
        if nm > 0 {
            let mut got = 0u32;
            let st = sift_rs_f2a_scope_monthmap_buckets(m, r, bk.as_mut_ptr(), nm, &mut got, err);
            if !st.is_ok() {
                pfree(excl_m);
                return st;
            }
        }
        let total = (nm + nmore + nexcl) as usize;
        let mut v = Vec::with_capacity(total);
        for b in &bk[..nm as usize] {
            v.push(b.month_id);
        }
        if nmore > 0 && !more.is_null() {
            v.extend_from_slice(core::slice::from_raw_parts(more, nmore as usize));
        }
        if nexcl > 0 && !excl_m.is_null() {
            v.extend_from_slice(core::slice::from_raw_parts(excl_m, nexcl as usize));
        }
        pfree(excl_m);
        v.sort_unstable();
        v.dedup();
        let out_p = palloc(v.len().max(1) * size_of::<i32>(), false).cast::<i32>();
        sift_pg_base::guard::write_slice(out_p, v.as_ref());

        *months = out_p;
        *n_out = v.len() as u32;

        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_scope_cube_patch`.
///
/// # Safety
/// `acc`, `q`, `e`, `added`, `removed`, and `rc_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_scope_cube_patch(
    acc: *mut SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    added: *const i64,
    nadded: u32,
    removed: *const i64,
    nremoved: u32,
    rc_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if nadded + nremoved > SIFT_SCOPE_PATCH_MEMBERS {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope patch: more changed members than the fast path takes",
            );
        }
        let qr = &*q;
        let add_s = if nadded > 0 {
            core::slice::from_raw_parts(added, nadded as usize)
        } else {
            &[]
        };
        let rem_s = if nremoved > 0 {
            core::slice::from_raw_parts(removed, nremoved as usize)
        } else {
            &[]
        };
        let mut all = Vec::with_capacity(add_s.len() + rem_s.len());
        all.extend_from_slice(add_s);
        all.extend_from_slice(rem_s);
        all.sort_unstable();
        all.dedup();
        let n = all.len();
        let (cubes, has) = match fetch_member_cubes(e, &all, span_month(qr.month), err) {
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
                let st = sift_rs_f2a_scope_cube_take_out(acc, cubes.add(at), q, &mut ok, err);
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
                    let st = scube_merge_inner(acc, cubes.add(at), ptr::null(), err);
                    if !st.is_ok() {
                        status = st;
                        break;
                    }
                }
            }
        }
        free_member_cubes(cubes, &has, n);
        crate::try_status!(status);
        *rc_out = rc;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn fetch_member_cubes(
    e: *const sift_abi::HostScopeEntity,
    ids: &[i64],
    month: SiftScopeSpanC,
    err: *mut SiftErrBuf,
) -> Result<(*mut SiftScopeCubeAccC, Vec<bool>), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = ids.len();
        let cubes =
            palloc(n.max(1) * size_of::<SiftScopeCubeAccC>(), false).cast::<SiftScopeCubeAccC>();
        let mut has = vec![false; n.max(1)];
        if n > 0 {
            let st = sift_f2a_ent_member_cubes(
                e,
                ids.as_ptr(),
                n as u32,
                month,
                cubes,
                has.as_mut_ptr(),
                err,
            );
            if !st.is_ok() {
                pfree(cubes);
                return Err(st);
            }
        }
        Ok((cubes, has))
    }
}

unsafe fn free_member_cubes(cubes: *mut SiftScopeCubeAccC, has: &[bool], n: usize) {
    for (i, &h) in has.iter().take(n).enumerate() {
        if h {
            // SAFETY: frees member cube `i`.
            unsafe { sift_scube_free(cubes.add(i)) };
        }
    }
    // SAFETY: frees cubes buffer.
    unsafe { pfree(cubes) };
}

/// FFI helper for `inspect.c`: counts L2 roots with non-empty ring (`topk_count > 0`).
///
/// # Safety
/// `m` and `out` must be valid.
pub(crate) unsafe fn sift_rs_f2a_inspect_roots_with_ring(
    m: *const SiftScopeMetaC,
    out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    let mut n = 0i32;
    for k in 0..mr.hdr.nkeys {
        let mut root = SiftScopeL2RootC::default();
        // SAFETY: reads root `k`.
        crate::try_status!(unsafe {
            crate::f2::cube::abi::sift_f2a_scope_root_at(m, k, &mut root, err)
        });
        if root.topk_count > 0 {
            n += 1;
        }
    }
    *out = n;
    SiftStatus::Ok
}
