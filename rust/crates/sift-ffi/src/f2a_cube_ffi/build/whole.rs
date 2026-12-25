use super::*;

pub(super) unsafe fn close_ref(
    b: *mut c_void,
    v: &SiftBuildViewC,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if usize::from(unsafe { (*k).nrefs }) == SIFT_SCOPE_L1_CAP {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let release = unsafe { *v.open_live > *v.acc_room / 2 };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_flush_l1(b, k, release, err) });
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_rs_f2a_sbld_account(b, k, err) }
}

unsafe fn tail_offer(
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    ring: u32,
    t: &[SiftScopeTailC],
    gidx: u32,
    excl: bool,
) {
    if (sp.flags & SIFT_SMETA_MULTISET) != 0 {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rq = unsafe { (*k).ring.add(ring as usize) };
    for ti in t {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_topk_offer_excl(rq, ti.time, gidx, ti.row_ord, excl) };
    }
}

#[inline]
fn ring_zone(h: &SiftScopeGranHeadC, ring: u32) -> &SiftScopeZoneC {
    if ring == 0 {
        &h.time
    } else {
        &h.extra_topk[(ring - 1) as usize]
    }
}

pub(super) unsafe fn em_fold_granule(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const c_void,
    gidx: u32,
    h: *const SiftScopeGranHeadC,
    gc: *const SiftScopeGranCubeC,
    is_excl: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut by_rows = false;
    // SAFETY: switches into `caller`, folds granule into `em`, restores context.
    let prev = unsafe { sift_f2a_mcxt_switch(*v.caller_ptr) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st = unsafe {
        sift_rs_f2a_em_fold_granule(
            *v.em_ptr,
            src,
            gidx,
            h,
            gc,
            sp.time_leaf >= 0,
            is_excl,
            &mut by_rows,
            err,
        )
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_mcxt_switch(prev) };
    if st.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *v.stats_core.add(ST_ROW_DECODES) += u64::from(by_rows);
            *v.stats_core.add(ST_CUBE_READS) += u64::from(!by_rows && gc.is_null());
        }
    }
    st
}

pub(super) unsafe fn em_fold_rows(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const c_void,
    gidx: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    let filt = (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
    let mut by_rows = false;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let prev = unsafe { sift_f2a_mcxt_switch(*v.caller_ptr) };
    let st =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_em_fold_rows(*v.em_ptr, src, gidx, filt, dual, &mut by_rows, err) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_mcxt_switch(prev) };
    if st.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *v.stats_core.add(ST_ROW_DECODES) += u64::from(by_rows) };
    }
    st
}

pub(super) unsafe fn key_ensure_l1_excl(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { (*k).l1_excl.is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let e = unsafe {
        palloc_in(
            *v.excl_cx_ptr,
            size_of::<crate::f2a_cube_ffi::abi::KeyExclAccC>(),
            true,
        )
    }
    .cast::<crate::f2a_cube_ffi::abi::KeyExclAccC>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { scube_init_group_inner(&mut (*e).all, sbld_l1_shape(sp), err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_smonth_init(&mut (*e).months);
        sift_sday_init(&mut (*e).days);
        (*k).l1_excl = e;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn store_slice(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    gidx: u32,
    cube: *const SiftScopeCubeAccC,
    id_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let out = sp.output;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let direct = !out.is_null() && !unsafe { (*out).append.is_null() };
    let entry_bytes = scope_l0_entry_bytes(sp.time_leaf < 0) as u64;
    let off = if direct {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*out).len }
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*v.l0pool).len }
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let id = u64::from(sp.slice_base) + unsafe { (*v.entries_pool).len } / entry_bytes;
    if id >= u64::from(SIFT_SCOPE_INLINE_SCAN) {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "too many level-0 scope slices",
            "Use fewer keys per member or cluster the scope.",
        );
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cr = unsafe { &*cube };
    let mut e = SiftScopeL0SliceEntryC {
        global_granule_idx: gidx,
        row_count: cr.row_count as u32,
        cube_off: off as u32,
        cube_len: 0,
        time_min: if cr.has_time { cr.time_min } else { 0 },
        time_max: if cr.has_time { cr.time_max } else { 0 },
    };
    let mut sb = StringInfoDataC::default();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { strinfo_init(&mut sb) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut status = unsafe {
        sift_rs_f2a_scube_write_opt(
            ptr::from_mut(&mut sb).cast::<c_void>(),
            cube,
            ptr::null_mut(),
            err,
        )
    };
    if status.is_ok() {
        e.cube_len = sb.len as u32;
        if direct {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                sift_f2a_scope_write(
                    out.cast::<c_void>(),
                    sb.data.cast::<c_void>(),
                    sb.len as u64,
                    err,
                )
            };
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                sift_rs_f2a_scpool_append(v.l0pool, sb.data.cast::<c_void>(), sb.len as u64, err)
            };
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { pfree(sb.data.cast::<c_void>()) };
    crate::try_status!(status);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_bld_testing_dir_hash(b, &e) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    status = unsafe {
        sift_rs_f2a_scpool_append(
            v.entries_pool,
            ptr::from_ref(&e).cast::<c_void>(),
            entry_bytes,
            err,
        )
    };
    if status.is_ok() {
        *id_out = id as u32;
    }
    status
}

pub(super) unsafe fn first_owner(
    pm: *const SiftScopePairMapC,
    member: i64,
    owners: &mut SiftScopeOwnersC,
    first: &mut u32,
    found_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { spm_owners_res(pm, member, owners, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { spm_next_res(owners, first, found_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn granule_whole(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const c_void,
    gidx: u32,
    h: &SiftScopeGranHeadC,
    mut owners: SiftScopeOwnersC,
    mut ord: u32,
    all_excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut gc = MaybeUninit::<SiftScopeGranCubeC>::zeroed();
    let mut remapped = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut have_remapped = false;
    let mut stored: *const SiftScopeCubeAccC = ptr::null();
    let mut tail = [[SiftScopeTailC::default(); SIFT_SCOPE_TOPK_CAP as usize];
        SIFT_SCOPE_TOPK_RINGS_CAP as usize];
    let mut nt = [0u32; SIFT_SCOPE_TOPK_RINGS_CAP as usize];
    let mut tail_read = [false; SIFT_SCOPE_TOPK_RINGS_CAP as usize];
    let mut cube_read = false;
    let single = h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max;
    let ht = sp.time_leaf >= 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nrings = unsafe { *v.nrings };

    let mut status = SiftStatus::Ok;
    loop {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { key_takes(v, sp, ord, gidx) } {
            if !cube_read {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    sift_f2a_gran_source_cube(src, gidx, *v.caller_ptr, gc.as_mut_ptr(), err)
                };
                if !status.is_ok() {
                    break;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *v.stats_core.add(ST_CUBE_READS) += 1 };
                cube_read = true;
                // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
                let gcr = unsafe { gc.assume_init_ref() };
                if sp.store_l0 && !all_excl {
                    stored = gcr.all;
                    if !gcr.map.is_null() {
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        let old_c = unsafe { sift_f2a_mcxt_switch(v.gran_cx) };
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe {
                            scube_init_inner(remapped.as_mut_ptr(), (*gcr.all).shape, err)
                        };
                        if status.is_ok() {
                            have_remapped = true;
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            status = unsafe {
                                sift_rs_f2a_scube_merge(
                                    remapped.as_mut_ptr(),
                                    gcr.all,
                                    gcr.map,
                                    err,
                                )
                            };
                            stored = remapped.as_ptr();
                        }
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        unsafe { sift_f2a_mcxt_switch(old_c) };
                        if !status.is_ok() {
                            break;
                        }
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if single && unsafe { em_want(v, gidx) } && sbld_em_in_shard(sp, h.member.min) {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        em_fold_granule(v, sp, src, gidx, h, gc.as_ptr(), u8::from(all_excl), err)
                    };
                    if !status.is_ok() {
                        break;
                    }
                }
            }
            // SAFETY: cuts if full, resolves key acc, and switches partition.
            let k = match unsafe { sbld_prepare_key(b, ord, err) } {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_sbld_fold_gran_cube(b, k, gc.as_ptr(), all_excl, err) };
            if !status.is_ok() {
                break;
            }
            if single {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let coded = !unsafe { (*k).members_unknown };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_sbld_member_note(k, h.member.min, coded, err) };
                if !status.is_ok() {
                    break;
                }
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    let kr = &mut *k;
                    kr.mlo = if kr.nrefs == 0 {
                        h.member.min
                    } else {
                        kr.mlo.min(h.member.min)
                    };
                    kr.mhi = if kr.nrefs == 0 {
                        h.member.max
                    } else {
                        kr.mhi.max(h.member.max)
                    };
                    kr.mcount += h.member_distinct.max(1);
                    kr.members_unknown = true;
                }
            }
            if !all_excl || (sp.flags & SIFT_SMETA_NULL_FILTERED) == 0 {
                for r in 0..nrings {
                    let z = ring_zone(h, r);
                    if !ht
                        || !z.has_min_max
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        || !unsafe { sift_topk_wants((*k).ring.add(r as usize), z.max) }
                    {
                        continue;
                    }
                    if !tail_read[r as usize] {
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        let prev = unsafe { sift_f2a_mcxt_switch(*v.caller_ptr) };
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe {
                            sift_f2a_bld_src_tail_ring(
                                src,
                                gidx,
                                r,
                                SIFT_SCOPE_TOPK_CAP,
                                tail[r as usize].as_mut_ptr(),
                                &mut nt[r as usize],
                                err,
                            )
                        };
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        unsafe { sift_f2a_mcxt_switch(prev) };
                        if !status.is_ok() {
                            break;
                        }
                        tail_read[r as usize] = true;
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { *v.stats_core.add(ST_TAIL_READS) += 1 };
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        tail_offer(
                            sp,
                            k,
                            r,
                            &tail[r as usize][..(nt[r as usize] as usize)],
                            gidx,
                            all_excl,
                        );
                    }
                }
                if !status.is_ok() {
                    break;
                }
            }
            let mut slice = if all_excl {
                SIFT_SCOPE_INLINE_SCAN
            } else {
                SIFT_SCOPE_PURE_GRANULE
            };
            if !stored.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe { store_slice(b, v, sp, gidx, stored, &mut slice, err) };
                if !status.is_ok() {
                    break;
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_f2a_sbld_ref_append(k, gidx, slice) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { close_ref(b, v, k, err) };
            if !status.is_ok() {
                break;
            }
        }
        let mut more = false;
        if !owners.pm.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { spm_next_res(&mut owners, &mut ord, &mut more, err) };
            if !status.is_ok() {
                break;
            }
        }
        if !more {
            break;
        }
    }

    if status.is_ok()
        && single
        && !cube_read
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        && unsafe { em_want(v, gidx) }
        && sbld_em_in_shard(sp, h.member.min)
    {
        status =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { em_fold_granule(v, sp, src, gidx, h, ptr::null(), u8::from(all_excl), err) };
    }
    if have_remapped {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_scube_free(remapped.as_mut_ptr()) };
    }
    status
}
