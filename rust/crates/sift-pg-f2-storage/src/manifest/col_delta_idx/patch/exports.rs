use super::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(super) unsafe fn walk_group_collect_leaves(
    patch: &CSiftColDeltaPatch,
    parent: *const i16,
    seen: &mut [bool],
    out: &mut [c_int],
    n: &mut usize,
) -> Result<(), SiftError> {
    let payload = group_payload(patch);
    let parents = unsafe { opt_slice(parent, seen.len()) };
    let mut note = |index: usize| {
        if let Some(hit) = seen.get_mut(index)
            && !*hit
            && let Some(slot) = out.get_mut(*n)
        {
            *hit = true;
            *slot = index as i32;
            *n += 1;
        }
    };
    walk_group(payload, |leaf, _, is_elem, j, _, _| {
        if j == 0 {
            let index = usize::from(leaf);
            note(index);
            if is_elem
                && let Some(&p) = parents.get(index)
                && p >= 0
            {
                note(p as usize);
            }
        }
        Ok(())
    })
}
unsafe fn for_each_gran_patch(
    gm: *const CSiftColDeltaGranMap,
    mut f: impl FnMut(&CSiftColDeltaPatch) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut it = CSiftColDeltaPatchIter {
            n: 0,
            at: [ptr::null(); 4],
            end: [ptr::null(); 4],
        };
        sift_col_delta_patches_all(&mut it, gm);
        loop {
            let p = patch_next(&mut it);
            if p.is_null() {
                break;
            }
            f(&*p)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_cdi_gran_group_leaves(
    gm: *const CSiftColDeltaGranMap,
    parent: *const i16,
    ncols: c_int,
    out: &mut [c_int],
    max_out: c_int,
) -> c_int {
    unsafe {
        if gm.is_null() || ncols <= 0 || max_out <= 0 {
            return 0;
        }
        let nc = ncols as usize;
        let out_slice = out;
        let mut seen: Vec<bool> = Vec::new();
        let mut n = 0usize;
        let _ = for_each_gran_patch(gm, |pr| {
            if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) == 0 {
                return Ok(());
            }
            if seen.is_empty() {
                seen.resize(nc, false);
            }
            walk_group_collect_leaves(pr, parent, &mut seen, out_slice, &mut n)
        });
        n as i32
    }
}
pub unsafe fn sift_rs_cdi_schema_parent(
    sc: &CSiftColSchema,
    cx: *mut HostMemCtx,
    out: &mut *mut i16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = sc.ncols.max(0) as usize;
        let parent: *mut i16 = try_alloc(cx, n.max(1) * size_of::<i16>(), false, false)?.cast();
        for c in 0..n {
            *parent.add(c) = (*sc.cols.add(c)).parent;
        }
        *out = parent;
        Ok(())
    }
}
#[inline]
pub(super) unsafe fn patch_leaf(attnum: i16, ncols: c_int, leaf_attno: *const i16) -> c_int {
    if leaf_attno.is_null() {
        return c_int::from(attnum) - 1;
    }
    for c in 0..ncols {
        if unsafe { *leaf_attno.add(c as usize) } == attnum {
            return c;
        }
    }
    -1
}

pub unsafe fn sift_rs_cdi_patch_granule_att(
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if gm.is_null() {
            return Ok(());
        }
        let nc = ncols.max(0) as usize;
        let has_children = !parent.is_null() && opt_slice(parent, nc).iter().any(|&pc| pc >= 0);
        if !load_leaves.is_null() && has_children {
            let mut extra = vec![0i32; nc];
            let nextra = sift_cdi_gran_group_leaves(
                gm,
                parent,
                ncols,
                opt_slice_mut(extra.as_mut_ptr(), nc),
                ncols,
            );
            if nextra > 0 {
                sift_r3_cdi_load_leaves_try(load_leaves, load_ctx, extra.as_ptr(), nextra)?;
            }
        }
        remap_tids_inner(gm, tids, n)?;
        let bloom = (*gm).attnum_bloom;
        if !parent.is_null() && !has_children {
            let mut any_match = false;
            for c in 0..nc {
                let v = &*views.add(c);
                if v.isnull.is_null() && v.keyp.is_null() {
                    continue;
                }
                let att = if leaf_attno.is_null() {
                    (c as i16) + 1
                } else {
                    *leaf_attno.add(c)
                };
                if (bloom & crate::manifest::col_delta::cd_att_bit(att)) != 0 {
                    any_match = true;
                    break;
                }
            }
            if !any_match {
                return Ok(());
            }
        }
        let mut copied = vec![false; nc.max(1)];
        let mut orig_views: Vec<CColView> = Vec::new();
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
                    for &pc in opt_slice(parent, nc) {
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
        Ok(())
    }
}
/* ---- idx_exc.c: exception merging ---- */
pub(super) fn pruned_leaf_excs(
    gm: &CSiftColDeltaGranMap,
    pruned_leaf: &[bool],
    out: &mut Vec<CSiftVariantExcSummary>,
) {
    let ncols = pruned_leaf.len();
    let mut seen = vec![false; ncols];
    let _ = unsafe {
        for_each_gran_patch(gm, |pr| {
            if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                let mut gseen = vec![false; ncols];
                let mut gleaves = vec![0i32; ncols];
                let mut ng = 0usize;
                walk_group_collect_leaves(pr, ptr::null(), &mut gseen, &mut gleaves, &mut ng)?;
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
pub unsafe fn sift_rs_cdi_exceptions(
    map: *const CSiftColDeltaPartMap,
    exc: *const CSiftVariantExcSummary,
    nexc: c_int,
    pruned_leaf: *const bool,
    ncols: c_int,
    nout: *mut c_int,
    out_ptr: *mut *const CSiftVariantExcSummary,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *nout = nexc;
        if map.is_null() {
            *out_ptr = exc;
            return Ok(());
        }
        let m = &*map;
        let nc = ncols.max(0) as usize;
        let pruned = if nc == 0 {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(pruned_leaf, nc)
        };
        let mut cds = Vec::with_capacity(nc);
        let mut extra = 0usize;
        for gi in 0..m.ndirty_granules as usize {
            pruned_leaf_excs(&*m.grans.add(gi), pruned, &mut cds);
            extra += cds.len();
        }
        if extra == 0 {
            *out_ptr = exc;
            return Ok(());
        }
        let nexc_u = nexc.max(0) as usize;
        let out: *mut CSiftVariantExcSummary = try_alloc(
            sift_r3_current_mcxt(),
            (nexc_u + extra) * size_of::<CSiftVariantExcSummary>(),
            false,
            false,
        )?
        .cast();
        let mut n = 0usize;
        let mut rem = sift_pg_base::guard::opt_slice(exc, nexc_u);
        for gi in 0..m.ndirty_granules as usize {
            pruned_leaf_excs(&*m.grans.add(gi), pruned, &mut cds);
            for cd in &cds {
                while let Some((cur, tail)) = rem.split_first() {
                    match exc_cmp(cur, cd) {
                        Ordering::Less => {
                            *out.add(n) = *cur;
                            n += 1;
                            rem = tail;
                        }
                        Ordering::Equal => {
                            rem = tail;
                            break;
                        }
                        Ordering::Greater => break,
                    }
                }
                *out.add(n) = *cd;
                n += 1;
            }
        }
        for cur in rem {
            *out.add(n) = *cur;
            n += 1;
        }
        *nout = n as i32;
        *out_ptr = out;
        Ok(())
    }
}
