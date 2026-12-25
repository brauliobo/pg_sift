//! Live C-ABI FFI exports for derived-list and map+row element cube planning
//! (split from `preagg_elem.rs`).

use core::ffi::c_int;
use core::slice;

use sift_f2_preagg::wire::{
    SIFT_PAG_ENUM_SLOTS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS,
    SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST,
};

use super::preagg_distinct::SiftDictEnc;
use super::preagg_elem::{
    PAG_MAP_GROUPS, PAG_MAP_ROW_DIMS, PAG_MAP_ROW_ELEM_GROUPS, PAG_MAP_ROW_GROUPS,
    SIFT_PAG_DERIVED_CARD, SIFT_PCUBE_KIND, add_cube_group, add_map_row_cube, attach_elem_enum,
    best_nullflag_leaf, cube_exists_group, date_time_leaf, elem_cube_flags, joint_fits_group,
    pick_enum_leaf, sort_entity_leaf,
};
use super::preagg_plan::{
    SIFT_CELL_INT, SIFT_CHINT_AUTO, SIFT_PAG_DECLARED_GROUPS, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_MONTH, SIFT_PDIM_NULLFLAG, SiftPreaggPlan, SiftRows, sift_pag_derived_dist,
    sift_pag_dict_codes_kept,
};

/// Plans preaggregate cubes for a derived list lookup part.
///
/// # Safety
/// All pointers must be valid per the C `sift_pag_plan_derived` contract.
pub(crate) unsafe fn sift_pag_plan_derived(
    rows: *const SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: *mut SiftPreaggPlan,
    fk: c_int,
    month: c_int,
    nout: c_int,
    raw: *const c_int,
    row_card: *const u8,
) -> bool {
    // SAFETY: `rows` and `plan` are valid.
    let r = unsafe { &*rows };
    // SAFETY: `plan` is valid and writable.
    let pl = unsafe { &mut *plan };
    let first = r.ncols - nout;
    // SAFETY: `first < r.ncols`.
    let group1 = unsafe { (*r.cols.add(first as usize)).group1 };
    let flags = SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT;
    // SAFETY: `raw` holds 2 entries.
    let enum_exclude = unsafe { [*raw, *raw.add(1)] };
    // SAFETY: valid inputs.
    let enum_leaf = unsafe { pick_enum_leaf(r, dicts, group1, &enum_exclude) };
    let mut dist: [c_int; SIFT_PREAGG_MAX_DIST] = [0; SIFT_PREAGG_MAX_DIST];
    // SAFETY: valid inputs.
    let ndist =
        unsafe { sift_pag_derived_dist(rows, dicts, first, dist.as_mut_ptr()) }.max(0) as usize;

    pl.ncols = r.ncols;
    for n in 1..=(nout.max(0) as usize) {
        let dims = [fk, month, first, first + 1];
        let kinds = [
            SIFT_PDIM_INT64,
            SIFT_PDIM_MONTH,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
        ];
        if month >= 0 {
            let cap = if n == 1 { 4096 } else { 8192 };
            // SAFETY: valid inputs.
            unsafe {
                add_cube_group(
                    r,
                    pl,
                    flags,
                    group1,
                    &dims[..n + 2],
                    &kinds[..n + 2],
                    cap,
                    &[],
                );
            }
        }
        // SAFETY: valid inputs.
        unsafe {
            add_cube_group(
                r,
                pl,
                flags,
                group1,
                &dims[2..2 + n],
                &kinds[2..2 + n],
                4096,
                &dist[..ndist],
            );
        }
    }
    pl.exempt = (1u64 << pl.ncubes) - 1;

    let mut best: [(c_int, u8, u32); PAG_MAP_ROW_DIMS] = [(0, 0, 0); PAG_MAP_ROW_DIMS];
    if month >= 0 {
        for c in 0..(first.max(0) as usize) {
            let ci_i = c as c_int;
            // SAFETY: `c < first`.
            let rc = unsafe { *row_card.add(c) };
            // SAFETY: `c < r.ncols`.
            let col = unsafe { &*r.cols.add(c) };
            if ci_i == fk
                || ci_i == month
                || rc == 0
                || col.hint != SIFT_CHINT_AUTO
                || !col.promo.is_null()
                || col.scale != 0
            {
                continue;
            }
            let (card, kind) = if col.kind == SIFT_CELL_INT {
                (u32::from(rc), SIFT_PDIM_INT64)
            } else {
                // SAFETY: `c < r.ncols`.
                let dp = unsafe { *dicts.add(c) };
                // SAFETY: valid pointers.
                if unsafe { sift_pag_dict_codes_kept(col, dp) } {
                    // SAFETY: `dp` is non-null.
                    (unsafe { (*dp).n }, SIFT_PDIM_DICT32)
                } else {
                    continue;
                }
            };
            if card <= 1 || card > SIFT_PAG_DERIVED_CARD {
                continue;
            }
            for i in 0..PAG_MAP_ROW_DIMS {
                if best[i].2 == 0 || card < best[i].2 {
                    for j in ((i + 1)..PAG_MAP_ROW_DIMS).rev() {
                        best[j] = best[j - 1];
                    }
                    best[i] = (ci_i, kind, card);
                    break;
                }
            }
        }
    }
    for &(leaf, kind, card) in &best {
        if card == 0 {
            break;
        }
        // SAFETY: valid inputs.
        unsafe {
            add_cube_group(
                r,
                pl,
                flags,
                group1,
                &[fk, month, leaf, first],
                &[SIFT_PDIM_INT64, SIFT_PDIM_MONTH, kind, SIFT_PDIM_DICT32],
                4096,
                &[],
            );
        }
        if nout == 2 {
            // SAFETY: valid inputs.
            unsafe {
                add_cube_group(
                    r,
                    pl,
                    flags,
                    group1,
                    &[fk, leaf, first, first + 1],
                    &[SIFT_PDIM_INT64, kind, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32],
                    4096,
                    &[],
                );
                add_cube_group(
                    r,
                    pl,
                    flags,
                    group1,
                    &[month, leaf, first, first + 1],
                    &[SIFT_PDIM_MONTH, kind, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32],
                    4096,
                    &[fk],
                );
            }
        }
    }
    if enum_leaf >= 0 {
        for i in 0..(pl.ncubes.max(0) as usize) {
            let cd = &mut pl.cube[i];
            cd.flags |= SIFT_PCUBE_ELEM_ENUM
                | if cd.bin_meas != 0 {
                    SIFT_PCUBE_ELEM_ENUM_NN
                } else {
                    0
                };
            cd.enum_leaf = enum_leaf as u16;
        }
    }
    pl.ncubes != 0
}

fn dims_push(
    dims: &mut [c_int; SIFT_PREAGG_MAX_DIMS],
    dkind: &mut [u8; SIFT_PREAGG_MAX_DIMS],
    nd: &mut usize,
    dim: c_int,
    kind: u8,
) -> bool {
    if dim < 0 {
        return true;
    }
    if *nd >= SIFT_PREAGG_MAX_DIMS {
        return false;
    }
    dims[*nd] = dim;
    dkind[*nd] = kind;
    *nd += 1;
    true
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_elem_combo_group(
    rows: &SiftRows,
    plan: &mut SiftPreaggPlan,
    flags: u8,
    group1: u16,
    nf_leaf: c_int,
    d0: c_int,
    k0: u8,
    d1: c_int,
    k1: u8,
    elem_leaf: c_int,
    elem_kind: u8,
    groups: u32,
    dist: &[c_int],
) {
    if (plan.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
        return;
    }
    let mut dims: [c_int; SIFT_PREAGG_MAX_DIMS] = [0; SIFT_PREAGG_MAX_DIMS];
    let mut dkind = [0u8; SIFT_PREAGG_MAX_DIMS];
    let mut nd = 0usize;
    let _ = dims_push(&mut dims, &mut dkind, &mut nd, nf_leaf, SIFT_PDIM_NULLFLAG);
    let _ = dims_push(&mut dims, &mut dkind, &mut nd, d0, k0);
    let _ = dims_push(&mut dims, &mut dkind, &mut nd, d1, k1);
    if !dims_push(&mut dims, &mut dkind, &mut nd, elem_leaf, elem_kind) {
        return;
    }
    // SAFETY: valid inputs.
    if !unsafe { cube_exists_group(Some(rows), plan, flags, group1, &dims[..nd], &dkind[..nd]) } {
        // SAFETY: valid inputs.
        unsafe {
            add_cube_group(
                rows,
                plan,
                flags,
                group1,
                &dims[..nd],
                &dkind[..nd],
                groups,
                dist,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_elem_combo(
    rows: &SiftRows,
    plan: &mut SiftPreaggPlan,
    flags: u8,
    nf_leaf: c_int,
    d0: c_int,
    k0: u8,
    d1: c_int,
    k1: u8,
    elem_leaf: c_int,
    elem_kind: u8,
    groups: u32,
    dist: &[c_int],
) {
    // SAFETY: `elem_leaf < rows.ncols`.
    let g1 = unsafe { (*rows.cols.add(elem_leaf as usize)).group1 };
    // SAFETY: valid inputs.
    unsafe {
        add_elem_combo_group(
            rows, plan, flags, g1, nf_leaf, d0, k0, d1, k1, elem_leaf, elem_kind, groups, dist,
        );
    }
}

unsafe fn is_primary_bucket_cube(rows: &SiftRows, plan: &SiftPreaggPlan, k: usize) -> bool {
    let cd = &plan.cube[k];
    if cd.ndims != 1 || cd.bin_meas == 0 {
        return false;
    }
    if (cd.flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS {
        return true;
    }
    if (cd.flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_KIND {
        return false;
    }
    // SAFETY: `cd.dim_leaf[0] < rows.ncols`.
    let g1 = unsafe { (*rows.cols.add(usize::from(cd.dim_leaf[0]))).group1 };
    for j in 0..k {
        let cj = &plan.cube[j];
        if cj.ndims == 1 && (cj.flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_KIND {
            // SAFETY: `cj.dim_leaf[0] < rows.ncols`.
            if unsafe { (*rows.cols.add(usize::from(cj.dim_leaf[0]))).group1 } == g1 {
                return false;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_map_row_dim_cubes(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: &mut SiftPreaggPlan,
    flags: u8,
    g1: u16,
    nf_leaf: c_int,
    ent_leaf: c_int,
    mon_leaf: c_int,
    elem_leaf: c_int,
    elem_kind: u8,
    cand_dims: &[c_int],
    cand_kinds: &[u8],
    dist: &[c_int],
) {
    let groups = if flags == SIFT_PCUBE_ELEMENTS {
        PAG_MAP_ROW_ELEM_GROUPS
    } else {
        PAG_MAP_ROW_GROUPS
    };
    let mut emitted = 0usize;
    for i in 0..cand_dims.len() {
        if emitted >= PAG_MAP_ROW_DIMS || (plan.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
            break;
        }
        let rdim = cand_dims[i];
        let rkind = cand_kinds[i];
        if rdim == ent_leaf || rdim == mon_leaf || rdim == nf_leaf || rdim < 0 || rdim >= rows.ncols
        {
            continue;
        }
        let mut dims: [c_int; SIFT_PREAGG_MAX_DIMS] = [0; SIFT_PREAGG_MAX_DIMS];
        let mut dkind = [0u8; SIFT_PREAGG_MAX_DIMS];
        let mut nd = 0usize;
        if flags == SIFT_PCUBE_KIND {
            let _ = dims_push(&mut dims, &mut dkind, &mut nd, nf_leaf, SIFT_PDIM_NULLFLAG);
        }
        let _ = dims_push(&mut dims, &mut dkind, &mut nd, ent_leaf, SIFT_PDIM_INT64);
        let _ = dims_push(&mut dims, &mut dkind, &mut nd, mon_leaf, SIFT_PDIM_MONTH);
        if !dims_push(&mut dims, &mut dkind, &mut nd, rdim, rkind)
            || !dims_push(&mut dims, &mut dkind, &mut nd, elem_leaf, elem_kind)
        {
            continue;
        }
        // SAFETY: valid inputs.
        let exists =
            unsafe { cube_exists_group(Some(rows), plan, flags, g1, &dims[..nd], &dkind[..nd]) };
        // SAFETY: valid inputs.
        let fits = !exists
            && unsafe {
                joint_fits_group(rows, dicts, flags, g1, &dims[..nd], &dkind[..nd], groups)
            };
        if !fits {
            continue;
        }
        // SAFETY: valid inputs.
        unsafe {
            add_cube_group(
                rows,
                plan,
                flags,
                g1,
                &dims[..nd],
                &dkind[..nd],
                groups,
                dist,
            );
            if flags == SIFT_PCUBE_KIND {
                let last = (plan.ncubes - 1) as usize;
                attach_elem_enum(rows, dicts, &mut plan.cube[last], g1);
            }
        }
        emitted += 1;
    }
}

/// Adds map+row and list+row composite cubes to `plan`.
///
/// # Safety
/// All array pointers must satisfy the C `sift_pag_add_map_row_cubes` contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pag_add_map_row_cubes(
    rows: *const SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: *mut SiftPreaggPlan,
    row_first: c_int,
    row_last: c_int,
    rank: *const u32,
    cand_dims: *const c_int,
    cand_kinds: *const u8,
    ncand: c_int,
    dist: *const c_int,
    ndist: c_int,
) {
    // SAFETY: `rows` and `plan` are valid.
    let r = unsafe { &*rows };
    // SAFETY: `plan` is valid and writable.
    let pl = unsafe { &mut *plan };
    let rf = row_first.max(0) as usize;
    let rl = row_last.max(0) as usize;
    let rank_s = if rank.is_null() {
        &[]
    } else {
        // SAFETY: `rank` covers `row_last` entries.
        unsafe { slice::from_raw_parts(rank, rl) }
    };
    let ncu = ncand.max(0) as usize;
    // SAFETY: caller guarantees `cand_dims` holds `ncu` readable elements when non-null.
    let cdims = unsafe { crate::guard::opt_slice(cand_dims, ncu) };
    // SAFETY: caller guarantees `cand_kinds` holds `ncu` readable elements when non-null.
    let ckinds = unsafe { crate::guard::opt_slice(cand_kinds, ncu) };
    let dist_s = if ndist <= 0 || dist.is_null() {
        &[]
    } else {
        // SAFETY: `dist` holds `ndist` entries.
        unsafe { slice::from_raw_parts(dist, ndist as usize) }
    };

    let nelem = pl.ncubes.max(0) as usize;
    let nf_leaf = if rf < rl {
        best_nullflag_leaf(pl, rf, rl)
    } else {
        -1
    };
    // SAFETY: `r` is valid.
    let ent_leaf = unsafe { sort_entity_leaf(r, nf_leaf) };
    // SAFETY: `r` is valid.
    let mon_leaf = unsafe { date_time_leaf(r, nf_leaf, ent_leaf) };
    let ent_dist: Vec<c_int> = if ent_leaf >= 0 {
        dist_s
            .iter()
            .copied()
            .filter(|&d| d != ent_leaf)
            .take(SIFT_PREAGG_MAX_DIST)
            .collect()
    } else {
        dist_s.to_vec()
    };

    let primary_bucket = |k: usize, pl: &SiftPreaggPlan| -> Option<(u8, c_int, u8, u16)> {
        // SAFETY: `r` is valid.
        if !unsafe { is_primary_bucket_cube(r, pl, k) } {
            return None;
        }
        let flags = pl.cube[k].flags & SIFT_PCUBE_KIND;
        let el = c_int::from(pl.cube[k].dim_leaf[0]);
        let ek = pl.cube[k].dim_kind[0];
        // SAFETY: `el < r.ncols`.
        let g1 = unsafe { (*r.cols.add(el as usize)).group1 };
        Some((flags, el, ek, g1))
    };

    for k in 0..nelem {
        if (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
            break;
        }
        let Some((flags, el, ek, g1)) = primary_bucket(k, pl) else {
            continue;
        };

        if flags == SIFT_PCUBE_ELEMENTS && rf < rl {
            // SAFETY: valid inputs.
            unsafe { add_map_row_cube(r, dicts, pl, rf, rl, rank_s, k, dist_s) };
        }
        let before = pl.ncubes as usize;
        if flags == SIFT_PCUBE_KIND && nf_leaf >= 0 {
            // SAFETY: valid inputs.
            unsafe {
                add_elem_combo(
                    r,
                    pl,
                    flags,
                    nf_leaf,
                    -1,
                    0,
                    -1,
                    0,
                    el,
                    ek,
                    PAG_MAP_GROUPS,
                    dist_s,
                );
            }
        }
        for (d1, k1, d2, k2) in [
            (ent_leaf, SIFT_PDIM_INT64, -1, 0),
            (mon_leaf, SIFT_PDIM_MONTH, -1, 0),
            (ent_leaf, SIFT_PDIM_INT64, mon_leaf, SIFT_PDIM_MONTH),
        ] {
            if d1 >= 0 && (d2 >= 0 || k2 == 0) {
                // SAFETY: valid inputs.
                unsafe {
                    add_elem_combo(
                        r,
                        pl,
                        flags,
                        nf_leaf,
                        d1,
                        k1,
                        d2,
                        k2,
                        el,
                        ek,
                        PAG_MAP_ROW_GROUPS,
                        dist_s,
                    );
                }
            }
        }
        if flags == SIFT_PCUBE_KIND {
            for j in before..(pl.ncubes as usize) {
                // SAFETY: valid inputs.
                unsafe { attach_elem_enum(r, dicts, &mut pl.cube[j], g1) };
            }
        }
        if flags == SIFT_PCUBE_KIND {
            let before = pl.ncubes as usize;
            if ent_leaf >= 0 && mon_leaf >= 0 {
                // SAFETY: valid inputs.
                unsafe {
                    add_elem_combo_group(
                        r,
                        pl,
                        flags,
                        g1,
                        nf_leaf,
                        ent_leaf,
                        SIFT_PDIM_INT64,
                        mon_leaf,
                        SIFT_PDIM_MONTH,
                        -1,
                        0,
                        PAG_MAP_ROW_GROUPS,
                        &ent_dist,
                    );
                }
            }
            if ent_leaf >= 0 {
                // SAFETY: valid inputs.
                unsafe {
                    add_elem_combo_group(
                        r,
                        pl,
                        flags,
                        g1,
                        nf_leaf,
                        ent_leaf,
                        SIFT_PDIM_INT64,
                        -1,
                        0,
                        -1,
                        0,
                        PAG_MAP_ROW_GROUPS,
                        &ent_dist,
                    );
                }
            }
            if mon_leaf >= 0 {
                // SAFETY: valid inputs.
                unsafe {
                    add_elem_combo_group(
                        r,
                        pl,
                        flags,
                        g1,
                        nf_leaf,
                        mon_leaf,
                        SIFT_PDIM_MONTH,
                        -1,
                        0,
                        -1,
                        0,
                        PAG_MAP_ROW_GROUPS,
                        dist_s,
                    );
                }
            }
            // SAFETY: valid inputs.
            unsafe {
                add_elem_combo_group(
                    r,
                    pl,
                    flags,
                    g1,
                    nf_leaf,
                    -1,
                    0,
                    -1,
                    0,
                    -1,
                    0,
                    PAG_MAP_GROUPS,
                    dist_s,
                );
            }
            for j in before..(pl.ncubes as usize) {
                // SAFETY: valid inputs.
                unsafe { attach_elem_enum(r, dicts, &mut pl.cube[j], g1) };
            }
        }
    }

    for k in 0..nelem {
        if (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
            break;
        }
        let Some((flags, el, ek, g1)) = primary_bucket(k, pl) else {
            continue;
        };
        if flags == SIFT_PCUBE_KIND {
            let d_use: &[c_int] = if ent_leaf >= 0 { &ent_dist } else { dist_s };
            // SAFETY: valid inputs.
            unsafe {
                add_map_row_dim_cubes(
                    r, dicts, pl, flags, g1, nf_leaf, ent_leaf, mon_leaf, -1, 0, cdims, ckinds,
                    d_use,
                );
            }
        } else if flags == SIFT_PCUBE_ELEMENTS {
            let d_use: &[c_int] = if ent_leaf >= 0 { &[] } else { dist_s };
            // SAFETY: valid inputs.
            unsafe {
                add_map_row_dim_cubes(
                    r, dicts, pl, flags, g1, nf_leaf, ent_leaf, mon_leaf, el, ek, cdims, ckinds,
                    d_use,
                );
            }
        }
    }

    if ent_leaf >= 0 {
        for k in 0..nelem {
            if (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                break;
            }
            // SAFETY: `r` is valid.
            if !unsafe { is_primary_bucket_cube(r, pl, k) }
                || (pl.cube[k].flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_KIND
            {
                continue;
            }
            let el = c_int::from(pl.cube[k].dim_leaf[0]);
            // SAFETY: `el < r.ncols`.
            let g1 = unsafe { (*r.cols.add(el as usize)).group1 };
            let mut emitted = 0usize;
            for pass in 0..2 {
                for sec in 0..(r.ncols.max(0) as usize) {
                    if emitted >= 2 || (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                        break;
                    }
                    // SAFETY: `sec < r.ncols`.
                    let sec_g1 = unsafe { (*r.cols.add(sec)).group1 };
                    // SAFETY: valid inputs.
                    let sec_flags = unsafe { elem_cube_flags(r, dicts, sec) };
                    if sec as c_int == el || sec_g1 != g1 || sec_flags != SIFT_PCUBE_KIND {
                        continue;
                    }
                    let hi_card = !dicts.is_null() && {
                        // SAFETY: `sec < r.ncols`.
                        let dp = unsafe { *dicts.add(sec) };
                        // SAFETY: `dp` checked for null.
                        !dp.is_null() && (unsafe { (*dp).n } as usize) > SIFT_PAG_ENUM_SLOTS
                    };
                    if hi_card != (pass == 0) {
                        continue;
                    }
                    let mut dims: [c_int; SIFT_PREAGG_MAX_DIMS] = [0; SIFT_PREAGG_MAX_DIMS];
                    let mut dkind = [0u8; SIFT_PREAGG_MAX_DIMS];
                    let mut nd = 0usize;
                    dims[nd] = ent_leaf;
                    dkind[nd] = SIFT_PDIM_INT64;
                    nd += 1;
                    if mon_leaf >= 0 {
                        dims[nd] = mon_leaf;
                        dkind[nd] = SIFT_PDIM_MONTH;
                        nd += 1;
                    }
                    dims[nd] = el;
                    dkind[nd] = SIFT_PDIM_DICT32;
                    nd += 1;
                    dims[nd] = sec as c_int;
                    dkind[nd] = SIFT_PDIM_DICT32;
                    nd += 1;
                    // SAFETY: valid inputs.
                    let exists = unsafe {
                        cube_exists_group(
                            Some(r),
                            pl,
                            SIFT_PCUBE_KIND,
                            g1,
                            &dims[..nd],
                            &dkind[..nd],
                        )
                    };
                    // SAFETY: valid inputs.
                    let fits = !exists
                        && unsafe {
                            joint_fits_group(
                                r,
                                dicts,
                                SIFT_PCUBE_KIND,
                                g1,
                                &dims[..nd],
                                &dkind[..nd],
                                SIFT_PAG_DECLARED_GROUPS,
                            )
                        };
                    if fits {
                        // SAFETY: valid inputs.
                        unsafe {
                            add_cube_group(
                                r,
                                pl,
                                SIFT_PCUBE_KIND,
                                g1,
                                &dims[..nd],
                                &dkind[..nd],
                                SIFT_PAG_DECLARED_GROUPS,
                                &[],
                            );
                            let last = (pl.ncubes - 1) as usize;
                            attach_elem_enum(r, dicts, &mut pl.cube[last], g1);
                        }
                        emitted += 1;
                    }
                }
            }
        }
    }

    if rf < rl {
        for pass in 0..2 {
            for k in 0..nelem {
                if (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                    break;
                }
                let cd = pl.cube[k];
                let kind = cd.flags & SIFT_PCUBE_KIND;
                if cd.ndims != 1 || (cd.bin_meas != 0) != (pass == 0) {
                    continue;
                }
                if kind == SIFT_PCUBE_ELEMENTS {
                    // SAFETY: valid inputs.
                    unsafe { add_map_row_cube(r, dicts, pl, rf, rl, rank_s, k, dist_s) };
                } else if kind == SIFT_PCUBE_KIND && nf_leaf >= 0 {
                    // SAFETY: valid inputs.
                    unsafe {
                        add_elem_combo(
                            r,
                            pl,
                            kind,
                            nf_leaf,
                            -1,
                            0,
                            -1,
                            0,
                            c_int::from(cd.dim_leaf[0]),
                            cd.dim_kind[0],
                            PAG_MAP_GROUPS,
                            dist_s,
                        );
                    }
                }
            }
        }
    }

    for tier in 0..4 {
        for k in 0..nelem {
            if (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                break;
            }
            let cd = pl.cube[k];
            let el = c_int::from(cd.dim_leaf[0]);
            // SAFETY: `r` is valid.
            let is_prim = tier < 3 && unsafe { is_primary_bucket_cube(r, pl, k) };
            if (cd.flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_KIND
                || cd.ndims != 1
                || cd.bin_meas == 0
                || cd.dim_kind[0] != SIFT_PDIM_DICT32
                || is_prim
                || dicts.is_null()
            {
                continue;
            }
            // SAFETY: `el < r.ncols`.
            let dp = unsafe { *dicts.add(el as usize) };
            // SAFETY: `dp` checked for null.
            if dp.is_null() || unsafe { (*dp).n } > 8 {
                continue;
            }
            let tier_dims = match tier {
                0 if ent_leaf >= 0 && mon_leaf >= 0 => {
                    Some((ent_leaf, SIFT_PDIM_INT64, mon_leaf, SIFT_PDIM_MONTH))
                }
                1 if ent_leaf >= 0 => Some((ent_leaf, SIFT_PDIM_INT64, -1, 0)),
                2 if mon_leaf >= 0 => Some((mon_leaf, SIFT_PDIM_MONTH, -1, 0)),
                _ => None,
            };
            if let Some((d1, k1, d2, k2)) = tier_dims {
                // SAFETY: valid inputs.
                unsafe {
                    add_elem_combo(
                        r,
                        pl,
                        SIFT_PCUBE_KIND,
                        nf_leaf,
                        d1,
                        k1,
                        d2,
                        k2,
                        el,
                        SIFT_PDIM_DICT32,
                        PAG_MAP_ROW_GROUPS,
                        &[],
                    );
                }
            } else if tier == 3 {
                // SAFETY: `el < r.ncols`.
                let g1 = unsafe { (*r.cols.add(el as usize)).group1 };
                // SAFETY: valid inputs.
                unsafe {
                    add_map_row_dim_cubes(
                        r,
                        dicts,
                        pl,
                        SIFT_PCUBE_KIND,
                        g1,
                        nf_leaf,
                        ent_leaf,
                        mon_leaf,
                        el,
                        SIFT_PDIM_DICT32,
                        cdims,
                        ckinds,
                        &[],
                    );
                }
            }
        }
    }
}
