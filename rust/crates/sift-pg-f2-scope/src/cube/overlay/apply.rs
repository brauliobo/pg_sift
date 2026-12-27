use super::*;

unsafe fn parts_clean(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    e: *const sift_abi::HostScopeEntity,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut prev = 0u64;
    for j in 0..r.l1_count {
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        crate::check_status(unsafe { sift_f2a_scope_node_at(m, r.l1_first + j, &mut nd, err) })?;
        // SAFETY: checks every referenced partition generation for dirtiness.
        let clean = unsafe {
            for_each_node_part_gen(m, &nd, err, |_, gen_val| {
                if gen_val == prev {
                    return Ok(true);
                }
                let mut dirty = false;
                // SAFETY: checks if part is dirty.
                crate::check_status(sift_f2a_ent_part_dirty(e, gen_val, &mut dirty, err))?;
                if dirty {
                    return Ok(false);
                }
                prev = gen_val;
                Ok(true)
            })?
        };
        if !clean {
            return Ok(false);
        }
    }
    Ok(true)
}

/// FFI entrypoint for `sift_scope_overlay_key_cube`.
///
/// # Safety
/// Pointers must be valid for their roles.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2a_scope_overlay_key_cube(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    shape: SiftScopeShapeC,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    ed: &SiftScopeEditC,
    out: *mut SiftScopeCubeAccC,
    exact: *mut bool,
    have_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `q`, `ed`, `exact`, and `have_out` are valid.
    let (qr, edr) = unsafe { (&*q, &*ed) };
    // SAFETY: `exact` is valid.
    unsafe { *exact = true };
    if edr.nchanged == 0 {
        if !r.is_null() {
            let mut stats = SiftScopeDeltaStatsC::default();
            let mut has = false;
            // SAFETY: reads live cube without edits.
            let st =
                unsafe { sift_f2a_scope_cube_live(m, r, qr, e, out, &mut stats, &mut has, err) };
            if st.is_ok() {
                // SAFETY: output pointers are valid.
                unsafe {
                    *exact = !stats.aborted;
                    *have_out = has;
                }
            }
            return st;
        }
        // SAFETY: initializes and frees empty cube.
        crate::try_status!(unsafe { scube_init_inner(out, shape, err) });
        // SAFETY: frees empty cube and sets false.
        unsafe {
            sift_scube_free(out);
            *have_out = false;
        }
        return SiftStatus::Ok;
    }
    let nedit = edr.nadded + edr.nremoved;
    let try_patch = if edr.exact && nedit <= SIFT_SCOPE_PATCH_MEMBERS {
        if r.is_null() {
            true
        } else {
            // SAFETY: checks if all parts of `r` are clean.
            match unsafe { parts_clean(m, &*r, e, err) } {
                Ok(v) => v,
                Err(st) => return st,
            }
        }
    } else {
        false
    };
    if try_patch {
        let mut have = false;
        if !r.is_null() {
            // SAFETY: reads gross cube for `r`.
            crate::try_status!(unsafe {
                sift_f2a_scope_key_gross_cube(m, r, qr, out, &mut have, err)
            });
        }
        if !have {
            // SAFETY: initializes empty cube.
            crate::try_status!(unsafe { scube_init_inner(out, shape, err) });
        }
        let mut patch_res = 0u32;
        // SAFETY: applies member patch via `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2a_scope_cube_patch(
                out,
                qr,
                e,
                edr.added,
                edr.nadded,
                edr.removed,
                edr.nremoved,
                &mut patch_res,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees cube on error.
            unsafe { sift_scube_free(out) };
            return st;
        }
        if patch_res == SIFT_PATCH_OK {
            // SAFETY: `out` is valid.
            let has = unsafe { (*out).row_count > 0 };
            if !has {
                // SAFETY: frees empty cube.
                unsafe { sift_scube_free(out) };
            }
            *have_out = has;
            return SiftStatus::Ok;
        }
        // SAFETY: frees cube before fallback to per-node scan.
        unsafe { sift_scube_free(out) };
    }
    let mut meta_flags = 0u32;
    let mut slot_cut: *const [f64; 2] = ptr::null();
    // SAFETY: queries overlay flags and slot cuts.
    unsafe { sift_f2a_meta_overlay_info(m, &mut meta_flags, &mut slot_cut) };
    // SAFETY: computes per-node cube.
    let ex = match unsafe { nodes_cube(m, meta_flags, slot_cut, r, shape, qr, e, edr, out, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: reads result row count.
    let has = unsafe { (*out).row_count > 0 };
    if !has {
        // SAFETY: frees empty cube.
        unsafe { sift_scube_free(out) };
    }
    // SAFETY: writes outputs.
    unsafe {
        *exact = ex;
        *have_out = has;
    }
    SiftStatus::Ok
}

unsafe fn strides_overlap(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    span: &SiftScopeSpanC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut st_ptr = ptr::null();
    let mut n = 0u32;
    // SAFETY: queries granule time strides.
    crate::check_status(unsafe { sift_f2a_ent_strides(e, gidx, &mut st_ptr, &mut n, err) })?;
    if n == 0 {
        return Ok(true);
    }
    // SAFETY: `st_ptr` has `n` entries.
    let strides = unsafe { slice::from_raw_parts(st_ptr, n as usize) };
    for s in strides {
        if span_meets(span, s.time_min, s.time_max) {
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe fn span_granules(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    span: &SiftScopeSpanC,
    nrefs: u32,
    err: *mut SiftErrBuf,
) -> Result<Vec<u32>, SiftStatus> {
    let mut ng = 0u32;
    // SAFETY: queries monthmap granule count.
    crate::check_status(unsafe { sift_f2a_monthmap_ngranules(m, r, &mut ng, err) })?;
    let cap = ng.max(1);
    let mut ords = vec![0u32; cap as usize];
    let mut held = vec![0u8; nrefs as usize];
    let mo_lo = scope_month_of(span.lo);
    let mo_hi = span_last_month(span);
    for mo in mo_lo..=mo_hi {
        let mut k = 0u32;
        // SAFETY: reads granule ordinals for month `mo`.
        let st =
            unsafe { sift_f2a_monthmap_granules(m, r, mo, ords.as_mut_ptr(), cap, &mut k, err) };
        if !st.is_ok() {
            return Err(st);
        }
        for &o in &ords[..k as usize] {
            held[o as usize] = 1;
        }
    }
    let mut want = Vec::new();
    for (o, &h) in held.iter().enumerate() {
        if h != 0 {
            want.push(o as u32);
        }
    }
    Ok(want)
}

#[allow(clippy::too_many_arguments)]
unsafe fn key_granules_slice(
    m: *const crate::cube::abi::SiftScopeMetaC,
    meta_flags: u32,
    slot_cut: *const [f64; 2],
    r: &SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    span: &SiftScopeSpanC,
    skip: &[i64],
    acc: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut nrefs = 0u32;
    // SAFETY: counts key refs.
    crate::check_status(unsafe {
        sift_f2a_scope_key_refs(m, r, ptr::null_mut(), &mut nrefs, err)
    })?;
    if nrefs == 0 {
        return Ok(0);
    }
    let mut refs = vec![SiftScopeGranRefC::default(); nrefs as usize];
    let mut got = 0u32;
    // SAFETY: reads key refs.
    crate::check_status(unsafe {
        sift_f2a_scope_key_refs(m, r, refs.as_mut_ptr(), &mut got, err)
    })?;
    // SAFETY: finds granules overlapping `span`.
    let want = unsafe { span_granules(m, r, span, nrefs, err)? };
    let unfilt = if q.is_null() {
        false
    } else {
        // SAFETY: `q` is non-null.
        unsafe { (*q).unfiltered_excl }
    };
    let want_filter =
        (meta_flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 && !unfilt;
    let mut read = 0u32;
    for w in want {
        let gidx = refs[w as usize].global_granule_idx;
        // SAFETY: checks time stride overlap.
        if !unsafe { strides_overlap(e, gidx, span, err)? } {
            continue;
        }
        let mut rows = core::mem::MaybeUninit::<SiftScopeRowsFullC>::zeroed();
        // SAFETY: initializes `rows`.
        let rows = unsafe {
            let p = rows.as_mut_ptr();
            (*p).want_filter = want_filter;
            if !q.is_null() && (*q).has_need {
                (*p).has_need = true;
                (*p).need = (*q).need;
            }
            (*p).span = ptr::from_ref(span).cast::<c_void>();
            rows.assume_init_mut()
        };
        let mut dead = ptr::null();
        let mut map = ptr::null();
        // SAFETY: reads granule rows.
        crate::check_status(unsafe {
            sift_f2a_ent_granule_rows(e, gidx, rows, &mut dead, &mut map, err)
        })?;
        let rows = rows.as_rows();
        read += 1;
        for i in 0..rows.n {
            // SAFETY: checks row eligibility.
            if !unsafe { row_wanted(rows, i as usize, dead, SIFT_SCOPE_NO_MONTH) } {
                continue;
            }
            if rows.time.is_null() {
                continue;
            }
            let tnull = !rows.time_null.is_null() && {
                // SAFETY: `i < rows.n`.
                unsafe { *rows.time_null.add(i as usize) != 0 }
            };
            // SAFETY: `i < rows.n`.
            let ts = unsafe { *rows.time.add(i as usize) };
            if !span_has(span, ts, tnull) {
                continue;
            }
            // SAFETY: `i < rows.n`.
            let mem = unsafe { *rows.member.add(i as usize) };
            if skip.binary_search(&mem).is_ok() {
                continue;
            }
            let mut owns = false;
            // SAFETY: checks ownership.
            crate::check_status(unsafe { sift_f2a_ent_owns(e, mem, r.scope_key, &mut owns, err) })?;
            if owns {
                // SAFETY: folds row into `acc`.
                crate::check_status(unsafe {
                    scube_add_row_inner(acc, rows, i, map, slot_cut, err)
                })?;
            }
        }
    }
    Ok(read)
}

/// FFI entrypoint for `sift_scope_overlay_slice`.
///
/// # Safety
/// Pointers must be valid for their roles.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2a_scope_overlay_slice(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    key: i64,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    changed: *const i64,
    nchanged: u32,
    span: SiftScopeSpanC,
    acc: *mut SiftScopeCubeAccC,
    read_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if span.all {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope slice: a span of the time leaf",
        );
    }
    if span_empty(&span) {
        // SAFETY: `read_out` is valid.
        unsafe { *read_out = 0 };
        return SiftStatus::Ok;
    }
    let mut own = Vec::with_capacity(nchanged as usize);
    for &mem in unsafe { sift_pg_base::guard::opt_slice(changed, nchanged.max(0) as usize) } {
        let mut owns = false;
        // SAFETY: checks ownership.
        crate::try_status!(unsafe { sift_f2a_ent_owns(e, mem, key, &mut owns, err) });
        if owns {
            own.push(mem);
        }
    }
    let mut meta_flags = 0u32;
    let mut slot_cut: *const [f64; 2] = ptr::null();
    // SAFETY: queries overlay flags and slot cuts.
    unsafe { sift_f2a_meta_overlay_info(m, &mut meta_flags, &mut slot_cut) };
    let mut read = 0u32;
    if !r.is_null() {
        // SAFETY: scans granules of `r` in `span`.
        read = match unsafe {
            key_granules_slice(m, meta_flags, slot_cut, &*r, q, e, &span, &own, acc, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
    }
    if !own.is_empty() {
        // SAFETY: fetches member cubes in `span`.
        let (cubes, has) = match unsafe {
            crate::f2::cube::delta::patch::fetch_member_cubes(e, &own, span, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: merges member cubes into `acc` and frees temporary array.
        crate::try_status!(unsafe { merge_and_free_cubes(acc, cubes, &has[..own.len()], err) });
    }
    let mut added = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut has_added = false;
    // SAFETY: queries `e->added_cube` via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe {
        sift_f2a_ent_added_cube(e, key, span, added.as_mut_ptr(), &mut has_added, err)
    });
    if has_added {
        // SAFETY: `added` initialized on `has_added`.
        let mut added = unsafe { added.assume_init() };
        // SAFETY: folds `added` into `acc` and frees it.
        let mst = unsafe { scube_merge_inner(acc, &added, ptr::null(), err) };
        // SAFETY: frees `added`.
        unsafe { sift_scube_free(&mut added) };
        crate::try_status!(mst);
    }
    // SAFETY: `read_out` is valid.
    unsafe { *read_out = read };
    SiftStatus::Ok
}
