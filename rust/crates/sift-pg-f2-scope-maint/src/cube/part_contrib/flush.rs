use super::*;
use sift_pg_base::zero::FromZeros;
pub(super) unsafe fn pcw_pools_fields(
    p: *mut c_void,
) -> (*mut c_void, *mut c_void, *mut c_void, *mut c_void) {
    let (mut blob, mut dir, mut sort) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let mut budget = ptr::null_mut();
    unsafe { sift_f2a_pcw_pools_fields(p.cast(), &mut blob, &mut dir, &mut sort, &mut budget) };
    (blob, dir, sort, budget)
}
pub(crate) unsafe fn sift_rs_f2a_pcw_copy_key_filtered(
    w: *mut SiftPartContribWriterC,
    dst_ord: u32,
    src: *const SiftScopeMetaC,
    src_root: *const SiftScopeL2RootC,
    src_ord: u32,
    skip_parts: *const u64,
    nskip: u32,
    cur: *mut SiftPcontribCursorC,
    skip_single_part: bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if !is_part_aligned(src) || src_root.is_null() {
            return SiftStatus::Ok;
        }
        sift_f2a_phase_visit_pcontrib(6);
        let (mut blob_sec, mut dir_off, mut is_v3, mut lo) = (ptr::null(), 0u64, false, 0u32);
        let mut hi = 0u32;
        if !cur.is_null() {
            crate::try_status!(crate::status_of(
                err,
                pcontrib_cursor_span(
                    &mut *cur,
                    src_ord,
                    &mut blob_sec,
                    &mut dir_off,
                    &mut is_v3,
                    &mut lo,
                    &mut hi
                )
            ));
        } else {
            let (bs_v, doff, v3, l, h) =
                match crate::f2::cube::native_v3_read::v3_contrib_span_info(src, src_ord, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            blob_sec = bs_v;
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
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_pcontrib_single_part_id(src, src_root, &mut pid)
            ));
            if pid == 0 {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope part contrib: missing partition id for single-part key",
                );
            }
            if sift_u64_in_sorted(skip_parts, nskip, pid) {
                return SiftStatus::Ok;
            }
            let mut buf = crate::f2::cube::stringinfo_new(1024);
            let mut ok = false;
            let st = crate::status_of(
                err,
                sift_rs_f2a_pcontrib_encode_l2(
                    src,
                    src_root,
                    src_ord,
                    ptr::from_mut(&mut buf).cast::<c_void>(),
                    &mut ok,
                ),
            );
            let mut st2 = st;
            if st2.is_ok() {
                if !ok {
                    st2 = set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope part contrib: failed to encode single-part L2 cube",
                    );
                } else {
                    st2 = crate::status_of(
                        err,
                        sift_rs_f2a_pcw_add_bytes(w, dst_ord, pid, buf.data, buf.len as u32),
                    );
                }
            }
            pfree(buf.data);
            return st2;
        }
        for i in lo..hi {
            let (mut pid, mut cube_off, mut cube_len) = (0u64, 0u64, 0u32);
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_v3_contrib_entry_at(
                    src,
                    is_v3,
                    dir_off,
                    i,
                    &mut pid,
                    &mut cube_off,
                    &mut cube_len
                )
            ));
            if !sift_u64_in_sorted(skip_parts, nskip, pid) {
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_pcw_copy_section(w, dst_ord, pid, blob_sec, cube_off, cube_len)
                ));
            }
        }
        SiftStatus::Ok
    })
}
unsafe fn pcw_sorted_at(
    sorted: &SiftScopeSectionC,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<SiftScopePartContribEntryC, SiftStatus> {
    let mut e = SiftScopePartContribEntryC::default();
    let esz = size_of::<SiftScopePartContribEntryC>() as u64;
    crate::check_status(unsafe {
        crate::status_of(
            err,
            sift_f2a_bytes_read(
                ptr::from_ref(sorted),
                u64::from(i) * esz,
                esz,
                (ptr::from_mut(&mut e).cast::<c_void>()).cast(),
            ),
        )
    })?;
    Ok(e)
}
unsafe fn pcw_key_span(
    sorted: &SiftScopeSectionC,
    n: u32,
    mut i: u32,
    multi: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let first = pcw_sorted_at(sorted, i, err)?;
        *multi = false;
        i += 1;
        while i < n {
            let e = pcw_sorted_at(sorted, i, err)?;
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
}
unsafe fn pcw_merge_group(
    dst: *mut crate::cube::abi::SiftScopePoolC,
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
    unsafe {
        let old_cx = sift_f2a_mcxt_switch(merge_cx);
        let first = match pcw_sorted_at(sorted, g_lo, err) {
            Ok(v) => v,
            Err(st) => {
                sift_f2a_mcxt_switch(old_cx);
                return st;
            }
        };
        let off = sift_f2a_scpool_len(dst);
        let mut all: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let mut months: SiftScopeMonthTableC = FromZeros::new_zeroed();
        let mut excl: *mut SiftKeyExclC = ptr::null_mut();
        let st = crate::status_of(err, scube_init_inner(&raw mut all, shape));
        if !st.is_ok() {
            sift_f2a_mcxt_switch(old_cx);
            sift_f2a_mcxt_reset(merge_cx);
            return st;
        }
        sift_f2a_phase_visit_pcontrib(7);
        sift_smonth_init(&raw mut months);
        let (all, months) = (&mut all, &mut months);
        for i in g_lo..g_hi {
            let e = match pcw_sorted_at(sorted, i, err) {
                Ok(v) => v,
                Err(st) => {
                    sift_f2a_mcxt_switch(old_cx);
                    sift_f2a_mcxt_reset(merge_cx);
                    return st;
                }
            };
            let (mut owned, mut bytes) = (ptr::null_mut(), ptr::null());
            let st = crate::status_of(
                err,
                sift_f2a_bytes_view(
                    ptr::from_ref(src_sec),
                    e.cube_off,
                    u64::from(e.cube_len),
                    &mut owned,
                    &mut bytes,
                ),
            );
            if !st.is_ok() {
                sift_f2a_mcxt_switch(old_cx);
                sift_f2a_mcxt_reset(merge_cx);
                return st;
            }
            let mut ok = false;
            let st = crate::status_of(
                err,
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
                ),
            );
            pfree(owned);
            if !st.is_ok() || !ok {
                sift_f2a_mcxt_switch(old_cx);
                sift_f2a_mcxt_reset(merge_cx);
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
        let mut buf = crate::f2::cube::stringinfo_new(1024);
        let st = crate::status_of(
            err,
            sift_rs_f2a_pcontrib_encode_state(
                all,
                months,
                &mut excl,
                ptr::from_mut(&mut buf).cast::<c_void>(),
            ),
        );
        if !st.is_ok() {
            sift_f2a_mcxt_switch(old_cx);
            sift_f2a_mcxt_reset(merge_cx);
            return st;
        }
        let st = crate::status_of(
            err,
            sift_f2a_scpool_append(
                dst,
                buf.data.cast::<c_void>().cast_const().cast(),
                buf.len as u64,
            ),
        );
        sift_f2a_mcxt_switch(old_cx);
        sift_f2a_mcxt_reset(merge_cx);
        crate::try_status!(st);
        *out_entry = SiftScopePartContribEntryC {
            key_ord: first.key_ord,
            cube_len: buf.len as u32,
            part_id: first.part_id,
            cube_off: off,
        };
        SiftStatus::Ok
    }
}
unsafe fn pcw_append_dir_and_seal(
    blob: *mut SiftScopePoolC,
    dir: *mut SiftScopePoolC,
    nentries: u32,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dir_off = sift_f2a_scpool_len(blob.cast());
        let hdr = SiftScopePartContribHdrC {
            magic: SIFT_PART_CONTRIB_MAGIC,
            nentries,
            dir_off,
        };
        let mut dir_sec = crate::f2::cube::empty_section();
        sift_f2a_scpool_section(dir.cast(), &mut dir_sec);
        let mut st = crate::status_of(
            err,
            sift_f2a_scpool_append_section(
                blob.cast(),
                ptr::from_ref(&dir_sec).cast(),
                0,
                dir_sec.len,
            ),
        );
        if st.is_ok() {
            st = crate::status_of(
                err,
                sift_f2a_scpool_append(
                    blob.cast(),
                    ptr::from_ref(&hdr).cast(),
                    size_of::<SiftScopePartContribHdrC>() as u64,
                ),
            );
        }
        if st.is_ok() {
            st = crate::status_of(err, sift_f2a_scpool_seal(blob.cast()));
        }
        if st.is_ok() {
            sift_f2a_scpool_section(blob.cast(), out_sec);
        }
        st
    }
}

pub unsafe fn sift_rs_f2a_pcw_finish(
    w: *mut SiftPartContribWriterC,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    drop_single_part: bool,
    out_sec: *mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let wr = {
            ptr::write_bytes(out_sec, 0, 1);
            &mut *w
        };
        if !wr.inited || wr.nentries == 0 {
            return SiftStatus::Ok;
        }
        sift_f2a_phase_visit_pcontrib(8);
        let (old_cx, old_p) = (wr.own_cx, wr.p);
        let (old_blob, old_dir, old_sort, sort_budget) = pcw_pools_fields(old_p);
        let mut ost = sift_f2_cube::pcontrib_order::PcontribOrderState::from_pad(wr.pad);
        let plan = ost.finish_plan(wr.nentries, drop_single_part);
        if plan == sift_f2_cube::pcontrib_order::PcontribFinishPlan::ZeroCopyInPlace {
            crate::try_status!(crate::status_of(err, sift_f2a_scpool_seal(old_dir.cast())));
            let st =
                pcw_append_dir_and_seal(old_blob.cast(), old_dir.cast(), wr.nentries, out_sec, err);
            let st_close = crate::status_of(err, sift_f2a_scpool_close(old_dir.cast(), false));
            ost.set_dir_inited(false);
            wr.pad = ost.to_pad();
            crate::try_status!(st);
            return st_close;
        }
        let mut sorted = crate::f2::cube::empty_section();
        let used_sorted_dir =
            plan == sift_f2_cube::pcontrib_order::PcontribFinishPlan::SortedCompact;
        if used_sorted_dir {
            crate::try_status!(crate::status_of(err, sift_f2a_scpool_seal(old_dir.cast())));
            sift_f2a_scpool_section(old_dir.cast(), &mut sorted);
        } else {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scsort_finish(old_sort, &mut sorted)
            ));
        }
        let n = (sorted.len / (size_of::<SiftScopePartContribEntryC>() as u64)) as u32;
        let mut pool_sec = crate::f2::cube::empty_section();
        sift_f2a_scpool_section(old_blob.cast(), &mut pool_sec);
        let (mut dst_cx, mut dst_p) = (ptr::null_mut(), ptr::null_mut());
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_pcw_pools_create(
                wr.cx,
                wr.pool_inline,
                sort_budget.cast::<SiftScopePoolBudgetC>(),
                &mut dst_cx,
                &mut dst_p
            )
        ));
        let (dst_blob, dst_dir, _dst_sort, _dst_budget) = pcw_pools_fields(dst_p);
        (*dst_blob.cast::<SiftScopePoolC>()).borrow_source =
            (*old_blob.cast::<SiftScopePoolC>()).borrow_source;
        let out_dir = if used_sorted_dir { dst_dir } else { old_dir };
        let out_dir_cx = if used_sorted_dir { dst_cx } else { old_cx };
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_scpool_init(out_dir, out_dir_cx, wr.pool_inline)
        ));
        sift_f2a_scpool_attach_budget(out_dir.cast(), sort_budget);
        let mut merge_cx = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_allocset_exact_create(old_cx, c"scope pcontrib merge".as_ptr(), &mut merge_cx)
        ));
        let (mut out_n, mut i) = (0u32, 0u32);
        while i < n {
            let mut multi = false;
            let end =
                sift_pg_base::try_status!(value, pcw_key_span(&sorted, n, i, &mut multi, err));
            if drop_single_part && !multi {
                i = end;
            }
            while i < end {
                let mut e = sift_pg_base::try_status!(value, pcw_sorted_at(&sorted, i, err));
                let mut next = i + 1;
                while next < end {
                    let en = sift_pg_base::try_status!(value, pcw_sorted_at(&sorted, next, err));
                    if en.part_id != e.part_id {
                        break;
                    }
                    next += 1;
                }
                if next == i + 1 {
                    let off = sift_f2a_scpool_len(dst_blob.cast());
                    let mut borrowed = false;
                    crate::try_status!(crate::status_of(
                        err,
                        sift_rs_f2a_scpool_borrow(
                            dst_blob.cast(),
                            &pool_sec,
                            e.cube_off,
                            u64::from(e.cube_len),
                            &mut borrowed,
                        )
                    ));
                    if !borrowed {
                        crate::try_status!(crate::status_of(
                            err,
                            sift_f2a_scpool_append_section(
                                dst_blob.cast(),
                                ptr::from_ref(&pool_sec).cast(),
                                e.cube_off,
                                u64::from(e.cube_len),
                            )
                        ));
                    }
                    e.cube_off = off;
                } else {
                    crate::try_status!(pcw_merge_group(
                        dst_blob.cast(),
                        &pool_sec,
                        &sorted,
                        i,
                        next,
                        shape,
                        has_time,
                        dual_excl,
                        merge_cx,
                        &mut e,
                        err
                    ));
                }
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_scpool_append(
                        out_dir.cast(),
                        ptr::from_ref(&e).cast(),
                        size_of::<SiftScopePartContribEntryC>() as u64,
                    )
                ));
                out_n += 1;
                i = next;
            }
        }
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_scpool_close(old_blob.cast(), false)
        ));
        if used_sorted_dir {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scpool_close(old_dir.cast(), false)
            ));
        }
        crate::try_status!(crate::status_of(err, sift_f2a_scsort_close(old_sort)));
        wr.p = dst_p;
        wr.own_cx = dst_cx;
        wr.pad = [0; 3];
        if out_n > 0 {
            crate::try_status!(pcw_append_dir_and_seal(
                dst_blob.cast(),
                out_dir.cast(),
                out_n,
                out_sec,
                err
            ));
        }
        let st = crate::status_of(err, sift_f2a_scpool_close(out_dir.cast(), false));
        sift_f2a_mcxt_delete(old_cx);
        st
    })
}
pub unsafe fn sift_rs_f2a_sbld_pcontrib_flush_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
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
        } = super::fold::sbld_pcontrib_info(b);
        let kr = &mut *k;
        let has_excl = !kr.excl.is_null() && { (*kr.excl).all.row_count > 0 };
        if !track || kr.open_part_id == 0 {
            return SiftStatus::Ok;
        }
        if kr.l2_all.row_count == 0 && !has_excl {
            return SiftStatus::Ok;
        }
        if !(*pcw).inited {
            let plim = if sift_f2a_temp_file_limit() == 0 {
                l1pool_limit
            } else {
                l1pool_limit.min(u64::from(SIFT_SCOPE_SPILL_BLK))
            };
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_pcw_init_budget(pcw, run_cx, plim, pool_budget)
            ));
        }
        sift_smonth_sort(&kr.l2_months);
        if has_excl {
            sift_smonth_sort(&(*kr.excl).months);
        }
        let mut buf = crate::f2::cube::stringinfo_new(1024);
        let (ex_all, ex_mo) = if has_excl {
            let ex = &*kr.excl;
            (ptr::from_ref(&ex.all), ptr::from_ref(&ex.months))
        } else {
            (ptr::null(), ptr::null())
        };
        let st = crate::status_of(
            err,
            sift_rs_f2a_pcontrib_encode(
                &kr.l2_all,
                &kr.l2_months,
                ptr::null(),
                ex_all,
                ex_mo,
                ptr::null(),
                ptr::from_mut(&mut buf).cast::<c_void>(),
            ),
        );
        if !st.is_ok() {
            pfree(buf.data);
            return st;
        }
        let st = crate::status_of(
            err,
            sift_rs_f2a_pcw_add_bytes(pcw, kr.ord, kr.open_part_id, buf.data, buf.len as u32),
        );
        pfree(buf.data);
        crate::try_status!(st);
        sift_scube_free(&mut kr.l2_all);
        crate::try_status!(crate::status_of(
            err,
            scube_init_inner(&mut kr.l2_all, shape)
        ));
        sift_smonth_free(&mut kr.l2_months);
        sift_smonth_init(&mut kr.l2_months);
        if !kr.excl.is_null() {
            let ex = &mut *kr.excl;
            sift_scube_free(&mut ex.all);
            crate::try_status!(crate::status_of(err, scube_init_inner(&mut ex.all, shape)));
            sift_smonth_free(&mut ex.months);
            sift_smonth_init(&mut ex.months);
            if ex.days.n == 0 && kr.spill_file < 0 {
                sift_scube_free(&mut ex.all);
                sift_smonth_free(&mut ex.months);
                sift_sday_free(&mut ex.days);
                pfree(kr.excl);
                kr.excl = ptr::null_mut();
            }
        }
        kr.pcontrib_flushed = true;
        SiftStatus::Ok
    })
}
