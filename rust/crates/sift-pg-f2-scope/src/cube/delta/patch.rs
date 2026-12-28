use super::*;
pub(crate) struct SiftRsF2aScopeCubeLiveArgs<'a0> {
    pub(crate) m: *const SiftScopeMetaC,
    pub(crate) r: *const SiftScopeL2RootC,
    pub(crate) q: *const SiftScopeQueryNeedsC,
    pub(crate) e: *const sift_abi::HostScopeEntity,
    pub(crate) out: *mut SiftScopeCubeAccC,
    pub(crate) st_in: *mut SiftScopeDeltaStatsC,
    pub(crate) has_out: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_scope_cube_live(
    SiftRsF2aScopeCubeLiveArgs {
        m,
        r,
        q,
        e,
        out,
        st_in,
        has_out,
        err,
    }: SiftRsF2aScopeCubeLiveArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut local = SiftScopeDeltaStatsC::default();
        let st_ptr = if st_in.is_null() { &mut local } else { st_in };
        let mut have = false;
        crate::try_status!(sift_rs_f2a_scope_object_cube_live(
            SiftRsF2aScopeObjectCubeLiveArgs {
                m,
                r,
                q,
                e,
                out,
                st_out: st_ptr,
                has_out: &mut have,
                err
            }
        ));
        if (*st_ptr).aborted {
            *has_out = false;
            return SiftStatus::Ok;
        }
        let (rr, qr) = (&*r, &*q);
        let mut added = SiftScopeCubeAccC::default();
        let mut has_added = false;
        let st = sift_f2a_ent_added_cube(
            e,
            rr.scope_key,
            span_month(qr.month),
            &raw mut added,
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
            let st = scube_merge_inner(out, &raw const added, ptr::null(), err);
            sift_scube_free(&raw mut added);
            if !st.is_ok() {
                sift_scube_free(out);
                return st;
            }
        } else {
            *out = added;
        }
        *has_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_scope_months_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    e: *const sift_abi::HostScopeEntity,
    months: &mut *mut i32,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mr, rr) = (&*m, &*r);
        let mut nm = 0u32;
        crate::try_status!(sift_rs_f2a_scope_monthmap_nmonths(m, &*r, &mut nm, err));
        let (mut more, mut nmore) = (ptr::null(), 0u32);
        crate::try_status!(sift_f2a_ent_added_months(
            e,
            rr.scope_key,
            &mut more,
            &mut nmore,
            err
        ));
        let (mut excl_m, mut nexcl) = (ptr::null_mut(), 0u32);
        if (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0 && mr.excl.len > 0 {
            let mut ord = u32::MAX;
            crate::try_status!(sift_rs_f2a_scope_root_ordinal(&*m, r, &mut ord, err));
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
            let st = sift_rs_f2a_scope_monthmap_buckets(m, &*r, bk.as_mut_ptr(), nm, &mut got, err);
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
pub(crate) struct SiftRsF2aScopeCubePatchArgs<'a0, 'a1> {
    pub(crate) acc: *mut SiftScopeCubeAccC,
    pub(crate) q: *const SiftScopeQueryNeedsC,
    pub(crate) e: *const sift_abi::HostScopeEntity,
    pub(crate) added: *const i64,
    pub(crate) nadded: u32,
    pub(crate) removed: *const i64,
    pub(crate) nremoved: u32,
    pub(crate) rc_out: &'a0 mut u32,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_scope_cube_patch(
    SiftRsF2aScopeCubePatchArgs {
        acc,
        q,
        e,
        added,
        nadded,
        removed,
        nremoved,
        rc_out,
        err,
    }: SiftRsF2aScopeCubePatchArgs<'_, '_>,
) -> SiftStatus {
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
        let (cubes, has) = sift_pg_base::try_status!(
            value,
            fetch_member_cubes(e, &all, span_month(qr.month), err)
        );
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
    err: &mut SiftErrBuf,
) -> Result<(*mut SiftScopeCubeAccC, Vec<bool>), SiftStatus> {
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
    unsafe {
        for (i, &h) in has.iter().take(n).enumerate() {
            if h {
                sift_scube_free(cubes.add(i));
            }
        }
        pfree(cubes);
    }
}
pub(crate) unsafe fn sift_rs_f2a_inspect_roots_with_ring(
    m: *const SiftScopeMetaC,
    out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mr, mut n) = (&*m, 0i32);
        for k in 0..mr.hdr.nkeys {
            let mut root = SiftScopeL2RootC::default();
            crate::try_status!(crate::f2::cube::abi::sift_f2a_scope_root_at(
                m, k, &mut root, err
            ));
            if root.topk_count > 0 {
                n += 1;
            }
        }
        *out = n;
        SiftStatus::Ok
    }
}
