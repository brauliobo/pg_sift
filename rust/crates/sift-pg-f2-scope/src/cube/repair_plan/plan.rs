use super::*;

unsafe fn sub_months_dsets_exact(
    months: &mut crate::f2::cube::abi::SiftScopeMonthTableC,
    gone: *const SiftDsetGoneC,
    part_id: u64,
    dsets: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut rem = 0u32;
        for i in 0..(months.n as usize) {
            let mut ml = SiftScopeSubLossC {
                dsets,
                ..Default::default()
            };
            let me = &mut *months.e.add(i);
            let st = sub_cube_dsets_exact(&mut me.cube, gone, me.month_id, part_id, &mut ml, err);
            if !st.is_ok() {
                return Err(st);
            }
            rem |= ml.dsets;
        }
        Ok(rem)
    }
}

/// FFI entrypoint for `sift_scope_sub_dsets_exact`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2a_scope_sub_dsets_exact(
    st_in: *mut SiftKeySubStateC,
    gone: *const SiftDsetGoneC,
    part_id: u64,
    loss_all: *mut SiftScopeSubLossC,
    loss_mo: *mut SiftScopeSubLossC,
    loss_ex: *mut SiftScopeSubLossC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sr, la, lm, le) = (&mut *st_in, &mut *loss_all, &mut *loss_mo, &mut *loss_ex);
        crate::try_status!(sub_cube_dsets_exact(
            &mut sr.all,
            gone,
            SIFT_SCOPE_NO_MONTH,
            part_id,
            la,
            err
        ));
        if sr.has_time && lm.dsets != 0 {
            lm.dsets = match sub_months_dsets_exact(&mut sr.months, gone, part_id, lm.dsets, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        }
        if !sr.excl.is_null() && le.dsets != 0 {
            let ex = &mut *sr.excl;
            let mut el = SiftScopeSubLossC {
                dsets: le.dsets,
                ..Default::default()
            };
            crate::try_status!(sub_cube_dsets_exact(
                &mut ex.all,
                gone,
                SIFT_SCOPE_NO_MONTH,
                part_id,
                &mut el,
                err,
            ));
            let mut rem = el.dsets;
            if sr.has_time {
                rem |= match sub_months_dsets_exact(&mut ex.months, gone, part_id, le.dsets, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            }
            le.dsets = rem;
        }
        SiftStatus::Ok
    }
}

struct PartSubEntry {
    part_id: u64,
    loaded: bool,
    has_days: bool,
    time_all: bool,
    time_mo: bool,
    time_day: bool,
    time_ex: bool,
    loss_all: SiftScopeSubLossC,
    loss_mo: SiftScopeSubLossC,
    loss_day: SiftScopeSubLossC,
    loss_ex: SiftScopeSubLossC,
    st: SiftKeySubStateC,
}

pub(crate) struct PartSubCtx {
    old: *const SiftScopeMetaC,
    blob_sec: *const SiftScopeSectionC,
    dir_off: u64,
    is_v3: bool,
    lo: u32,
    hi: u32,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    null_filt: bool,
    parts: Vec<PartSubEntry>,
}

/// FFI entrypoint for `sift_psub_begin`.
///
/// # Safety
/// `old`, `p`, `l2`, and `out` must be valid.
pub unsafe fn sift_rs_f2a_psub_begin(
    old: *const SiftScopeMetaC,
    p: *const SiftCubeKeyPlanC,
    ord: u32,
    l2: *const SiftKeySubStateC,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p`, `l2`, `out` are valid.
    let (pr, l2r) = unsafe {
        *out = ptr::null_mut();
        (&*p, &*l2)
    };
    if !is_part_aligned(old) || !shape_needs_pcontrib(l2r.shape) || pr.old.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: resolves partition contribution span.
    let (blob_sec, dir_off, is_v3, lo, hi) =
        match unsafe { crate::f2::cube::native_v3_read::v3_contrib_span_info(old, ord, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let ctx = Box::new(PartSubCtx {
        old,
        blob_sec,
        dir_off,
        is_v3,
        lo,
        hi,
        shape: l2r.shape,
        has_time: l2r.has_time,
        dual_excl: l2r.dual_excl,
        null_filt: l2r.null_filt,
        parts: Vec::new(),
    });
    *out = Box::into_raw(ctx).cast::<c_void>();
    SiftStatus::Ok
}

unsafe fn psub_find_or_load(
    ctx: &mut PartSubCtx,
    pid: u64,
    err: *mut SiftErrBuf,
) -> Result<Option<&mut PartSubEntry>, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if let Some(pos) = ctx.parts.iter().position(|e| e.part_id == pid) {
            return Ok(Some(&mut ctx.parts[pos]));
        }
        let zero_st = core::mem::zeroed::<SiftKeySubStateC>();
        let mut entry = PartSubEntry {
            part_id: pid,
            loaded: false,
            has_days: false,
            time_all: false,
            time_mo: false,
            time_day: false,
            time_ex: false,
            loss_all: SiftScopeSubLossC::default(),
            loss_mo: SiftScopeSubLossC::default(),
            loss_day: SiftScopeSubLossC::default(),
            loss_ex: SiftScopeSubLossC::default(),
            st: zero_st,
        };
        if ctx.lo == ctx.hi {
            ctx.parts.push(entry);
            return Ok(ctx.parts.last_mut());
        }
        for i in ctx.lo..ctx.hi {
            let mut ep = 0u64;
            let mut cube_off = 0u64;
            let mut cube_len = 0u32;
            let st = sift_rs_f2a_v3_contrib_entry_at(
                ctx.old,
                ctx.is_v3,
                ctx.dir_off,
                i,
                &mut ep,
                &mut cube_off,
                &mut cube_len,
                err,
            );
            if !st.is_ok() {
                return Err(st);
            }
            if ep != pid {
                continue;
            }
            let bsec = &*ctx.blob_sec;
            if cube_off > bsec.len || u64::from(cube_len) > bsec.len - cube_off {
                return Ok(None);
            }
            crate::check_status(sift_rs_f2a_scope_sub_state_init(
                &mut entry.st,
                ctx.shape,
                ctx.has_time,
                ctx.dual_excl,
                ctx.null_filt,
                err,
            ))?;
            let mut owned = ptr::null_mut();
            let mut bytes = ptr::null();
            let st = sift_f2a_bytes_view(
                ctx.blob_sec,
                cube_off,
                u64::from(cube_len),
                &mut owned,
                &mut bytes,
                err,
            );
            if !st.is_ok() {
                sift_scope_sub_state_free(&mut entry.st);
                return Err(st);
            }
            if (cube_len as usize) >= size_of::<SiftScopePartContribBlobHdrC>() {
                let mut bhdr = SiftScopePartContribBlobHdrC::default();

                ptr::copy_nonoverlapping(
                    bytes.cast::<u8>(),
                    ptr::from_mut(&mut bhdr).cast::<u8>(),
                    size_of::<SiftScopePartContribBlobHdrC>(),
                );

                entry.has_days = bhdr.days_len > 0;
            }
            let mut ok = false;
            let st = sift_rs_f2a_pcontrib_fold_blob(
                bytes,
                cube_len,
                ctx.shape,
                ctx.has_time,
                ctx.dual_excl,
                &mut entry.st.all,
                &mut entry.st.months,
                &mut entry.st.days,
                &mut entry.st.excl,
                &mut ok,
                err,
            );
            pfree(owned);
            if !st.is_ok() || !ok {
                sift_scope_sub_state_free(&mut entry.st);
                if !st.is_ok() {
                    return Err(st);
                }
                return Ok(None);
            }
            entry.loaded = true;
            ctx.parts.push(entry);
            return Ok(ctx.parts.last_mut());
        }
        Ok(None)
    }
}

unsafe fn psub_with_entry(
    ctx_v: *mut PartSubCtx,
    pid: u64,
    n: u32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
    on_loaded: impl FnOnce(&mut PartSubEntry) -> Result<bool, SiftStatus>,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if ctx_v.is_null() || pid == 0 || n == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let ctx = &mut *ctx_v;
        let e = match psub_find_or_load(ctx, pid, err) {
            Ok(Some(v)) => v,
            Ok(None) => {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        };
        let ok = if e.loaded {
            match on_loaded(e) {
                Ok(v) => v,
                Err(st) => return st,
            }
        } else {
            true
        };
        *ok_out = ok;
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_psub_sub_many`.
///
/// # Safety
/// `ctx_v` (or null), `grans`, and `ok_out` must be valid.
pub unsafe fn sift_rs_f2a_psub_sub_many(
    ctx_v: *mut c_void,
    pid: u64,
    grans: *const SiftKeySubStateC,
    ng: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: looks up partition entry and subtracts `grans[..ng]`.
    unsafe {
        psub_with_entry(ctx_v.cast(), pid, ng, &mut *(ok_out), err, |e| {
            for i in 0..(ng as usize) {
                let mut sok = false;
                // SAFETY: subtracts `grans[i]` from partition state.
                crate::check_status(sift_rs_f2a_scope_sub_gran_into(
                    &mut e.st,
                    grans.add(i),
                    &mut e.loss_all,
                    &mut e.time_all,
                    &mut e.loss_mo,
                    &mut e.time_mo,
                    &mut e.loss_day,
                    &mut e.time_day,
                    &mut e.loss_ex,
                    &mut e.time_ex,
                    e.has_days,
                    &mut sok,
                    err,
                ))?;
                if !sok {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}

/// FFI entrypoint for `sift_psub_sub`.
///
/// # Safety
/// `ctx_v`, `g`, and `ok_out` must be valid.
pub unsafe fn sift_rs_f2a_psub_sub(
    ctx_v: *mut c_void,
    pid: u64,
    g: *const SiftKeySubStateC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_f2a_psub_sub_many`.
    unsafe { sift_rs_f2a_psub_sub_many(ctx_v, pid, g, 1, ok_out, err) }
}

/// FFI entrypoint for `sift_scope_add_gran_into`.
///
/// # Safety
/// `dst` and `g` must be valid.
pub unsafe fn sift_rs_f2a_scope_add_gran_into(
    dst: *mut SiftKeySubStateC,
    g: *const SiftKeySubStateC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `dst` and `g` are valid.
    let (dr, gr) = unsafe { (&mut *dst, &*g) };
    // SAFETY: merges `all`.
    let st = unsafe { scube_merge_inner(&mut dr.all, &gr.all, ptr::null(), err) };
    if !st.is_ok() || !dr.has_time {
        return st;
    }
    // SAFETY: merges `months`.
    crate::try_status!(unsafe {
        sift_rs_f2a_smonth_merge(&mut dr.months, dr.shape, &gr.months, ptr::null(), err)
    });
    // SAFETY: merges `days`.
    unsafe { sift_rs_f2a_sday_merge(&mut dr.days, dr.shape, &gr.days, ptr::null(), err) }
}

/// FFI entrypoint for `sift_psub_add_many`.
///
/// # Safety
/// `ctx_v`, `adds`, and `ok_out` must be valid.
pub unsafe fn sift_rs_f2a_psub_add_many(
    ctx_v: *mut c_void,
    pid: u64,
    adds: *const SiftKeySubStateC,
    n: u32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2a_phase_visit_repair_plan();

        psub_with_entry(ctx_v.cast(), pid, n, &mut *(ok_out), err, |e| {
            for i in 0..(n as usize) {
                crate::check_status(sift_rs_f2a_scope_add_gran_into(&mut e.st, adds.add(i), err))?;
            }
            Ok(true)
        })
    }
}

fn psub_has_loss(e: &PartSubEntry) -> bool {
    e.time_all
        || e.time_mo
        || e.time_day
        || e.time_ex
        || sub_loss_any(&e.loss_all)
        || sub_loss_any(&e.loss_mo)
        || sub_loss_any(&e.loss_day)
        || sub_loss_any(&e.loss_ex)
}

/// FFI entrypoint for `sift_psub_finish`.
///
/// # Safety
/// `ctx_v` (or null), `l2`, `p`, and `ok_out` must be valid.
pub(crate) unsafe fn sift_rs_f2a_psub_finish(
    ctx_v: *mut PartSubCtx,
    gone: *const SiftDsetGoneC,
    l2: *const SiftKeySubStateC,
    p: *mut SiftCubeKeyPlanC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if ctx_v.is_null() {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let (ctx, l2r, pr) = (&mut *ctx_v, &*l2, &mut *p);
        if ctx.parts.is_empty() {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let np = ctx.parts.len();
        let mut rparts_vec = Vec::with_capacity(np);
        let mut patched_vec: Vec<SiftPatchedPartContribC> = Vec::with_capacity(np);

        for e in &mut ctx.parts {
            rparts_vec.push(e.part_id);
            if e.loaded {
                if !gone.is_null() {
                    let st = sift_rs_f2a_scope_sub_dsets_exact(
                        &mut e.st,
                        gone,
                        e.part_id,
                        &mut e.loss_all,
                        &mut e.loss_mo,
                        &mut e.loss_ex,
                        err,
                    );
                    if !st.is_ok() {
                        for pc in &patched_vec {
                            pfree(pc.bytes);
                        }
                        return st;
                    }
                }
                if psub_has_loss(e) {
                    for pc in &patched_vec {
                        pfree(pc.bytes);
                    }
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                if e.st.all.row_count == 0 {
                    continue;
                }
                if ctx.has_time {
                    sift_smonth_sort(&e.st.months);
                    if e.has_days {
                        sift_sday_sort(&e.st.days);
                    }
                }
                if !e.st.excl.is_null() {
                    {
                        let ex = &mut *e.st.excl;
                        sift_smonth_sort(&ex.months);
                        if e.has_days {
                            sift_sday_sort(&ex.days);
                        }
                    }
                }
            } else if l2r.all.row_count == 0 {
                continue;
            }

            let st_ref = if e.loaded { &e.st } else { l2r };
            let has_days = if e.loaded { e.has_days } else { l2r.has_time };
            let mut buf = crate::f2::cube::stringinfo_new(1024);
            let (ex_all, ex_mo, ex_day) = if !st_ref.excl.is_null() {
                let ex = &*st_ref.excl;
                (
                    ptr::from_ref(&ex.all),
                    if ctx.has_time {
                        ptr::from_ref(&ex.months)
                    } else {
                        ptr::null()
                    },
                    if has_days {
                        ptr::from_ref(&ex.days)
                    } else {
                        ptr::null()
                    },
                )
            } else {
                (ptr::null(), ptr::null(), ptr::null())
            };
            let st = sift_rs_f2a_pcontrib_encode(
                &st_ref.all,
                if ctx.has_time {
                    &st_ref.months
                } else {
                    ptr::null()
                },
                if has_days { &st_ref.days } else { ptr::null() },
                ex_all,
                ex_mo,
                ex_day,
                ptr::from_mut(&mut buf).cast::<c_void>(),
                err,
            );
            if !st.is_ok() {
                pfree(buf.data);
                for pc in &patched_vec {
                    pfree(pc.bytes);
                }
                return st;
            }
            patched_vec.push(SiftPatchedPartContribC {
                part_id: e.part_id,
                bytes: buf.data,
                len: buf.len as u32,
                pad: 0,
            });
        }

        rparts_vec.sort_unstable();
        rparts_vec.dedup();
        let rparts = palloc(rparts_vec.len().max(1) * size_of::<u64>(), false).cast::<u64>();
        sift_pg_base::guard::write_slice(rparts, rparts_vec.as_ref());
        pr.rebuilt_parts = rparts;
        pr.nrebuilt_parts = rparts_vec.len() as u32;
        if !patched_vec.is_empty() {
            let patched = palloc(
                patched_vec.len() * size_of::<SiftPatchedPartContribC>(),
                false,
            )
            .cast::<SiftPatchedPartContribC>();
            sift_pg_base::guard::write_slice(patched, patched_vec.as_ref());
            pr.patched_pcontrib = patched;
            pr.npatched_pcontrib = patched_vec.len() as u32;
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}

/// C-ABI export for `sift_psub_free`.
///
/// # Safety
/// `ctx_v` must be null or a pointer returned by `sift_rs_f2a_psub_begin`.
pub(crate) unsafe fn sift_psub_free(ctx_v: *mut PartSubCtx) {
    if ctx_v.is_null() {
        return;
    }
    // SAFETY: reclaims ownership of boxed `PartSubCtx`.
    let mut ctx = unsafe { Box::from_raw(ctx_v) };
    for e in &mut ctx.parts {
        if e.loaded {
            // SAFETY: frees loaded sub-state.
            unsafe { sift_scope_sub_state_free(&mut e.st) };
        }
    }
}
