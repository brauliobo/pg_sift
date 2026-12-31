use super::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::xact;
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
        let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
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
        let n = sc.ncols();
        let parent: *mut i16 = try_alloc(cx, n.max(1) * size_of::<i16>(), false, false)?.cast();
        for c in 0..n {
            *parent.add(c) = (sc.cols()[c]).parent;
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
    load_leaves: Option<crate::manifest::fm_entry::LoadLeavesFn>,
    load_ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if gm.is_null() {
            return Ok(());
        }
        let nc = ncols.max(0) as usize;
        let has_children = !parent.is_null() && opt_slice(parent, nc).iter().any(|&pc| pc >= 0);
        if let Some(load_leaves) = load_leaves
            && has_children
        {
            let mut extra = vec![0i32; nc];
            let nextra = sift_cdi_gran_group_leaves(gm, parent, ncols, opt_slice_mut(extra.as_mut_ptr(), nc), ncols);
            if nextra > 0 {
                sift_r3_cdi_load_leaves_try(load_leaves, load_ctx, extra.as_ptr(), nextra)?;
            }
        }
        sift_rs_cdi_remap_tids(gm, tids, n)?;
        let bloom = (*gm).attnum_bloom;
        if !parent.is_null() && !has_children {
            let mut any_match = false;
            for c in 0..nc {
                let v = &*views.add(c);
                if v.isnull.is_null() && v.keyp.is_null() {
                    continue;
                }
                let att = if leaf_attno.is_null() { (c as i16) + 1 } else { *leaf_attno.add(c) };
                if (bloom & crate::manifest::col_delta::cd_att_bit(att)) != 0 {
                    any_match = true;
                    break;
                }
            }
            if !any_match {
                return Ok(());
            }
        }
        let mut copied = vec![false; nc];
        let views = opt_slice_mut(views, nc);
        let parent = opt_slice(parent, nc);
        let rows = n as usize;
        let mut elements: Vec<Option<PatchedElements>> = Vec::new();
        let mut own = |v: &mut CColView, leaf: usize| match core::mem::replace(&mut copied[leaf], true) {
            true => Ok(()),
            false => splice_view(v, &[], rows, cx),
        };
        for_each_gran_patch(gm, |pr| {
            patch_check(pr, n)?;
            let row = usize::from(pr.row_ordinal);
            if !is_group(pr) {
                let leaf = usize::try_from(patch_leaf(pr.attnum, ncols, leaf_attno)).unwrap_or(nc);
                let Some(v) = views.get_mut(leaf).filter(|v| is_loaded(v)) else { return Ok(()) };
                own(v, leaf)?;
                if !v.keyp.is_null() {
                    set(v.keyp, rows, row, (pr.flags & SIFT_CDCOL_KEY_ABSENT) == 0);
                }
                return put_cell(v, (pr.attnum, col_kind(pr.flags)), &patch_cell(pr), row, rows, cx);
            }
            if elements.is_empty() {
                elements = PatchedElements::of_parents(views, parent, rows);
            }
            walk_group(group_payload(pr), |leaf, kind, is_elem, j, count, cell| {
                let li = usize::from(leaf);
                let Some(v) = views.get_mut(li).filter(|v| j == 0 && is_loaded(v)) else { return Ok(()) };
                if is_elem {
                    return elements_of(&mut elements, parent, li).map_or(Ok(()), |e| e.change(row, count as usize));
                }
                own(v, li)?;
                cell.map_or(Ok(()), |cell| put_group_cell_of(v, (leaf, kind), cell, row, rows, cx))
            })
        })?;
        elements.iter_mut().for_each(|e| *e = e.take().filter(PatchedElements::is_changed));
        if elements.iter().all(Option::is_none) {
            return Ok(());
        }
        for (li, v) in views.iter_mut().enumerate().filter(|(_, v)| is_loaded(v)) {
            if let Some(e) = elements_of(&mut elements, parent, li) {
                let (changes, n) = e.changes();
                splice_view(v, changes, n, cx)?;
            }
        }
        for_each_gran_patch(gm, |pr| {
            if !is_group(pr) {
                return Ok(());
            }
            let mut place = None;
            walk_group(group_payload(pr), |leaf, kind, is_elem, j, _, cell| {
                let li = usize::from(leaf);
                let Some(v) = views.get_mut(li).filter(|v| is_elem && is_loaded(v)) else { return Ok(()) };
                if j == 0 {
                    place = elements_of(&mut elements, parent, li)
                        .and_then(|e| Some((e.start_of(pr.row_ordinal.into())?, e.total())));
                }
                let (Some((start, total)), Some(cell)) = (place, cell) else { return Ok(()) };
                put_group_cell_of(v, (leaf, kind), cell, start + j as usize, total, cx)
            })
        })
    }
}
fn elements_of<'a>(
    elements: &'a mut [Option<PatchedElements>],
    parent: &[i16],
    leaf: usize,
) -> Option<&'a mut PatchedElements> {
    elements.get_mut(usize::try_from(*parent.get(leaf)?).ok()?)?.as_mut()
}
fn patch_cell(p: &CSiftColDeltaPatch) -> CSiftCell {
    CSiftCell {
        isnull: (p.flags & SIFT_CDCOL_IS_NULL) != 0,
        tag: if (p.flags & SIFT_CDCOL_HAS_TAG) != 0 { p.tag } else { 0 },
        i: p.val_bits as i64,
        f: f64::from_bits(p.val_bits),
        s: p.val_bits as usize as *const _,
        slen: u32::from(p.vlen),
        ..CSiftCell::default()
    }
}
/* ---- idx_exc.c: exception merging ---- */
pub(super) fn pruned_leaf_excs(gm: &CSiftColDeltaGranMap, pruned_leaf: &[bool], out: &mut Vec<CSiftVariantExcSummary>) {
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
        let pruned = if nc == 0 { &[] } else { sift_pg_base::guard::opt_slice(pruned_leaf, nc) };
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
        let out: *mut CSiftVariantExcSummary =
            try_alloc(xact::current_context(), (nexc_u + extra) * size_of::<CSiftVariantExcSummary>(), false, false)?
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
