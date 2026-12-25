use super::*;

unsafe fn sub_months_dsets_exact(
    months: &mut crate::f2a_cube_ffi::abi::SiftScopeMonthTableC,
    gone: *const SiftDsetGoneC,
    part_id: u64,
    dsets: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut rem = 0u32;
    for i in 0..(months.n as usize) {
        let mut ml = SiftScopeSubLossC {
            dsets,
            ..Default::default()
        };
        // SAFETY: `i < months.n`.
        let me = unsafe { &mut *months.e.add(i) };
        // SAFETY: prunes distinct sets in month `i`.
        let st =
            unsafe { sub_cube_dsets_exact(&mut me.cube, gone, me.month_id, part_id, &mut ml, err) };
        if !st.is_ok() {
            return Err(st);
        }
        rem |= ml.dsets;
    }
    Ok(rem)
}

/// FFI entrypoint for `sift_scope_sub_dsets_exact`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_sub_dsets_exact(
    st_in: *mut SiftKeySubStateC,
    gone: *const SiftDsetGoneC,
    part_id: u64,
    loss_all: *mut SiftScopeSubLossC,
    loss_mo: *mut SiftScopeSubLossC,
    loss_ex: *mut SiftScopeSubLossC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    let (sr, la, lm, le) = unsafe { (&mut *st_in, &mut *loss_all, &mut *loss_mo, &mut *loss_ex) };
    // SAFETY: prunes distinct sets in `all`.
    crate::try_status!(unsafe {
        sub_cube_dsets_exact(&mut sr.all, gone, SIFT_SCOPE_NO_MONTH, part_id, la, err)
    });
    if sr.has_time && lm.dsets != 0 {
        // SAFETY: prunes distinct sets across all months.
        lm.dsets =
            match unsafe { sub_months_dsets_exact(&mut sr.months, gone, part_id, lm.dsets, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
    }
    if !sr.excl.is_null() && le.dsets != 0 {
        // SAFETY: `sr.excl` is non-null.
        let ex = unsafe { &mut *sr.excl };
        let mut el = SiftScopeSubLossC {
            dsets: le.dsets,
            ..Default::default()
        };
        // SAFETY: prunes distinct sets in `excl->all`.
        crate::try_status!(unsafe {
            sub_cube_dsets_exact(
                &mut ex.all,
                gone,
                SIFT_SCOPE_NO_MONTH,
                part_id,
                &mut el,
                err,
            )
        });
        let mut rem = el.dsets;
        if sr.has_time {
            // SAFETY: prunes distinct sets across excluded months.
            rem |= match unsafe {
                sub_months_dsets_exact(&mut ex.months, gone, part_id, le.dsets, err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
        }
        le.dsets = rem;
    }
    SiftStatus::Ok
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

struct PartSubCtx {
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
pub unsafe extern "C" fn sift_rs_f2a_psub_begin(
    old: *const SiftScopeMetaC,
    p: *const SiftKeyPlanC,
    ord: u32,
    l2: *const SiftKeySubStateC,
    out: *mut *mut c_void,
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
    let (blob_sec, dir_off, is_v3, lo, hi) = match unsafe {
        crate::f2a_cube_ffi::native_v3_read::v3_contrib_span_info(old.cast::<c_void>(), ord, err)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let ctx = Box::new(PartSubCtx {
        old,
        blob_sec: blob_sec.cast::<SiftScopeSectionC>(),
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
    // SAFETY: `out` is valid.
    unsafe { *out = Box::into_raw(ctx).cast::<c_void>() };
    SiftStatus::Ok
}

unsafe fn psub_find_or_load(
    ctx: &mut PartSubCtx,
    pid: u64,
    err: *mut SiftErrBuf,
) -> Result<Option<&mut PartSubEntry>, SiftStatus> {
    if let Some(pos) = ctx.parts.iter().position(|e| e.part_id == pid) {
        return Ok(Some(&mut ctx.parts[pos]));
    }
    // SAFETY: zero-initialized placeholder `SiftKeySubStateC` (valid when `loaded == false`).
    let zero_st = unsafe { core::mem::zeroed::<SiftKeySubStateC>() };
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
        // SAFETY: reads contribution directory entry.
        let st = unsafe {
            sift_rs_f2a_v3_contrib_entry_at(
                ctx.old.cast::<c_void>(),
                ctx.is_v3,
                ctx.dir_off,
                i,
                &mut ep,
                &mut cube_off,
                &mut cube_len,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if ep != pid {
            continue;
        }
        // SAFETY: `ctx.blob_sec` is valid.
        let bsec = unsafe { &*ctx.blob_sec };
        if cube_off > bsec.len || u64::from(cube_len) > bsec.len - cube_off {
            return Ok(None);
        }
        // SAFETY: initializes `entry.st`.
        let st = unsafe {
            sift_rs_f2a_scope_sub_state_init(
                &mut entry.st,
                ctx.shape,
                ctx.has_time,
                ctx.dual_excl,
                ctx.null_filt,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        let mut owned: *mut c_char = ptr::null_mut();
        let mut bytes: *const c_char = ptr::null();
        // SAFETY: views contribution blob.
        let st = unsafe {
            sift_f2a_bytes_view(
                ctx.blob_sec.cast::<c_void>(),
                cube_off,
                u64::from(cube_len),
                &mut owned,
                &mut bytes,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `entry.st`.
            unsafe { sift_scope_sub_state_free(&mut entry.st) };
            return Err(st);
        }
        if (cube_len as usize) >= size_of::<SiftScopePartContribBlobHdrC>() {
            let mut bhdr = SiftScopePartContribBlobHdrC::default();
            // SAFETY: copies blob header.
            unsafe {
                ptr::copy_nonoverlapping(
                    bytes.cast::<u8>(),
                    ptr::from_mut(&mut bhdr).cast::<u8>(),
                    size_of::<SiftScopePartContribBlobHdrC>(),
                );
            }
            entry.has_days = bhdr.days_len > 0;
        }
        let mut ok = false;
        // SAFETY: folds contribution blob.
        let st = unsafe {
            sift_rs_f2a_pcontrib_fold_blob(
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
            )
        };
        // SAFETY: frees view copy if allocated.
        unsafe { pfree(owned.cast::<c_void>()) };
        if !st.is_ok() || !ok {
            // SAFETY: frees `entry.st`.
            unsafe { sift_scope_sub_state_free(&mut entry.st) };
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

unsafe fn psub_with_entry(
    ctx_v: *mut c_void,
    pid: u64,
    n: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
    on_loaded: impl FnOnce(&mut PartSubEntry) -> Result<bool, SiftStatus>,
) -> SiftStatus {
    if ctx_v.is_null() || pid == 0 || n == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: `ctx_v` was created by `sift_rs_f2a_psub_begin`.
    let ctx = unsafe { &mut *ctx_v.cast::<PartSubCtx>() };
    // SAFETY: finds or loads partition entry.
    let e = match unsafe { psub_find_or_load(ctx, pid, err) } {
        Ok(Some(v)) => v,
        Ok(None) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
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
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_psub_sub_many`.
///
/// # Safety
/// `ctx_v` (or null), `grans`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_psub_sub_many(
    ctx_v: *mut c_void,
    pid: u64,
    grans: *const SiftKeySubStateC,
    ng: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: looks up partition entry and subtracts `grans[..ng]`.
    unsafe {
        psub_with_entry(ctx_v, pid, ng, ok_out, err, |e| {
            for i in 0..(ng as usize) {
                let mut sok = false;
                // SAFETY: subtracts `grans[i]` from partition state.
                let st = sift_rs_f2a_scope_sub_gran_into(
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
                );
                if !st.is_ok() {
                    return Err(st);
                }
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
pub unsafe extern "C" fn sift_rs_f2a_psub_sub(
    ctx_v: *mut c_void,
    pid: u64,
    g: *const SiftKeySubStateC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_f2a_psub_sub_many`.
    unsafe { sift_rs_f2a_psub_sub_many(ctx_v, pid, g, 1, ok_out, err) }
}

/// FFI entrypoint for `sift_scope_add_gran_into`.
///
/// # Safety
/// `dst` and `g` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_add_gran_into(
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
pub unsafe extern "C" fn sift_rs_f2a_psub_add_many(
    ctx_v: *mut c_void,
    pid: u64,
    adds: *const SiftKeySubStateC,
    n: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_repair_plan() };
    // SAFETY: looks up partition entry and adds `adds[..n]`.
    unsafe {
        psub_with_entry(ctx_v, pid, n, ok_out, err, |e| {
            for i in 0..(n as usize) {
                // SAFETY: adds `adds[i]` into `e.st`.
                let st = sift_rs_f2a_scope_add_gran_into(&mut e.st, adds.add(i), err);
                if !st.is_ok() {
                    return Err(st);
                }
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
pub unsafe extern "C" fn sift_rs_f2a_psub_finish(
    ctx_v: *mut c_void,
    gone: *const SiftDsetGoneC,
    l2: *const SiftKeySubStateC,
    p: *mut SiftKeyPlanC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if ctx_v.is_null() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: `ctx_v`, `l2`, `p` are valid.
    let (ctx, l2r, pr) = unsafe { (&mut *ctx_v.cast::<PartSubCtx>(), &*l2, &mut *p) };
    if ctx.parts.is_empty() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let np = ctx.parts.len();
    let mut rparts_vec = Vec::with_capacity(np);
    let mut patched_vec: Vec<SiftPatchedPartContribC> = Vec::with_capacity(np);

    for e in &mut ctx.parts {
        rparts_vec.push(e.part_id);
        if e.loaded {
            if !gone.is_null() {
                // SAFETY: prunes distinct sets in partition entry.
                let st = unsafe {
                    sift_rs_f2a_scope_sub_dsets_exact(
                        &mut e.st,
                        gone,
                        e.part_id,
                        &mut e.loss_all,
                        &mut e.loss_mo,
                        &mut e.loss_ex,
                        err,
                    )
                };
                if !st.is_ok() {
                    for pc in &patched_vec {
                        // SAFETY: frees encoded bytes.
                        unsafe { pfree(pc.bytes.cast::<c_void>()) };
                    }
                    return st;
                }
            }
            if psub_has_loss(e) {
                for pc in &patched_vec {
                    // SAFETY: frees encoded bytes.
                    unsafe { pfree(pc.bytes.cast::<c_void>()) };
                }
                // SAFETY: `ok_out` is valid.
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            if e.st.all.row_count == 0 {
                continue;
            }
            if ctx.has_time {
                // SAFETY: sorts partition month/day tables.
                unsafe {
                    sift_smonth_sort(&e.st.months);
                    if e.has_days {
                        sift_sday_sort(&e.st.days);
                    }
                }
            }
            if !e.st.excl.is_null() {
                // SAFETY: sorts excl month/day tables.
                unsafe {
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
        // SAFETY: allocates StringInfo buffer.
        let mut buf = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
        let (ex_all, ex_mo, ex_day) = if !st_ref.excl.is_null() {
            // SAFETY: `st_ref.excl` is non-null.
            let ex = unsafe { &*st_ref.excl };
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
        // SAFETY: encodes partition contribution blob.
        let st = unsafe {
            sift_rs_f2a_pcontrib_encode(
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
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `buf.data` and previously encoded blobs.
            unsafe { pfree(buf.data.cast::<c_void>()) };
            for pc in &patched_vec {
                // SAFETY: frees encoded bytes.
                unsafe { pfree(pc.bytes.cast::<c_void>()) };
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
    // SAFETY: allocates PG-owned `rebuilt_parts`.
    let rparts = unsafe { palloc(rparts_vec.len().max(1) * size_of::<u64>(), false) }.cast::<u64>();
    // SAFETY: copies sorted unique partition ids.
    unsafe { ptr::copy_nonoverlapping(rparts_vec.as_ptr(), rparts, rparts_vec.len()) };
    pr.rebuilt_parts = rparts;
    pr.nrebuilt_parts = rparts_vec.len() as u32;
    if !patched_vec.is_empty() {
        // SAFETY: allocates PG-owned `patched_pcontrib`.
        let patched = unsafe {
            palloc(
                patched_vec.len() * size_of::<SiftPatchedPartContribC>(),
                false,
            )
        }
        .cast::<SiftPatchedPartContribC>();
        // SAFETY: copies patched entries.
        unsafe { ptr::copy_nonoverlapping(patched_vec.as_ptr(), patched, patched_vec.len()) };
        pr.patched_pcontrib = patched;
        pr.npatched_pcontrib = patched_vec.len() as u32;
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

/// C-ABI export for `sift_psub_free`.
///
/// # Safety
/// `ctx_v` must be null or a pointer returned by `sift_rs_f2a_psub_begin`.
pub unsafe extern "C" fn sift_psub_free(ctx_v: *mut c_void) {
    if ctx_v.is_null() {
        return;
    }
    // SAFETY: reclaims ownership of boxed `PartSubCtx`.
    let mut ctx = unsafe { Box::from_raw(ctx_v.cast::<PartSubCtx>()) };
    for e in &mut ctx.parts {
        if e.loaded {
            // SAFETY: frees loaded sub-state.
            unsafe { sift_scope_sub_state_free(&mut e.st) };
        }
    }
}
