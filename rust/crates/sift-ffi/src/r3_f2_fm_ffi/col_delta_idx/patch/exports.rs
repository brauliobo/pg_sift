//! Split submodule of `patch`.

use super::*;

pub(super) unsafe fn walk_group_collect_leaves(
    patch: &CSiftColDeltaPatch,
    parent: *const i16,
    ncols: usize,
    seen: &mut [bool],
    out: &mut [c_int],
    n: &mut usize,
) {
    let mut cur = patch.val as usize as *const u8;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let end = unsafe { cur.add(patch.vlen as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { end.offset_from(cur) } < 2 {
        return;
    }
    let mut nb = [0u8; 2];
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(cur, nb.as_mut_ptr(), 2);
        cur = cur.add(2);
    }
    let nleaves = u16::from_ne_bytes(nb);
    for _ in 0..nleaves {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { end.offset_from(cur) } < 8 {
            return;
        }
        let mut lb = [0u8; 2];
        let mut cb = [0u8; 4];
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(cur, lb.as_mut_ptr(), 2) };
        let leaf_idx = u16::from_ne_bytes(lb) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let kind = u32::from(unsafe { *cur.add(2) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let is_elem = unsafe { *cur.add(3) } != 0;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(cur.add(4), cb.as_mut_ptr(), 4);
            cur = cur.add(8);
        }
        let count = u32::from_ne_bytes(cb);
        let mut note = || {
            if leaf_idx < ncols {
                if !seen[leaf_idx] && *n < out.len() {
                    seen[leaf_idx] = true;
                    out[*n] = leaf_idx as c_int;
                    *n += 1;
                }
                if is_elem && !parent.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let pcol = unsafe { *parent.add(leaf_idx) };
                    if pcol >= 0 && (pcol as usize) < ncols {
                        let pi = pcol as usize;
                        if !seen[pi] && *n < out.len() {
                            seen[pi] = true;
                            out[*n] = pcol as c_int;
                            *n += 1;
                        }
                    }
                }
            }
        };
        if is_elem && count == 0 {
            note();
            continue;
        }
        for j in 0..count {
            let mut cell = CSiftCell::default();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            if !unsafe { sift_cdi_decode_group_cell(&mut cur, end, kind, &mut cell) } {
                return;
            }
            if j == 0 {
                note();
            }
        }
    }
}

unsafe fn for_each_gran_patch(
    gm: *const CSiftColDeltaGranMap,
    mut f: impl FnMut(&CSiftColDeltaPatch) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut it = CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); 4],
        end: [ptr::null(); 4],
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_col_delta_patches_all(&mut it, gm) };
    loop {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { patch_next(&mut it) };
        if p.is_null() {
            break;
        }
        // SAFETY: `patch_next` returned a non-null pointer to a valid patch.
        f(unsafe { &*p })?;
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_cdi_gran_group_leaves`.
///
/// # Safety
/// `out` must have `max_out` writable entries; `gm` and `parent` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_gran_group_leaves(
    gm: *const CSiftColDeltaGranMap,
    parent: *const i16,
    ncols: c_int,
    out: *mut c_int,
    max_out: c_int,
) -> c_int {
    if gm.is_null() || ncols <= 0 || max_out <= 0 {
        return 0;
    }
    let nc = ncols as usize;
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let out_slice = unsafe { slice::from_raw_parts_mut(out, max_out as usize) };
    let mut seen: Vec<bool> = Vec::new();
    let mut n = 0usize;
    // SAFETY: iterates all patches in `gm`.
    let _ = unsafe {
        for_each_gran_patch(gm, |pr| {
            if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) == 0 {
                return Ok(());
            }
            if seen.is_empty() {
                seen.resize(nc, false);
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            walk_group_collect_leaves(pr, parent, nc, &mut seen, out_slice, &mut n);
            Ok(())
        })
    };
    n as c_int
}

/// FFI entrypoint for `sift_cdi_schema_parent`.
///
/// # Safety
/// `schema`, `cx`, `out` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_cdi_schema_parent(
    schema: *const CSiftColSchema,
    cx: *mut HostMemCtx,
    out: *mut *mut i16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sc = unsafe { &*schema };
        let n = sc.ncols.max(0) as usize;
        let parent: *mut i16 =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { r3_alloc(cx, n.max(1) * size_of::<i16>(), false, false)?.cast() };
        for c in 0..n {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *parent.add(c) = (*sc.cols.add(c)).parent };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = parent };
        Ok(())
    })
}

#[inline]
pub(super) unsafe fn patch_leaf(attnum: i16, ncols: c_int, leaf_attno: *const i16) -> c_int {
    if leaf_attno.is_null() {
        return c_int::from(attnum) - 1;
    }
    for c in 0..ncols {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *leaf_attno.add(c as usize) } == attnum {
            return c;
        }
    }
    -1
}

/// FFI entrypoint for `sift_cdi_patch_granule_att` and `sift_cdi_patch_granule`.
///
/// # Safety
/// All pointers must be valid or null as allowed by the C API; `err` valid or null.
pub unsafe extern "C" fn sift_rs_cdi_patch_granule_att(
    gm: *const CSiftColDeltaGranMap,
    ncols: c_int,
    parent: *const i16,
    leaf_attno: *const i16,
    views: *mut CColView,
    tids: *mut u64,
    n: c_int,
    cx: *mut HostMemCtx,
    load_leaves: *const c_void,
    load_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = ncols.max(0) as usize;
        let mut copied = vec![false; nc.max(1)];
        let mut orig_views: Vec<CColView> = Vec::new();
        if !load_leaves.is_null() && !gm.is_null() && ncols > 0 {
            let mut extra = vec![0i32; nc];
            let nextra =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_cdi_gran_group_leaves(gm, parent, ncols, extra.as_mut_ptr(), ncols) };
            if nextra > 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_cdi_load_leaves_try(
                            load_leaves,
                            load_ctx,
                            extra.as_ptr(),
                            nextra,
                            eb,
                        )
                    }
                })?;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { remap_tids_inner(gm, tids, n)? };
        // SAFETY: iterates all patches in `gm`.
        unsafe {
            for_each_gran_patch(gm, |pr| {
                let leaf = patch_leaf(pr.attnum, ncols, leaf_attno);
                patch_check(pr, n)?;
                if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                    if !parent.is_null() {
                        if orig_views.is_empty() {
                            orig_views.resize(
                                nc.max(1),
                                CColView {
                                    kind: 0,
                                    i: ptr::null(),
                                    f: ptr::null(),
                                    s: ptr::null(),
                                    slen: ptr::null(),
                                    isnull: ptr::null(),
                                    tag: ptr::null(),
                                    keyp: ptr::null(),
                                    xpay: ptr::null(),
                                    xplen: ptr::null(),
                                    dcode: ptr::null(),
                                    dict: ptr::null(),
                                },
                            );
                        }
                        for (c, ov) in orig_views.iter_mut().enumerate().take(nc) {
                            *ov = *views.add(c);
                        }
                        for c in 0..nc {
                            let pc = *parent.add(c);
                            if pc >= 0 && (pc as usize) < nc {
                                let pci = pc as usize;
                                let v_pc = &*views.add(pci);
                                if orig_views[pci].i == v_pc.i
                                    && !v_pc.i.is_null()
                                    && !v_pc.isnull.is_null()
                                {
                                    orig_views[pci].i = copy_buf(v_pc.i, n as usize, cx)?;
                                    orig_views[pci].isnull = copy_buf(v_pc.isnull, n as usize, cx)?;
                                }
                            }
                        }
                    }
                    let orig_ptr = if orig_views.is_empty() {
                        ptr::null()
                    } else {
                        orig_views.as_ptr()
                    };
                    patch_group_views(pr, ncols, parent, views, orig_ptr, &mut copied, n, cx)?;
                    return Ok(());
                }
                if leaf >= 0 && leaf < ncols {
                    let li = leaf as usize;
                    let v = &mut *views.add(li);
                    if !v.isnull.is_null() || !v.keyp.is_null() {
                        if !copied[li] {
                            copy_view(v, n as usize, cx)?;
                            copied[li] = true;
                        }
                        put_cell(v, pr, n as usize, cx)?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    })
}

/* ---- idx_exc.c: exception merging ---- */

pub(super) unsafe fn pruned_leaf_excs(
    gm: &CSiftColDeltaGranMap,
    pruned_leaf: &[bool],
    out: &mut Vec<CSiftVariantExcSummary>,
) {
    let ncols = pruned_leaf.len();
    let mut seen = vec![false; ncols];
    // SAFETY: iterates all patches in `gm`.
    let _ = unsafe {
        for_each_gran_patch(gm, |pr| {
            if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                let mut gseen = vec![false; ncols];
                let mut gleaves = vec![0i32; ncols];
                let mut ng = 0usize;
                walk_group_collect_leaves(
                    pr,
                    ptr::null(),
                    ncols,
                    &mut gseen,
                    &mut gleaves,
                    &mut ng,
                );
                for &lf in &gleaves[..ng] {
                    if lf >= 0 && (lf as usize) < ncols && pruned_leaf[lf as usize] {
                        seen[lf as usize] = true;
                    }
                }
            } else {
                let lf = c_int::from(pr.attnum) - 1;
                if lf >= 0 && (lf as usize) < ncols && pruned_leaf[lf as usize] {
                    seen[lf as usize] = true;
                }
            }
            Ok(())
        })
    };
    out.clear();
    for (leaf, &hit) in seen.iter().enumerate() {
        if hit {
            out.push(CSiftVariantExcSummary {
                granule: gm.granule_id,
                col: leaf as u16,
                class_flags: SIFT_EXC_CLS_VALID | (1u16 << SIFT_COLTAG_UNKNOWN),
                n_entries: 0,
                pad2: 0,
            });
        }
    }
}

#[inline]
pub(super) fn exc_cmp(a: &CSiftVariantExcSummary, b: &CSiftVariantExcSummary) -> Ordering {
    a.granule.cmp(&b.granule).then_with(|| a.col.cmp(&b.col))
}

/// FFI entrypoint for `sift_cdi_exceptions` (`idx_exc.c`).
///
/// # Safety
/// `pruned_leaf`, `nout`, `out` must be valid; `map`, `exc`, `err` valid or null.
pub unsafe extern "C" fn sift_rs_cdi_exceptions(
    map: *const CSiftColDeltaPartMap,
    exc: *const CSiftVariantExcSummary,
    nexc: c_int,
    pruned_leaf: *const bool,
    ncols: c_int,
    nout: *mut c_int,
    out_ptr: *mut *const CSiftVariantExcSummary,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *nout = nexc };
        if map.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ptr = exc };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let m = unsafe { &*map };
        let nc = ncols.max(0) as usize;
        let pruned = if nc == 0 {
            &[]
        } else {
            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
            unsafe { slice::from_raw_parts(pruned_leaf, nc) }
        };
        let mut cds = Vec::with_capacity(nc);
        let mut extra = 0usize;
        for gi in 0..m.ndirty_granules as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { pruned_leaf_excs(&*m.grans.add(gi), pruned, &mut cds) };
            extra += cds.len();
        }
        if extra == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ptr = exc };
            return Ok(());
        }
        let nexc_u = nexc.max(0) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let out: *mut CSiftVariantExcSummary = unsafe {
            r3_alloc(
                sift_r3_current_mcxt(),
                (nexc_u + extra) * size_of::<CSiftVariantExcSummary>(),
                false,
                false,
            )?
            .cast()
        };
        let mut n = 0usize;
        let mut i = 0usize;
        for gi in 0..m.ndirty_granules as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { pruned_leaf_excs(&*m.grans.add(gi), pruned, &mut cds) };
            for cd in &cds {
                while i < nexc_u {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let cur = unsafe { &*exc.add(i) };
                    match exc_cmp(cur, cd) {
                        Ordering::Less => {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { *out.add(n) = *cur };
                            n += 1;
                            i += 1;
                        }
                        Ordering::Equal => {
                            i += 1;
                            break;
                        }
                        Ordering::Greater => break,
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out.add(n) = *cd };
                n += 1;
            }
        }
        while i < nexc_u {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out.add(n) = *exc.add(i) };
            n += 1;
            i += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *nout = n as c_int;
            *out_ptr = out;
        }
        Ok(())
    })
}
