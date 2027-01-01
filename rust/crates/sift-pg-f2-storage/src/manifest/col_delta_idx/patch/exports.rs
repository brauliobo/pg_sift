use super::*;
use sift_pg_base::guard::opt_slice_mut;

use sift_pg_base::pg::McxtRef;
pub(super) fn walk_group_collect_leaves(
    patch: &CSiftColDeltaPatch,
    parents: &[i16],
    seen: &mut [bool],
    out: &mut [c_int],
    n: &mut usize,
) -> Result<(), SiftError> {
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
    sift_rs_cdi_walk_group(patch, |leaf, _, is_elem, j, _, _| {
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
    gm: &CSiftColDeltaGranMap,
    mut f: impl FnMut(&CSiftColDeltaPatch) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
        sift_col_delta_patches_all(&mut it, gm);
        while let Some(p) = patch_next(&mut it) {
            f(p)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_cdi_gran_group_leaves(gm: &CSiftColDeltaGranMap, parent: &[i16], out: &mut [c_int]) -> c_int {
    unsafe {
        if parent.is_empty() || out.is_empty() {
            return 0;
        }
        let mut seen: Vec<bool> = Vec::new();
        let mut n = 0usize;
        let _ = for_each_gran_patch(gm, |pr| {
            if (pr.flags & SIFT_CDCOL_GROUP_REPLACE) == 0 {
                return Ok(());
            }
            if seen.is_empty() {
                seen.resize(parent.len(), false);
            }
            walk_group_collect_leaves(pr, parent, &mut seen, out, &mut n)
        });
        n as i32
    }
}
pub(crate) unsafe fn load_group_leaves(
    gm: &CSiftColDeltaGranMap,
    parents: Option<&[i16]>,
    load: impl FnOnce(&[i32]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if let Some(parents) = parents.filter(|p| p.iter().any(|&pc| pc >= 0)) {
        let mut extra = vec![0; parents.len()];
        let count = unsafe { sift_cdi_gran_group_leaves(gm, parents, &mut extra) };
        if count > 0 {
            load(&extra[..count as usize])?;
        }
    }
    Ok(())
}
pub fn sift_rs_cdi_schema_parent<'a>(sc: &CSiftColSchema, cx: McxtRef<'a>) -> Result<&'a [i16], SiftError> {
    let cols = sc.cols();
    let parents = cx.alloc_zeroed_slice::<i16>(cols.len())?;
    for (slot, col) in parents.iter_mut().zip(cols) {
        *slot = col.parent;
    }
    Ok(parents)
}
pub unsafe fn sift_rs_cdi_patch_granule_att(
    gm: &CSiftColDeltaGranMap,
    parent: Option<&[i16]>,
    leaf_attno: Option<&[i16]>,
    views: &mut [CColView],
    tids: Option<&mut [u64]>,
    n: c_int,
    cx: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nc = views.len();
        let grouped = parent.filter(|parents| parents.iter().any(|&pc| pc >= 0));
        if let Some(tids) = tids {
            sift_rs_cdi_remap_tids(gm, &mut tids[..n as usize])?;
        }
        let bloom = gm.attnum_bloom;
        if parent.is_some() && grouped.is_none() {
            let mut any_match = false;
            for (c, v) in views.iter().enumerate() {
                if v.isnull.is_null() && v.keyp.is_null() {
                    continue;
                }
                let att = leaf_attno.map_or_else(|| (c as i16) + 1, |attrs| attrs[c]);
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

        let parent = parent.unwrap_or_default();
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
                let leaf = match leaf_attno {
                    Some(attrs) => attrs.iter().position(|&att| att == pr.attnum),
                    None => usize::try_from(i32::from(pr.attnum) - 1).ok(),
                };
                let Some(leaf) = leaf else { return Ok(()) };
                let Some(v) = views.get_mut(leaf).filter(|v| is_loaded(v)) else { return Ok(()) };
                own(v, leaf)?;
                if !v.keyp.is_null() {
                    opt_slice_mut(v.keyp.cast_mut(), rows)[row] = (pr.flags & SIFT_CDCOL_KEY_ABSENT) == 0;
                }
                return put_cell(v, (pr.attnum, col_kind(pr.flags)), &patch_cell(pr), row, rows, cx);
            }
            if elements.is_empty() {
                elements = PatchedElements::of_parents(views, parent, rows);
            }
            sift_rs_cdi_walk_group(pr, |leaf, kind, is_elem, j, count, cell| {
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
            sift_rs_cdi_walk_group(pr, |leaf, kind, is_elem, j, _, cell| {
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
                walk_group_collect_leaves(pr, &[], &mut gseen, &mut gleaves, &mut ng)?;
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
                _pad: 0,
            });
        }
    }
}
#[inline]
pub(super) fn exc_cmp(a: &CSiftVariantExcSummary, b: &CSiftVariantExcSummary) -> Ordering {
    a.granule.cmp(&b.granule).then_with(|| a.col.cmp(&b.col))
}
pub unsafe fn sift_rs_cdi_exceptions<'a>(
    map: Option<&CSiftColDeltaPartMap>,
    exc: &'a [CSiftVariantExcSummary],
    pruned: &[bool],
    cx: McxtRef<'a>,
) -> Result<&'a [CSiftVariantExcSummary], SiftError> {
    let Some(m) = map else { return Ok(exc) };
    let grans = unsafe { opt_slice(m.grans, m.ndirty_granules as usize) };
    let mut cds = Vec::with_capacity(pruned.len());
    let mut rem = exc.iter().peekable();
    let mut out = sift_pg_base::pg::PgVec::with_capacity_in(cx, 0)?;
    for granule in grans {
        pruned_leaf_excs(granule, pruned, &mut cds);
        for cd in &cds {
            while let Some(&cur) = rem.peek() {
                match exc_cmp(cur, cd) {
                    Ordering::Less => {
                        out.push(*cur)?;
                        rem.next();
                    }
                    Ordering::Equal => {
                        rem.next();
                        break;
                    }
                    Ordering::Greater => break,
                }
            }
            out.push(*cd)?;
        }
    }
    if out.is_empty() {
        return Ok(exc);
    }
    for cur in rem {
        out.push(*cur)?;
    }
    Ok(out.into_slice()?.leak())
}
