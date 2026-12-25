use super::*;

/// FFI entrypoint for `sift_scope_node_gross_cube`.
///
/// # Safety
/// `m`, `n`, `q`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_node_gross_cube(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    q: *const SiftScopeQueryNeedsC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m`, `n`, `q` are valid.
    let (mr, nr, qr) = unsafe { (&*m, &*n, &*q) };
    let mut have = false;
    // SAFETY: reads primary L1 node cube.
    crate::try_status!(unsafe {
        sift_f2a_scope_node_cube_needs(
            m,
            n,
            qr.month,
            qr.distinct,
            qr.dim_bins,
            out,
            &mut have,
            err,
        )
    });
    if qr.unfiltered_excl && (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0 && nr.excl_len > 0 {
        let eoff = if (nr.flags & SIFT_L1_REL_OFF) != 0 {
            let mut base = 0u64;
            // SAFETY: computes L1 base.
            let st = unsafe { sift_rs_f2a_scope_l1_base(m, n, &mut base, err) };
            if !st.is_ok() {
                if have {
                    // SAFETY: frees `out`.
                    unsafe { sift_scube_free(out) };
                }
                return st;
            }
            base + u64::from(nr.excl_off)
        } else {
            u64::from(nr.excl_off)
        };
        if eoff <= mr.l1.len && u64::from(nr.excl_len) <= mr.l1.len - eoff {
            let mut owned: *mut c_char = ptr::null_mut();
            let mut bytes: *const c_char = ptr::null();
            // SAFETY: views L1 excl bytes.
            let st = unsafe {
                sift_f2a_bytes_view(
                    ptr::from_ref(&mr.l1).cast::<c_void>(),
                    eoff,
                    u64::from(nr.excl_len),
                    &mut owned,
                    &mut bytes,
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
            let mut ea = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut em = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
            let mut ed = MaybeUninit::<SiftScopeDayTableC>::zeroed();
            let mut ok = false;
            // SAFETY: decodes L1 excl block.
            let st = unsafe {
                sift_rs_f2a_l1_excl_read(
                    bytes,
                    nr.excl_len,
                    ea.as_mut_ptr(),
                    em.as_mut_ptr(),
                    ed.as_mut_ptr(),
                    &mut ok,
                    err,
                )
            };
            // SAFETY: frees view buffer if allocated.
            unsafe { pfree(owned.cast::<c_void>()) };
            if !st.is_ok() {
                if have {
                    // SAFETY: frees `out`.
                    unsafe { sift_scube_free(out) };
                }
                return st;
            }
            if ok {
                let ex = if qr.month == SIFT_SCOPE_NO_MONTH {
                    ea.as_ptr()
                } else {
                    // SAFETY: searches decoded excl months.
                    unsafe { sift_smonth_find(em.as_ptr(), qr.month) }
                };
                let mut mst = SiftStatus::Ok;
                if !ex.is_null() {
                    // SAFETY: `ex` is non-null.
                    if unsafe { (*ex).row_count } > 0 {
                        if have {
                            // SAFETY: merges excluded cube into `out`.
                            mst = unsafe { scube_merge_inner(out, ex, ptr::null(), err) };
                        } else {
                            // SAFETY: copies excluded cube into `out`.
                            unsafe { sift_scube_copy(out, ex) };
                            have = true;
                        }
                    }
                }
                // SAFETY: frees decoded excl tables.
                unsafe {
                    sift_scube_free(ea.as_mut_ptr());
                    sift_smonth_free(em.as_mut_ptr());
                    sift_sday_free(ed.as_mut_ptr());
                }
                if !mst.is_ok() {
                    if have {
                        // SAFETY: frees `out`.
                        unsafe { sift_scube_free(out) };
                    }
                    return mst;
                }
            }
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = have };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_key_gross_cube`.
///
/// # Safety
/// `m`, `r`, `q`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_key_gross_cube(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m`, `q` are valid.
    let (mr, qr) = unsafe { (&*m, &*q) };
    let need = query_need_mask(qr);
    let mut have = false;
    // SAFETY: reads primary L2 cube.
    crate::try_status!(unsafe {
        sift_f2a_scope_key_cube_mask(m, r, qr.month, need, out, &mut have, err)
    });
    if qr.unfiltered_excl && (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0 && mr.excl.len > 0 {
        let mut ord = u32::MAX;
        // SAFETY: finds root ordinal.
        let st = unsafe { sift_rs_f2a_scope_root_ordinal(m, r, &mut ord, err) };
        if !st.is_ok() {
            if have {
                // SAFETY: frees `out`.
                unsafe { sift_scube_free(out) };
            }
            return st;
        }
        if ord != u32::MAX {
            let mut ex = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut ex_ok = false;
            // SAFETY: reads L2 excl cube.
            let st = unsafe {
                sift_f2a_scope_excl_cube_mask(
                    m.cast::<c_void>(),
                    ord,
                    qr.month,
                    need,
                    ex.as_mut_ptr(),
                    &mut ex_ok,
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
            if ex_ok {
                if have {
                    // SAFETY: merges excl cube into `out`.
                    let st = unsafe { scube_merge_inner(out, ex.as_ptr(), ptr::null(), err) };
                    // SAFETY: frees `ex`.
                    unsafe { sift_scube_free(ex.as_mut_ptr()) };
                    if !st.is_ok() {
                        // SAFETY: frees `out`.
                        unsafe { sift_scube_free(out) };
                        return st;
                    }
                } else {
                    // SAFETY: moves `ex` into `out`.
                    unsafe { *out = ex.assume_init() };
                    have = true;
                }
            }
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = have };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn node_live(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    nd: &SiftScopeL1NodeC,
    refs: &[SiftScopeGranRefC],
    want: Option<&[u8]>,
    dc: &[u32],
    nr: &[u32],
    ndead: u64,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st_out: &mut SiftScopeDeltaStatsC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut have = false;
    // SAFETY: reads L1 node gross cube.
    let st = unsafe { sift_rs_f2a_scope_node_gross_cube(m, nd, q, out, &mut have, err) };
    if !st.is_ok() {
        return Err(st);
    }
    if !have {
        return Ok(false);
    }
    let mut ok = ndead <= SIFT_SCOPE_DELTA_NODE_MAX;
    let nrefs = nd.nrefs as usize;
    for i in 0..nrefs {
        if !ok {
            break;
        }
        if dc[i] > 0 {
            // SAFETY: applies dead rows of granule `i`.
            ok = unsafe { apply_dead(out, m, r, &refs[i], dc[i], nr[i], q, e, st_out, err)? };
        }
    }
    if !ok {
        // SAFETY: `out` is valid.
        let shape = unsafe { (*out).shape };
        let mut rebuilt = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: initializes rebuilt cube.
        let st = unsafe { scube_init_inner(rebuilt.as_mut_ptr(), shape, err) };
        if !st.is_ok() {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return Err(st);
        }
        for i in 0..nrefs {
            if want.is_none_or(|w| w[i] != 0) {
                // SAFETY: accumulates granule contribution.
                let st = unsafe {
                    granule_contribution(
                        m,
                        r,
                        &refs[i],
                        dc[i],
                        q,
                        e,
                        shape,
                        rebuilt.as_mut_ptr(),
                        st_out,
                        err,
                    )
                };
                if !st.is_ok() {
                    // SAFETY: frees both cubes.
                    unsafe {
                        sift_scube_free(rebuilt.as_mut_ptr());
                        sift_scube_free(out);
                    }
                    return Err(st);
                }
            }
        }
        // SAFETY: replaces `out` with `rebuilt`.
        unsafe {
            sift_scube_free(out);
            *out = rebuilt.assume_init();
        }
    }
    // SAFETY: `out` is initialized.
    if unsafe { (*out).row_count } > 0 {
        return Ok(true);
    }
    // SAFETY: frees empty cube.
    unsafe { sift_scube_free(out) };
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
unsafe fn sum_nodes(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    refs: &[SiftScopeGranRefC],
    want: Option<&[u8]>,
    dc: &[u32],
    nr: &[u32],
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    sum: *mut SiftScopeCubeAccC,
    st_out: &mut SiftScopeDeltaStatsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    let l1_meas = (mr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
    let l1_ok = l1_can_serve(mr, q);
    let mut at = 0usize;

    for n in 0..r.l1_count {
        // SAFETY: reads L1 node.
        let nd = match unsafe {
            crate::f2a_cube_ffi::scope_node_at_val(m.cast::<c_void>(), r.l1_first + n, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let nrefs = nd.nrefs as usize;
        if !l1_ok {
            // SAFETY: `sum` is valid.
            let shape = unsafe { (*sum).shape };
            for i in 0..nrefs {
                if want.is_none_or(|w| w[at + i] != 0) {
                    // SAFETY: accumulates granule contribution directly.
                    crate::try_status!(unsafe {
                        granule_contribution(
                            m,
                            r,
                            &refs[at + i],
                            dc[at + i],
                            q,
                            e,
                            shape,
                            sum,
                            st_out,
                            err,
                        )
                    });
                }
            }
            st_out.node_descents += 1;
            at += nrefs;
            continue;
        }
        let mut nd_dead = 0u64;
        for i in 0..nrefs {
            nd_dead += u64::from(dc[at + i]);
        }
        // SAFETY: classifies node leaf.
        let ncov = unsafe {
            sift_f2a_derived_classify_leaf_full(
                true,
                true,
                nd_dead > 0,
                true,
                nd_dead <= SIFT_SCOPE_DELTA_NODE_MAX,
            )
        };
        let mut nc = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let got = if ncov == SIFT_COV_DIRECT {
            let mut ok = false;
            // SAFETY: reads L1 node gross cube.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_node_gross_cube(m, &nd, q, nc.as_mut_ptr(), &mut ok, err)
            });
            ok
        } else {
            // SAFETY: corrects or rebuilds L1 node.
            match unsafe {
                node_live(
                    m,
                    r,
                    &nd,
                    &refs[at..at + nrefs],
                    want.map(|w| &w[at..at + nrefs]),
                    &dc[at..at + nrefs],
                    &nr[at..at + nrefs],
                    nd_dead,
                    q,
                    e,
                    nc.as_mut_ptr(),
                    st_out,
                    err,
                )
            } {
                Ok(v) => v,
                Err(st) => return st,
            }
        };
        if got {
            let mst = if l1_meas {
                // SAFETY: merges leaf measures.
                unsafe { sift_rs_f2a_scube_merge_leaves(sum, nc.as_ptr(), err) }
            } else {
                // SAFETY: merges full cube.
                unsafe { scube_merge_inner(sum, nc.as_ptr(), ptr::null(), err) }
            };
            // SAFETY: frees `nc`.
            unsafe { sift_scube_free(nc.as_mut_ptr()) };
            crate::try_status!(mst);
        }
        if nd_dead > 0 {
            st_out.node_descents += 1;
        }
        at += nrefs;
    }
    SiftStatus::Ok
}

unsafe fn gone_taken_out(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st_out: &mut SiftScopeDeltaStatsC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut gone = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut what = 0u32;
    // SAFETY: calls `e->gone_cube` via `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2a_ent_gone_cube(e, r.scope_key, q.month, gone.as_mut_ptr(), &mut what, err)
    };
    if !st.is_ok() {
        return Err(st);
    }
    st_out.aborted = what == SIFT_GONE_ABORT;
    if what == SIFT_GONE_NONE {
        return Ok(true);
    }
    if what == SIFT_GONE_ROWS {
        let mut ok = false;
        // SAFETY: subtracts `gone` from `out`.
        let st = unsafe { sift_rs_f2a_scope_cube_take_out(out, gone.as_ptr(), q, &mut ok, err) };
        // SAFETY: `gone` is valid.
        st_out.dead_total = unsafe { (*gone.as_ptr()).row_count };
        // SAFETY: frees `gone`.
        unsafe { sift_scube_free(gone.as_mut_ptr()) };
        if !st.is_ok() {
            return Err(st);
        }
        if ok {
            return Ok(true);
        }
        // SAFETY: reloads gross cube into `out`.
        unsafe { sift_scube_free(out) };
        let mut dummy = false;
        // SAFETY: reloads gross cube.
        let st = unsafe { sift_rs_f2a_scope_key_gross_cube(m, r, q, out, &mut dummy, err) };
        if !st.is_ok() {
            return Err(st);
        }
    }
    Ok(false)
}

/// FFI entrypoint for `sift_scope_object_cube_live`.
///
/// # Safety
/// `m`, `r`, `q`, `e`, `out`, `st_out`, and `has_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_object_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st_out: *mut SiftScopeDeltaStatsC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `*st_out` and `*has_out`.
    let (rr, qr, str_mut) = unsafe {
        *st_out = SiftScopeDeltaStatsC::default();
        *has_out = false;
        (&*r, &*q, &mut *st_out)
    };
    let mut have = false;
    // SAFETY: reads key gross cube.
    crate::try_status!(unsafe { sift_rs_f2a_scope_key_gross_cube(m, r, q, out, &mut have, err) });
    if !have {
        return SiftStatus::Ok;
    }
    let mut has_any_dirty = false;
    let mut any_dirty = true;
    // SAFETY: checks `e->any_dirty`.
    let st = unsafe { sift_f2a_ent_any_dirty(e, &mut has_any_dirty, &mut any_dirty, err) };
    if !st.is_ok() {
        // SAFETY: frees `out`.
        unsafe { sift_scube_free(out) };
        return st;
    }
    if has_any_dirty && !any_dirty {
        str_mut.clean = true;
        // SAFETY: `out` is valid.
        unsafe { *has_out = (*out).row_count > 0 };
        return SiftStatus::Ok;
    }
    // SAFETY: attempts single-shot gone-cube subtraction.
    match unsafe { gone_taken_out(m, rr, qr, e, out, str_mut, err) } {
        Ok(true) => {
            // SAFETY: `out` is valid.
            unsafe { *has_out = (*out).row_count > 0 };
            return SiftStatus::Ok;
        }
        Ok(false) => {}
        Err(st) => {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return st;
        }
    }
    if str_mut.aborted {
        // SAFETY: frees `out`.
        unsafe { sift_scube_free(out) };
        return SiftStatus::Ok;
    }

    let mut nrefs = 0u32;
    // SAFETY: counts key refs.
    let st = unsafe { sift_rs_f2a_scope_key_refs(m, r, ptr::null_mut(), &mut nrefs, err) };
    if !st.is_ok() {
        // SAFETY: frees `out`.
        unsafe { sift_scube_free(out) };
        return st;
    }
    let nr_usize = nrefs as usize;
    let mut refs = vec![SiftScopeGranRefC::default(); nr_usize];
    let mut dc = vec![0u32; nr_usize];
    let mut nr = vec![0u32; nr_usize];
    if nrefs > 0 {
        let mut got = 0u32;
        // SAFETY: reads key refs.
        let st = unsafe { sift_rs_f2a_scope_key_refs(m, r, refs.as_mut_ptr(), &mut got, err) };
        if !st.is_ok() {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return st;
        }
    }
    let mut ords: Option<Vec<u32>> = None;
    let mut want: Option<Vec<u8>> = None;
    let mut nwant = nr_usize;
    if qr.month != SIFT_SCOPE_NO_MONTH && nrefs > 0 {
        let mut nm = 0u32;
        // SAFETY: checks monthmap.
        let st = unsafe { sift_rs_f2a_scope_monthmap_nmonths(m.cast::<c_void>(), r, &mut nm, err) };
        if !st.is_ok() {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return st;
        }
        if nm > 0 {
            let mut ovec = vec![0u32; nr_usize];
            let mut nw = 0u32;
            // SAFETY: reads monthmap granules for `qr.month`.
            let st = unsafe {
                sift_rs_f2a_scope_monthmap_granules(
                    m.cast::<c_void>(),
                    r,
                    qr.month,
                    ovec.as_mut_ptr(),
                    nrefs,
                    &mut nw,
                    err,
                )
            };
            if !st.is_ok() {
                // SAFETY: frees `out`.
                unsafe { sift_scube_free(out) };
                return st;
            }
            let mut wvec = vec![0u8; nr_usize];
            for &o in &ovec[..nw as usize] {
                wvec[o as usize] = 1;
            }
            nwant = nw as usize;
            ords = Some(ovec);
            want = Some(wvec);
        }
    }

    str_mut.clean = true;
    let mut prev = 0u64;
    let mut dirty = false;
    let mut total = 0u64;
    for w in 0..nwant {
        let i = match &ords {
            Some(ov) => ov[w] as usize,
            None => w,
        };
        let mut gen_val = 0u64;
        let mut id = 0u32;
        let mut found = false;
        // SAFETY: maps granule index to part.
        let st = unsafe {
            sift_rs_f2a_scope_gidx_part(
                m,
                refs[i].global_granule_idx,
                &mut gen_val,
                &mut id,
                &mut found,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return st;
        }
        if !found {
            continue;
        }
        if gen_val != prev {
            prev = gen_val;
            // SAFETY: checks if part is dirty.
            let st = unsafe { sift_f2a_ent_part_dirty(e, gen_val, &mut dirty, err) };
            if !st.is_ok() {
                // SAFETY: frees `out`.
                unsafe { sift_scube_free(out) };
                return st;
            }
            str_mut.clean &= !dirty;
        }
        if dirty {
            let mut dcnt = 0u32;
            // SAFETY: reads granule dead count.
            let st = unsafe {
                sift_f2a_ent_dead_count(e, refs[i].global_granule_idx, &mut nr[i], &mut dcnt, err)
            };
            if !st.is_ok() {
                // SAFETY: frees `out`.
                unsafe { sift_scube_free(out) };
                return st;
            }
            dc[i] = dcnt;
            total += u64::from(dcnt);
        }
    }
    str_mut.dead_total = total;
    let mut ok = true;
    if total > 0 && total <= SIFT_SCOPE_DELTA_ROOT_MAX {
        for w in 0..nwant {
            if !ok {
                break;
            }
            let i = match &ords {
                Some(ov) => ov[w] as usize,
                None => w,
            };
            if dc[i] > 0 {
                // SAFETY: subtracts/replaces granule `i`.
                match unsafe { apply_dead(out, m, rr, &refs[i], dc[i], nr[i], qr, e, str_mut, err) }
                {
                    Ok(v) => ok = v,
                    Err(st) => {
                        // SAFETY: frees `out`.
                        unsafe { sift_scube_free(out) };
                        return st;
                    }
                }
            }
        }
    }
    if total > SIFT_SCOPE_DELTA_ROOT_MAX || !ok {
        // SAFETY: `out` is valid.
        let shape = unsafe { (*out).shape };
        let mut sum = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: initializes `sum`.
        let st = unsafe { scube_init_inner(sum.as_mut_ptr(), shape, err) };
        if !st.is_ok() {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return st;
        }
        // SAFETY: frees old `out`.
        unsafe { sift_scube_free(out) };
        *str_mut = SiftScopeDeltaStatsC {
            dead_total: total,
            ..Default::default()
        };
        // SAFETY: sums L1 nodes.
        let st = unsafe {
            sum_nodes(
                m,
                rr,
                &refs,
                want.as_deref(),
                &dc,
                &nr,
                qr,
                e,
                sum.as_mut_ptr(),
                str_mut,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `sum`.
            unsafe { sift_scube_free(sum.as_mut_ptr()) };
            return st;
        }
        // SAFETY: moves `sum` into `out`.
        unsafe { *out = sum.assume_init() };
    }
    // SAFETY: `out` is valid.
    unsafe { *has_out = (*out).row_count > 0 };
    SiftStatus::Ok
}
