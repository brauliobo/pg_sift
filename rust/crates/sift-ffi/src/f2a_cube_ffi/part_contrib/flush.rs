use super::*;

pub(super) unsafe fn pcw_pools_fields(
    p: *mut c_void,
) -> (*mut c_void, *mut c_void, *mut c_void, *mut c_void) {
    let mut blob = ptr::null_mut();
    let mut dir = ptr::null_mut();
    let mut sort = ptr::null_mut();
    let mut budget = ptr::null_mut();
    // SAFETY: extracts pool/sort pointers from `p`.
    unsafe {
        sift_f2a_pcw_pools_fields(p, &mut blob, &mut dir, &mut sort, &mut budget);
    }
    (blob, dir, sort, budget)
}

/// FFI entrypoint for `sift_pcw_copy_key_filtered`.
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pcw_copy_key_filtered(
    w: *mut SiftPartContribWriterC,
    dst_ord: u32,
    src: *const SiftScopeMetaC,
    src_root: *const SiftScopeL2RootC,
    src_ord: u32,
    skip_parts: *const u64,
    nskip: u32,
    cur: *mut SiftPcontribCursorC,
    skip_single_part: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !is_part_aligned(src) || src_root.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(6) };
    let mut blob_sec: *const SiftScopeSectionC = ptr::null();
    let mut dir_off = 0u64;
    let mut is_v3 = false;
    let mut lo = 0u32;
    let mut hi = 0u32;
    if !cur.is_null() {
        // SAFETY: advances streaming cursor.
        crate::try_status!(unsafe {
            pcontrib_cursor_span(
                &mut *cur,
                src_ord,
                &mut blob_sec,
                &mut dir_off,
                &mut is_v3,
                &mut lo,
                &mut hi,
                err,
            )
        });
    } else {
        // SAFETY: looks up span via binary search.
        let (bs_v, doff, v3, l, h) = match unsafe {
            crate::f2a_cube_ffi::native_v3_read::v3_contrib_span_info(
                src.cast::<c_void>(),
                src_ord,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        blob_sec = bs_v.cast::<SiftScopeSectionC>();
        dir_off = doff;
        is_v3 = v3;
        lo = l;
        hi = h;
    }
    if lo == hi {
        if skip_single_part {
            return SiftStatus::Ok;
        }
        let mut pid = 0u64;
        // SAFETY: resolves single partition id.
        crate::try_status!(unsafe {
            sift_rs_f2a_pcontrib_single_part_id(src.cast::<c_void>(), src_root, &mut pid, err)
        });
        // SAFETY: checks if `pid` is skipped.
        if pid == 0 || unsafe { sift_u64_in_sorted(skip_parts, nskip, pid) } {
            return SiftStatus::Ok;
        }
        // SAFETY: allocates StringInfo buffer.
        let mut buf = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
        let mut ok = false;
        // SAFETY: encodes L2 root into `buf`.
        let st = unsafe {
            sift_rs_f2a_pcontrib_encode_l2(
                src.cast::<c_void>(),
                src_root,
                src_ord,
                ptr::from_mut(&mut buf).cast::<c_void>(),
                &mut ok,
                err,
            )
        };
        let mut st2 = st;
        if st2.is_ok() && ok {
            // SAFETY: adds encoded bytes to `w`.
            st2 = unsafe {
                sift_rs_f2a_pcw_add_bytes(w, dst_ord, pid, buf.data, buf.len as u32, err)
            };
        }
        // SAFETY: frees `buf.data`.
        unsafe { pfree(buf.data.cast::<c_void>()) };
        return st2;
    }
    for i in lo..hi {
        let mut pid = 0u64;
        let mut cube_off = 0u64;
        let mut cube_len = 0u32;
        // SAFETY: reads contribution entry.
        crate::try_status!(unsafe {
            sift_rs_f2a_v3_contrib_entry_at(
                src.cast::<c_void>(),
                is_v3,
                dir_off,
                i,
                &mut pid,
                &mut cube_off,
                &mut cube_len,
                err,
            )
        });
        // SAFETY: copies entry if not skipped.
        if !unsafe { sift_u64_in_sorted(skip_parts, nskip, pid) } {
            // SAFETY: copies contribution bytes into `w`.
            crate::try_status!(unsafe {
                sift_rs_f2a_pcw_copy_section(w, dst_ord, pid, blob_sec, cube_off, cube_len, err)
            });
        }
    }
    SiftStatus::Ok
}

unsafe fn pcw_sorted_at(
    sorted: &SiftScopeSectionC,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<SiftScopePartContribEntryC, SiftStatus> {
    let mut e = SiftScopePartContribEntryC::default();
    let esz = size_of::<SiftScopePartContribEntryC>() as u64;
    // SAFETY: reads sorted entry `i`.
    let st = unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(sorted).cast::<c_void>(),
            u64::from(i) * esz,
            esz,
            ptr::from_mut(&mut e).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(e)
}

unsafe fn pcw_key_span(
    sorted: &SiftScopeSectionC,
    n: u32,
    mut i: u32,
    multi: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: reads first entry.
    let first = unsafe { pcw_sorted_at(sorted, i, err)? };
    *multi = false;
    i += 1;
    while i < n {
        // SAFETY: reads entry `i`.
        let e = unsafe { pcw_sorted_at(sorted, i, err)? };
        if e.key_ord != first.key_ord {
            break;
        }
        if e.part_id != first.part_id {
            *multi = true;
        }
        i += 1;
    }
    Ok(i)
}

#[allow(clippy::too_many_arguments)]
unsafe fn pcw_merge_group(
    dst: *mut c_void,
    src_sec: &SiftScopeSectionC,
    sorted: &SiftScopeSectionC,
    g_lo: u32,
    g_hi: u32,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    merge_cx: *mut HostMemCtx,
    out_entry: &mut SiftScopePartContribEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `merge_cx` for temporary allocations.
    let old_cx = unsafe { sift_f2a_mcxt_switch(merge_cx) };
    // SAFETY: reads first entry and pool offset.
    let first = match unsafe { pcw_sorted_at(sorted, g_lo, err) } {
        Ok(v) => v,
        Err(st) => {
            // SAFETY: restores context.
            unsafe { sift_f2a_mcxt_switch(old_cx) };
            return st;
        }
    };
    // SAFETY: reads dst pool length.
    let off = unsafe { sift_f2a_scpool_len(dst) };
    let mut all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut months = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut excl: *mut SiftKeyExclC = ptr::null_mut();
    // SAFETY: initializes `all` and `months`.
    let st = unsafe { scube_init_inner(all.as_mut_ptr(), shape, err) };
    if !st.is_ok() {
        // SAFETY: restores context and resets `merge_cx`.
        unsafe {
            sift_f2a_mcxt_switch(old_cx);
            sift_f2a_mcxt_reset(merge_cx);
        }
        return st;
    }
    // SAFETY: records phase visit and initializes `months`.
    unsafe {
        sift_f2a_phase_visit_pcontrib(7);
        sift_smonth_init(months.as_mut_ptr());
    }
    // SAFETY: initialized above.
    let (all, months) = unsafe { (all.assume_init_mut(), months.assume_init_mut()) };
    for i in g_lo..g_hi {
        // SAFETY: reads entry `i`.
        let e = match unsafe { pcw_sorted_at(sorted, i, err) } {
            Ok(v) => v,
            Err(st) => {
                // SAFETY: restores context and resets `merge_cx`.
                unsafe {
                    sift_f2a_mcxt_switch(old_cx);
                    sift_f2a_mcxt_reset(merge_cx);
                }
                return st;
            }
        };
        let mut owned: *mut c_char = ptr::null_mut();
        let mut bytes: *const c_char = ptr::null();
        // SAFETY: views blob bytes.
        let st = unsafe {
            sift_f2a_bytes_view(
                ptr::from_ref(src_sec).cast::<c_void>(),
                e.cube_off,
                u64::from(e.cube_len),
                &mut owned,
                &mut bytes,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: restores context and resets `merge_cx`.
            unsafe {
                sift_f2a_mcxt_switch(old_cx);
                sift_f2a_mcxt_reset(merge_cx);
            }
            return st;
        }
        let mut ok = false;
        // SAFETY: folds blob.
        let st = unsafe {
            sift_rs_f2a_pcontrib_fold_blob(
                bytes,
                e.cube_len,
                shape,
                has_time,
                dual_excl,
                all,
                months,
                ptr::null_mut(),
                &mut excl,
                &mut ok,
                err,
            )
        };
        // SAFETY: frees view copy.
        unsafe { pfree(owned.cast::<c_void>()) };
        if !st.is_ok() || !ok {
            // SAFETY: restores context and resets `merge_cx`.
            unsafe {
                sift_f2a_mcxt_switch(old_cx);
                sift_f2a_mcxt_reset(merge_cx);
            }
            return if !st.is_ok() {
                st
            } else {
                set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope part contrib: damaged contribution blob",
                )
            };
        }
    }

    // SAFETY: allocates StringInfo buffer.
    let mut buf = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    // SAFETY: encodes merged state.
    let st = unsafe {
        sift_rs_f2a_pcontrib_encode_state(
            all,
            months,
            &mut excl,
            ptr::from_mut(&mut buf).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: restores context and resets `merge_cx`.
        unsafe {
            sift_f2a_mcxt_switch(old_cx);
            sift_f2a_mcxt_reset(merge_cx);
        }
        return st;
    }
    // SAFETY: appends merged blob into `dst`.
    let st = unsafe { sift_f2a_scpool_append(dst, buf.data.cast::<c_void>(), buf.len as u64, err) };
    // SAFETY: restores context and resets `merge_cx`.
    unsafe {
        sift_f2a_mcxt_switch(old_cx);
        sift_f2a_mcxt_reset(merge_cx);
    }
    crate::try_status!(st);
    *out_entry = SiftScopePartContribEntryC {
        key_ord: first.key_ord,
        cube_len: buf.len as u32,
        part_id: first.part_id,
        cube_off: off,
    };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pcw_finish`.
///
/// # Safety
/// `w` and `out_sec` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcw_finish(
    w: *mut SiftPartContribWriterC,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    drop_single_part: bool,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `*out_sec` and borrows `w`.
    let wr = unsafe {
        ptr::write_bytes(out_sec, 0, 1);
        &mut *w
    };
    if !wr.inited || wr.nentries == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(8) };

    let old_cx = wr.own_cx;
    let old_p = wr.p;
    // SAFETY: extracts pool/sort pointers from `old_p`.
    let (old_blob, old_dir, old_sort, sort_budget) = unsafe { pcw_pools_fields(old_p) };

    let mut sorted = crate::f2a_cube_ffi::empty_section();
    // SAFETY: finishes sorting entries.
    crate::try_status!(unsafe { sift_f2a_scsort_finish(old_sort, &mut sorted, err) });
    let n = (sorted.len / (size_of::<SiftScopePartContribEntryC>() as u64)) as u32;
    let mut pool_sec = crate::f2a_cube_ffi::empty_section();
    // SAFETY: gets section view of `old_blob`.
    unsafe { sift_f2a_scpool_section(old_blob, &mut pool_sec) };

    let mut dst_cx = ptr::null_mut();
    let mut dst_p = ptr::null_mut();
    // SAFETY: allocates destination pools context (blob_pool initialized inside).
    crate::try_status!(unsafe {
        sift_f2a_pcw_pools_create(
            wr.cx,
            wr.pool_inline,
            sort_budget.cast::<SiftScopePoolBudgetC>(),
            &mut dst_cx,
            &mut dst_p,
            err,
        )
    });
    // SAFETY: gets `dst_p` fields.
    let (dst_blob, _dst_dir, _dst_sort, _dst_budget) = unsafe { pcw_pools_fields(dst_p) };
    // SAFETY: initializes `old_dir`.
    crate::try_status!(unsafe { sift_f2a_scpool_init(old_dir, old_cx, wr.pool_inline, err) });
    // SAFETY: attaches budget to `old_dir`.
    unsafe { sift_f2a_scpool_attach_budget(old_dir, sort_budget) };

    let mut merge_cx = ptr::null_mut();
    // SAFETY: creates temporary merge context.
    crate::try_status!(unsafe {
        sift_f2a_allocset_exact_create(old_cx, c"scope pcontrib merge".as_ptr(), &mut merge_cx, err)
    });

    let mut out_n = 0u32;
    let mut i = 0u32;
    while i < n {
        let mut multi = false;
        // SAFETY: scans span of entries for key at `i`.
        let end = match unsafe { pcw_key_span(&sorted, n, i, &mut multi, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if drop_single_part && !multi {
            i = end;
        }
        while i < end {
            // SAFETY: reads entry `i`.
            let mut e = match unsafe { pcw_sorted_at(&sorted, i, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut next = i + 1;
            while next < end {
                // SAFETY: reads entry `next`.
                let en = match unsafe { pcw_sorted_at(&sorted, next, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if en.part_id != e.part_id {
                    break;
                }
                next += 1;
            }
            if next == i + 1 {
                // SAFETY: copies single contribution verbatim.
                let off = unsafe { sift_f2a_scpool_len(dst_blob) };
                // SAFETY: streams bytes from `pool_sec` to `dst_blob`.
                crate::try_status!(unsafe {
                    sift_f2a_scpool_append_section(
                        dst_blob,
                        ptr::from_ref(&pool_sec).cast::<c_void>(),
                        e.cube_off,
                        u64::from(e.cube_len),
                        err,
                    )
                });
                e.cube_off = off;
            } else {
                // SAFETY: merges duplicate `(key_ord, part_id)` contributions.
                crate::try_status!(unsafe {
                    pcw_merge_group(
                        dst_blob, &pool_sec, &sorted, i, next, shape, has_time, dual_excl,
                        merge_cx, &mut e, err,
                    )
                });
            }
            // SAFETY: appends directory entry to `old_dir`.
            crate::try_status!(unsafe {
                sift_f2a_scpool_append(
                    old_dir,
                    ptr::from_ref(&e).cast::<c_void>(),
                    size_of::<SiftScopePartContribEntryC>() as u64,
                    err,
                )
            });
            out_n += 1;
            i = next;
        }
    }

    // SAFETY: closes old blob pool & entry sort, swaps writer to `dst_p`/`dst_cx`.
    crate::try_status!(unsafe { sift_f2a_scpool_close(old_blob, false, err) });
    // SAFETY: closes `old_sort`.
    crate::try_status!(unsafe { sift_f2a_scsort_close(old_sort, err) });
    wr.p = dst_p;
    wr.own_cx = dst_cx;

    if out_n > 0 {
        // SAFETY: reads final blob length for directory offset.
        let dir_off = unsafe { sift_f2a_scpool_len(dst_blob) };
        let hdr = SiftScopePartContribHdrC {
            magic: SIFT_PART_CONTRIB_MAGIC,
            nentries: out_n,
            dir_off,
        };
        let mut dir_sec = crate::f2a_cube_ffi::empty_section();
        // SAFETY: gets section view of `old_dir`.
        unsafe { sift_f2a_scpool_section(old_dir, &mut dir_sec) };
        // SAFETY: appends directory section and header, seals `dst_blob`, and exposes section.
        let st = unsafe {
            let mut st = sift_f2a_scpool_append_section(
                dst_blob,
                ptr::from_ref(&dir_sec).cast::<c_void>(),
                0,
                dir_sec.len,
                err,
            );
            if st.is_ok() {
                st = sift_f2a_scpool_append(
                    dst_blob,
                    ptr::from_ref(&hdr).cast::<c_void>(),
                    size_of::<SiftScopePartContribHdrC>() as u64,
                    err,
                );
            }
            if st.is_ok() {
                st = sift_f2a_scpool_seal(dst_blob, err);
            }
            if st.is_ok() {
                sift_f2a_scpool_section(dst_blob, out_sec);
            }
            st
        };
        crate::try_status!(st);
    }
    // SAFETY: closes `old_dir` and deletes `old_cx`.
    let st = unsafe { sift_f2a_scpool_close(old_dir, false, err) };
    // SAFETY: deletes `old_cx`.
    unsafe { sift_f2a_mcxt_delete(old_cx) };
    st
}

/// FFI entrypoint for `sift_sbld_pcontrib_flush_key`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_pcontrib_flush_key(
    b: *mut c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `SiftScopeBuild` pcontrib state.
    let super::fold::SbldPcontribInfo {
        track,
        shape,
        time_leaf: _,
        flags: _,
        run_cx,
        acc_cx: _,
        l1pool_limit,
        pool_budget,
        pcw,
        ..
    } = unsafe { super::fold::sbld_pcontrib_info(b) };
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    let has_excl = !kr.excl.is_null() && {
        // SAFETY: `kr.excl` is non-null.
        unsafe { (*kr.excl).all.row_count > 0 }
    };
    if !track || kr.open_part_id == 0 {
        return SiftStatus::Ok;
    }
    if kr.l2_all.row_count == 0 && !has_excl {
        return SiftStatus::Ok;
    }
    // SAFETY: `pcw` is valid.
    if !unsafe { (*pcw).inited } {
        // SAFETY: checks `temp_file_limit`.
        let plim = if unsafe { sift_f2a_temp_file_limit() } == 0 {
            l1pool_limit
        } else {
            l1pool_limit.min(u64::from(SIFT_SCOPE_SPILL_BLK))
        };
        // SAFETY: initializes `b->pcw`.
        crate::try_status!(unsafe {
            sift_rs_f2a_pcw_init_budget(pcw, run_cx, plim, pool_budget, err)
        });
    }
    // SAFETY: sorts `l2_months` (and excl months).
    unsafe {
        sift_smonth_sort(&kr.l2_months);
        if has_excl {
            sift_smonth_sort(&(*kr.excl).months);
        }
    }
    // SAFETY: allocates StringInfo buffer.
    let mut buf = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    let (ex_all, ex_mo) = if has_excl {
        // SAFETY: `kr.excl` is non-null.
        let ex = unsafe { &*kr.excl };
        (ptr::from_ref(&ex.all), ptr::from_ref(&ex.months))
    } else {
        (ptr::null(), ptr::null())
    };
    // SAFETY: encodes partition contribution (without days).
    let st = unsafe {
        sift_rs_f2a_pcontrib_encode(
            &kr.l2_all,
            &kr.l2_months,
            ptr::null(),
            ex_all,
            ex_mo,
            ptr::null(),
            ptr::from_mut(&mut buf).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees `buf.data`.
        unsafe { pfree(buf.data.cast::<c_void>()) };
        return st;
    }
    // SAFETY: adds bytes to `b->pcw`.
    let st = unsafe {
        sift_rs_f2a_pcw_add_bytes(pcw, kr.ord, kr.open_part_id, buf.data, buf.len as u32, err)
    };
    // SAFETY: frees `buf.data`.
    unsafe { pfree(buf.data.cast::<c_void>()) };
    crate::try_status!(st);

    // SAFETY: resets `l2_all` and `l2_months` for the next partition.
    unsafe { sift_scube_free(&mut kr.l2_all) };
    // SAFETY: re-initializes `l2_all`.
    crate::try_status!(unsafe { scube_init_inner(&mut kr.l2_all, shape, err) });
    // SAFETY: resets `l2_months`.
    unsafe {
        sift_smonth_free(&mut kr.l2_months);
        sift_smonth_init(&mut kr.l2_months);
    }
    if !kr.excl.is_null() {
        // SAFETY: resets `excl->all` and `excl->months`.
        let ex = unsafe { &mut *kr.excl };
        // SAFETY: frees `ex.all`.
        unsafe { sift_scube_free(&mut ex.all) };
        // SAFETY: re-initializes `ex.all`.
        crate::try_status!(unsafe { scube_init_inner(&mut ex.all, shape, err) });
        // SAFETY: resets `ex.months`.
        unsafe {
            sift_smonth_free(&mut ex.months);
            sift_smonth_init(&mut ex.months);
        }
        if ex.days.n == 0 && kr.spill_file < 0 {
            // SAFETY: frees now-empty `kr.excl`.
            unsafe {
                sift_scube_free(&mut ex.all);
                sift_smonth_free(&mut ex.months);
                sift_sday_free(&mut ex.days);
                pfree(kr.excl.cast::<c_void>());
            }
            kr.excl = ptr::null_mut();
        }
    }
    kr.pcontrib_flushed = true;
    SiftStatus::Ok
}
