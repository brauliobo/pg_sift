//! Live C-ABI FFI exports replacing `src/col/f2/preagg/elem.c`.

use core::ffi::c_int;
use core::{ptr, slice};
use sift_abi::format::SIFT_GRANULE_ROWS;
pub(crate) use sift_abi::format::SIFT_PCUBE_KIND;

use sift_f2_preagg::wire::{
    SIFT_PAG_ENUM_SLOTS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS,
    SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_MEAS,
};

use crate::shared::SiftPreaggCubeDesc;

use super::decl::SiftPreaggDecl;
use super::distinct::SiftDictEnc;
use super::plan::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_CHINT_F4, SIFT_CHINT_LIST,
    SIFT_PAG_DECLARED_GROUPS, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG, SIFT_PMEAS_F4, SIFT_PMEAS_F8, SIFT_PMEAS_INT64,
    SIFT_PREAGG_V2_MAX_DIST, SiftColIn, SiftPreaggPlan, SiftRows, fmix64, sift_pag_dict_codes_kept,
    sift_pag_plan_key, sift_pag_sample_distinct,
};

pub(crate) use crate::f2::consts::SIFT_PAG_DERIVED_CARD;

pub(crate) const PAG_MAP_GROUPS: u32 = 256;
const PAG_BUCKET_LIST_GROUPS: u32 = 2048;
pub(crate) const PAG_MAP_ROW_GROUPS: u32 = 1024;
pub(crate) const PAG_MAP_ROW_ELEM_GROUPS: u32 = 2048;
pub(crate) const PAG_MAP_ROW_DIMS: usize = 5;

#[inline]
fn listed(v: &[c_int], leaf: c_int) -> bool {
    v.contains(&leaf)
}

#[inline]
fn map_measure(c: &SiftColIn) -> Option<u8> {
    if c.key_leaf
        || c.astext
        || (c.hint != SIFT_CHINT_AUTO && c.hint != SIFT_CHINT_F4)
        || !c.promo.is_null()
    {
        return None;
    }
    if c.kind == SIFT_CELL_F8 {
        Some(if c.hint == SIFT_CHINT_F4 {
            SIFT_PMEAS_F4
        } else {
            SIFT_PMEAS_F8
        })
    } else if c.kind == SIFT_CELL_INT {
        Some(SIFT_PMEAS_INT64)
    } else {
        None
    }
}

fn map_group(rows: &SiftRows, group1: u16) -> bool {
    if rows.map_key.is_null() {
        return false;
    }
    for c in 0..(rows.ncols.max(0) as usize) {
        // SAFETY: `c < rows.ncols`.
        if unsafe { *rows.map_key.add(c) } && unsafe { (*rows.cols.add(c)).group1 } == group1 {
            return true;
        }
    }
    false
}

fn list_group(rows: &SiftRows, group1: u16) -> bool {
    if group1 == 0 {
        return false;
    }
    // SAFETY: `group1 - 1 < rows.ncols`.
    let parent_g1 = unsafe { (*rows.cols.add(usize::from(group1 - 1))).group1 };
    parent_g1 == 0 && !map_group(rows, group1)
}

pub(crate) unsafe fn elem_cube_flags(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    c: usize,
) -> u8 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let key = &*rows.cols.add(c);
        let dp = if dicts.is_null() {
            ptr::null()
        } else {
            *dicts.add(c)
        };
        if key.kind != SIFT_CELL_STR || key.group1 == 0 || !sift_pag_dict_codes_kept(key, dp) {
            return 0;
        }
        if !rows.map_key.is_null() && *rows.map_key.add(c) {
            return SIFT_PCUBE_ELEMENTS;
        }
        if list_group(rows, key.group1) {
            SIFT_PCUBE_KIND
        } else {
            0
        }
    }
}

fn elem_values(rows: &SiftRows, group1: u16, n: usize) -> c_int {
    // SAFETY: `group1 - 1 < rows.ncols` and `eoff` covers `0..=n`.
    let len = unsafe { &*rows.cols.add(usize::from(group1 - 1)) };
    // SAFETY: `eoff` holds `n + 1` offsets.
    let (e0, en) = unsafe { (*len.eoff, *len.eoff.add(n)) };
    (en - e0) as c_int
}

fn int_dim(rows: &SiftRows, c: usize) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let col = &*rows.cols.add(c);
        let is_list = list_group(rows, col.group1);
        if col.kind != SIFT_CELL_INT || !is_list || map_measure(col).is_none() {
            return false;
        }
        let nvals = elem_values(rows, col.group1, rows.nrows.max(0) as usize);
        let nd = sift_pag_sample_distinct(col, nvals, PAG_MAP_GROUPS);
        nd > 0 && nd < PAG_MAP_GROUPS
    }
}

fn declared_meas(rows: &SiftRows, group1: u16, leaf: c_int) -> bool {
    // SAFETY: `rows.preagg_decl` is null or valid.
    let Some(dc) = (unsafe { rows.preagg_decl.as_ref() }) else {
        return true;
    };
    let mut any = false;
    for i in 0..(dc.nrmeas.max(0) as usize) {
        let rm = dc.rmeas[i];
        if rm == leaf {
            return true;
        }
        if rm >= 0 && rm < rows.ncols {
            // SAFETY: `rm < rows.ncols`.
            if unsafe { (*rows.cols.add(rm as usize)).group1 } == group1 {
                any = true;
            }
        }
    }
    !any
}

fn add_bins(dc: Option<&SiftPreaggDecl>, cd: &mut SiftPreaggCubeDesc) {
    let Some(d) = dc else {
        return;
    };
    for m in 0..usize::from(cd.nmeasures) {
        for b in 0..(d.nbuckets.max(0) as usize) {
            if d.bleaf[b] == c_int::from(cd.meas_leaf[m]) {
                cd.bin_meas = (m + 1) as u8;
                cd.bin_cut = d.bcut[b];
                return;
            }
        }
    }
}

pub(crate) fn add_cube_group(
    rows: &SiftRows,
    plan: &mut SiftPreaggPlan,
    flags: u8,
    group1: u16,
    dims: &[c_int],
    dkind: &[u8],
    groups: u32,
    dist: &[c_int],
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        debug_assert!((plan.ncubes as usize) < SIFT_PREAGG_MAX_CUBES);
        let idx = plan.ncubes as usize;
        plan.ncubes += 1;
        let cd = &mut plan.cube[idx];
        ptr::write_bytes(cd, 0, 1);
        cd.ndims = dims.len() as u8;
        cd.flags = flags;
        cd.max_groups_per_gran = groups;
        for d in 0..dims.len() {
            cd.dim_leaf[d] = dims[d] as u16;
            cd.dim_kind[d] = dkind[d];
        }
        for v in 0..(rows.ncols.max(0) as usize) {
            if usize::from(cd.nmeasures) >= SIFT_PREAGG_MAX_MEAS {
                break;
            }
            let col = &*rows.cols.add(v);
            if !listed(dims, v as c_int)
                && col.group1 == group1
                && let Some(kind) = map_measure(col)
            {
                if declared_meas(rows, group1, v as c_int) {
                    let m = usize::from(cd.nmeasures);
                    cd.meas_leaf[m] = v as u16;
                    cd.meas_kind[m] = kind;
                    cd.nmeasures += 1;
                }
            }
        }
        add_bins(rows.preagg_decl.as_ref(), cd);
        if cd.bin_meas != 0 {
            if (flags & SIFT_PCUBE_LIST) != 0 {
                cd.flags |= SIFT_PCUBE_PER_FACT;
            }
            for &dl in dist {
                if usize::from(cd.ndistinct) >= SIFT_PREAGG_V2_MAX_DIST {
                    break;
                }
                if !listed(dims, dl) {
                    let di = usize::from(cd.ndistinct);
                    cd.dist_leaf[di] = dl as u16;
                    cd.ndistinct += 1;
                }
            }
        }
    }
}

fn add_cube(
    rows: &SiftRows,
    plan: &mut SiftPreaggPlan,
    flags: u8,
    dims: &[c_int],
    dkind: &[u8],
    groups: u32,
    dist: &[c_int],
) {
    // SAFETY: `dims` is non-empty and valid index in `rows.cols`.
    let g1 = unsafe { (*rows.cols.add(dims[dims.len() - 1] as usize)).group1 };
    add_cube_group(rows, plan, flags, g1, dims, dkind, groups, dist);
}

pub(crate) unsafe fn joint_fits_group(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    flags: u8,
    group1: u16,
    dims: &[c_int],
    dkind: &[u8],
    cap: u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let len = &*rows.cols.add(usize::from(group1 - 1));
        let row_dim = (flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS
            && (*rows.cols.add(dims[0] as usize)).group1 == 0;
        let n = (rows.nrows.max(0) as usize).min(SIFT_GRANULE_ROWS);
        let size = ((cap as usize) * 2).next_power_of_two().max(1);
        let mut seen = vec![0u64; size];
        let mut groups = 0u32;
        let base_eoff = *len.eoff;
        for r in 0..n {
            if groups >= cap {
                break;
            }
            let first = ((*len.eoff.add(r)) - base_eoff) as c_int;
            let end = ((*len.eoff.add(r + 1)) - base_eoff) as c_int;
            let mut e = first - c_int::from(row_dim);
            while e < end && groups < cap {
                let mut h = u64::from(e < first);
                for (d, &leaf) in dims.iter().enumerate() {
                    let lu = leaf as usize;
                    let c = &*rows.cols.add(lu);
                    let key = if c.group1 != 0 && e < first {
                        0
                    } else {
                        let dp = if dicts.is_null() {
                            ptr::null()
                        } else {
                            *dicts.add(lu)
                        };
                        let idx = if c.group1 == 0 { r as c_int } else { e };
                        sift_pag_plan_key(c, dp, u32::from(dkind[d]), idx)
                    };
                    h = fmix64(h ^ (key as u64)).wrapping_add(d as u64);
                }
                if super::hash_insert_unique(&mut seen, h) {
                    groups += 1;
                }
                e += 1;
            }
        }
        groups < cap
    }
}

unsafe fn joint_fits(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    flags: u8,
    dims: &[c_int],
    dkind: &[u8],
    cap: u32,
) -> bool {
    // SAFETY: `dims` is non-empty and valid index in `rows.cols`.
    let g1 = unsafe { (*rows.cols.add(dims[dims.len() - 1] as usize)).group1 };
    // SAFETY: valid inputs.
    unsafe { joint_fits_group(rows, dicts, flags, g1, dims, dkind, cap) }
}

unsafe fn joint_prefix(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    flags: u8,
    dims: &mut [c_int],
    dkind: &mut [u8],
    cap: u32,
) -> usize {
    let mut n = 0usize;
    for d in 0..dims.len() {
        let dim = dims[d];
        let kind = dkind[d];
        dims[d] = dims[n];
        dkind[d] = dkind[n];
        dims[n] = dim;
        dkind[n] = kind;
        // SAFETY: valid inputs.
        if n == 0 || unsafe { joint_fits(rows, dicts, flags, &dims[..=n], &dkind[..=n], cap) } {
            n += 1;
        }
    }
    n
}

fn declared_dim(rows: &SiftRows, c: c_int) -> bool {
    // SAFETY: `rows.preagg_decl` is null or valid.
    unsafe { rows.preagg_decl.as_ref() }
        .is_some_and(|dc| listed(&dc.rdim[..dc.nrdims.max(0) as usize], c))
}

fn list_declared(rows: &SiftRows, l: usize) -> bool {
    let g1 = (l + 1) as u16;
    for c in 0..(rows.ncols.max(0) as usize) {
        if unsafe { (*rows.cols.add(c)).group1 } == g1 && declared_dim(rows, c as c_int) {
            return true;
        }
    }
    false
}

unsafe fn list_dims(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    l: usize,
    declared: bool,
    dims: &mut [c_int; SIFT_PREAGG_MAX_DIMS],
    dkind: &mut [u8; SIFT_PREAGG_MAX_DIMS],
) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let g1 = (l + 1) as u16;
        let mut nd = 0usize;
        for c in 0..(rows.ncols.max(0) as usize) {
            if nd >= SIFT_PREAGG_MAX_DIMS {
                break;
            }
            let col = &*rows.cols.add(c);
            let is_str = col.group1 == g1 && elem_cube_flags(rows, dicts, c) != 0;
            if declared && !declared_dim(rows, c as c_int) {
                continue;
            }
            let is_int = if col.group1 == g1 {
                if declared {
                    col.kind == SIFT_CELL_INT && map_measure(col).is_some()
                } else {
                    int_dim(rows, c)
                }
            } else {
                false
            };
            if is_str || is_int {
                dims[nd] = c as c_int;
                dkind[nd] = if is_str {
                    SIFT_PDIM_DICT32
                } else {
                    SIFT_PDIM_INT64
                };
                nd += 1;
            }
        }
        nd
    }
}

fn group_has_buckets(rows: &SiftRows, group1: u16) -> bool {
    // SAFETY: `rows.preagg_decl` is null or valid.
    let Some(dc) = (unsafe { rows.preagg_decl.as_ref() }) else {
        return false;
    };
    for b in 0..(dc.nbuckets.max(0) as usize) {
        let bl = dc.bleaf[b];
        if bl >= 0 && bl < rows.ncols {
            // SAFETY: `bl < rows.ncols`.
            if unsafe { (*rows.cols.add(bl as usize)).group1 } == group1 {
                return true;
            }
        }
    }
    false
}

pub(crate) unsafe fn pick_enum_leaf(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    group1: u16,
    dims: &[c_int],
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if dicts.is_null() {
            return -1;
        }
        let mut best: c_int = -1;
        let mut best_card = u32::MAX;
        for c in 0..(rows.ncols.max(0) as usize) {
            if (*rows.cols.add(c)).group1 != group1 || listed(dims, c as c_int) {
                continue;
            }
            if elem_cube_flags(rows, dicts, c) != SIFT_PCUBE_KIND {
                continue;
            }
            let n = (**dicts.add(c)).n;
            if n == 0 || (n as usize) > SIFT_PAG_ENUM_SLOTS {
                continue;
            }
            if n <= best_card {
                best_card = n;
                best = c as c_int;
            }
        }
        best
    }
}

pub(crate) unsafe fn attach_elem_enum(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    cd: &mut SiftPreaggCubeDesc,
    group1: u16,
) {
    if (cd.flags & SIFT_PCUBE_PER_FACT) == 0 || (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        return;
    }
    let mut dims: [c_int; SIFT_PREAGG_MAX_DIMS] = [-1; SIFT_PREAGG_MAX_DIMS];
    let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
    for (i, slot) in dims.iter_mut().enumerate().take(nd) {
        *slot = c_int::from(cd.dim_leaf[i]);
    }
    // SAFETY: valid inputs.
    let el = unsafe { pick_enum_leaf(rows, dicts, group1, &dims[..nd]) };
    if el < 0 {
        return;
    }
    cd.flags |= SIFT_PCUBE_ELEM_ENUM
        | if cd.bin_meas != 0 {
            SIFT_PCUBE_ELEM_ENUM_NN
        } else {
            0
        };
    cd.enum_leaf = el as u16;
}

unsafe fn add_list_cubes(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: &mut SiftPreaggPlan,
    l: usize,
    dist: &[c_int],
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let declared = list_declared(rows, l);
        let bucketed = group_has_buckets(rows, (l + 1) as u16);
        let groups = if declared {
            SIFT_PAG_DECLARED_GROUPS
        } else {
            PAG_MAP_GROUPS
        };
        let mut dims: [c_int; SIFT_PREAGG_MAX_DIMS] = [0; SIFT_PREAGG_MAX_DIMS];
        let mut dkind = [0u8; SIFT_PREAGG_MAX_DIMS];
        let nd = list_dims(rows, dicts, l, declared, &mut dims, &mut dkind);
        let pair = [dims[0], dims[1]];
        let pair_kind = [dkind[0], dkind[1]];
        let room = nd > 1 && (plan.ncubes as usize) < SIFT_PREAGG_MAX_CUBES;
        let nj = if !room {
            0
        } else if declared {
            if joint_fits(
                rows,
                dicts,
                SIFT_PCUBE_KIND,
                &dims[..nd],
                &dkind[..nd],
                groups,
            ) {
                nd
            } else {
                0
            }
        } else {
            joint_prefix(
                rows,
                dicts,
                SIFT_PCUBE_KIND,
                &mut dims[..nd],
                &mut dkind[..nd],
                groups,
            )
        };
        if nj > 1 {
            add_cube(
                rows,
                plan,
                SIFT_PCUBE_KIND,
                &dims[..nj],
                &dkind[..nj],
                groups,
                dist,
            );
        }
        if bucketed
            && room
            && (nj != 2 || dims[1] != pair[1])
            && (plan.ncubes as usize) < SIFT_PREAGG_MAX_CUBES
        {
            let fits_small = (nj > 2 && dims[1] == pair[1])
                || joint_fits(rows, dicts, SIFT_PCUBE_KIND, &pair, &pair_kind, groups);
            if fits_small {
                add_cube(rows, plan, SIFT_PCUBE_KIND, &pair, &pair_kind, groups, dist);
            } else if !declared {
                let fits_big = joint_fits(
                    rows,
                    dicts,
                    SIFT_PCUBE_KIND,
                    &pair,
                    &pair_kind,
                    PAG_BUCKET_LIST_GROUPS,
                );
                if fits_big {
                    add_cube(
                        rows,
                        plan,
                        SIFT_PCUBE_KIND,
                        &pair,
                        &pair_kind,
                        PAG_BUCKET_LIST_GROUPS,
                        &[],
                    );
                    let last = (plan.ncubes - 1) as usize;
                    attach_elem_enum(rows, dicts, &mut plan.cube[last], (l + 1) as u16);
                }
            }
        }
        let start = if declared || nj < 2 { 0 } else { nj };
        for d in start..nd {
            if (plan.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                break;
            }
            if dkind[d] == SIFT_PDIM_INT64 {
                add_cube(
                    rows,
                    plan,
                    SIFT_PCUBE_KIND,
                    &dims[d..=d],
                    &dkind[d..=d],
                    groups,
                    dist,
                );
            }
        }
    }
}

fn group_has_rollup(rows: &SiftRows, group1: u16) -> bool {
    // SAFETY: `rows.preagg_decl` is null or valid.
    let Some(dc) = (unsafe { rows.preagg_decl.as_ref() }) else {
        return false;
    };
    for i in 0..(dc.nrdims.max(0) as usize) {
        let rd = dc.rdim[i];
        if rd >= 0 && rd < rows.ncols {
            // SAFETY: `rd < rows.ncols`.
            if unsafe { (*rows.cols.add(rd as usize)).group1 } == group1 {
                return true;
            }
        }
    }
    false
}

fn elem_group_tier(rows: &SiftRows, group1: u16) -> c_int {
    if group_has_buckets(rows, group1) {
        return 0;
    }
    if group_has_rollup(rows, group1) {
        return 1;
    }
    2
}

pub(crate) unsafe fn add_tier_cubes(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: &mut SiftPreaggPlan,
    dist: &[c_int],
    tier: c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nc = rows.ncols.max(0) as usize;
        for c in 0..nc {
            if (plan.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                break;
            }
            let flags = elem_cube_flags(rows, dicts, c);
            let g1 = (*rows.cols.add(c)).group1;
            let tier_match = flags != 0 && elem_group_tier(rows, g1) == tier;
            let decl_ok = flags != SIFT_PCUBE_KIND
                || !list_declared(rows, usize::from(g1 - 1))
                || declared_dim(rows, c as c_int);
            if tier_match && decl_ok {
                let groups = if declared_dim(rows, c as c_int) {
                    SIFT_PAG_DECLARED_GROUPS
                } else {
                    PAG_MAP_GROUPS
                };

                add_cube(
                    rows,
                    plan,
                    flags,
                    &[c as c_int],
                    &[SIFT_PDIM_DICT32],
                    groups,
                    dist,
                );
            }
        }
        for l in 0..nc {
            if (plan.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                break;
            }
            let hint = (*rows.cols.add(l)).hint;
            let g1 = (l + 1) as u16;
            let is_lg = hint == SIFT_CHINT_LIST && list_group(rows, g1);
            if is_lg && elem_group_tier(rows, g1) == tier {
                add_list_cubes(rows, dicts, plan, l, dist);
            }
        }
    }
}

fn cube_group1(rows: &SiftRows, cd: &SiftPreaggCubeDesc) -> u16 {
    for d in (0..usize::from(cd.ndims)).rev() {
        // SAFETY: `cd.dim_leaf[d] < rows.ncols`.
        let g1 = unsafe { (*rows.cols.add(usize::from(cd.dim_leaf[d]))).group1 };
        if g1 != 0 {
            return g1;
        }
    }
    if cd.nmeasures > 0 {
        // SAFETY: `cd.meas_leaf[0] < rows.ncols`.
        unsafe { (*rows.cols.add(usize::from(cd.meas_leaf[0]))).group1 }
    } else {
        0
    }
}

pub(crate) fn cube_exists_group(
    rows: Option<&SiftRows>,
    plan: &SiftPreaggPlan,
    flags: u8,
    group1: u16,
    dims: &[c_int],
    dkind: &[u8],
) -> bool {
    for k in 0..(plan.ncubes.max(0) as usize) {
        let cd = &plan.cube[k];
        let g_ok = group1 == 0 || rows.is_some_and(|r| cube_group1(r, cd) == group1);
        let mut same = (cd.flags & SIFT_PCUBE_KIND) == (flags & SIFT_PCUBE_KIND)
            && usize::from(cd.ndims) == dims.len()
            && g_ok;
        for d in 0..dims.len() {
            if !same {
                break;
            }
            same = c_int::from(cd.dim_leaf[d]) == dims[d] && cd.dim_kind[d] == dkind[d];
        }
        if same {
            return true;
        }
    }
    false
}

pub(crate) unsafe fn add_map_row_cube(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: &mut SiftPreaggPlan,
    row_first: usize,
    row_last: usize,
    rank: &[u32],
    cube_idx: usize,
    dist: &[c_int],
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let elem = plan.cube[cube_idx];
        let flags = elem.flags & SIFT_PCUBE_KIND;
        let key = c_int::from(elem.dim_leaf[0]);
        let key_kind = elem.dim_kind[0];
        let mut best: Option<(c_int, u8)> = None;
        let mut best_rank = u32::MAX;
        for (k, &rk) in rank.iter().enumerate().take(row_last).skip(row_first) {
            let row = plan.cube[k];
            if row.ndims != 1 || rk >= best_rank {
                continue;
            }
            let dims = [c_int::from(row.dim_leaf[0]), key];
            let dkind = [row.dim_kind[0], key_kind];
            if joint_fits(rows, dicts, flags, &dims, &dkind, PAG_MAP_GROUPS) {
                best = Some((dims[0], dkind[0]));
                best_rank = rk;
            }
        }
        if let Some((bd, bk)) = best {
            let dims = [bd, key];
            let dkind = [bk, key_kind];
            if !cube_exists_group(None, plan, flags, 0, &dims, &dkind) {
                add_cube(rows, plan, flags, &dims, &dkind, PAG_MAP_GROUPS, dist);
            }
        }
    }
}

pub(crate) fn best_nullflag_leaf(
    plan: &SiftPreaggPlan,
    row_first: usize,
    row_last: usize,
) -> c_int {
    for k in row_first..row_last {
        if plan.cube[k].ndims == 1 && plan.cube[k].dim_kind[0] == SIFT_PDIM_NULLFLAG {
            return c_int::from(plan.cube[k].dim_leaf[0]);
        }
    }
    -1
}

pub(crate) fn sort_entity_leaf(rows: &SiftRows, nf_leaf: c_int) -> c_int {
    if rows.nsort <= 0 || rows.sort_cols.is_null() {
        return -1;
    }
    // SAFETY: `rows.sort_cols` holds at least 1 entry.
    let c = c_int::from(unsafe { *rows.sort_cols });
    if c < 0 || c >= rows.ncols || c == nf_leaf || c == rows.time_cols[0] - 1 {
        return -1;
    }
    // SAFETY: `c < rows.ncols`.
    let col = unsafe { &*rows.cols.add(c as usize) };
    if col.kind != SIFT_CELL_INT || col.hint != SIFT_CHINT_AUTO || col.astext || col.group1 != 0 {
        return -1;
    }
    c
}

pub(crate) fn date_time_leaf(rows: &SiftRows, nf_leaf: c_int, ent_leaf: c_int) -> c_int {
    let c = rows.time_cols[0] - 1;
    if c < 0 || c >= rows.ncols || c == nf_leaf || c == ent_leaf {
        return -1;
    }
    // SAFETY: `c < rows.ncols`.
    let col = unsafe { &*rows.cols.add(c as usize) };
    if col.kind != SIFT_CELL_INT || col.hint != SIFT_CHINT_AUTO || col.astext || col.group1 != 0 {
        return -1;
    }
    let nrows = rows.nrows.max(0) as usize;
    let step = (nrows / 16384).max(1);
    let mut nonnull = 0usize;
    let mut r = 0usize;
    while r < nrows {
        // SAFETY: `r < nrows`.
        if !col.isnull.is_null() && unsafe { *col.isnull.add(r) } {
            r += step;
            continue;
        }
        // SAFETY: `r < nrows`.
        let v = unsafe { *col.i.add(r) };
        if !(SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&v) {
            return -1;
        }
        nonnull += 1;
        r += step;
    }
    if nonnull > 0 { c } else { -1 }
}

/// Adds element/list cubes in priority tier order (buckets -> rollup -> other).
///
/// # Safety
/// `rows`, `dicts`, `plan`, and `dist[..ndist]` must be valid.
pub(crate) unsafe fn sift_pag_add_elem_cubes(
    rows: *const SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: *mut SiftPreaggPlan,
    dist: *const c_int,
    ndist: c_int,
    explicit_only: bool,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (r, pl) = (&*rows, &mut *plan);
        let dist_s = if ndist <= 0 || dist.is_null() {
            &[]
        } else {
            slice::from_raw_parts(dist, ndist as usize)
        };
        if explicit_only {
            add_tier_cubes(r, dicts, pl, dist_s, 0);
            add_tier_cubes(r, dicts, pl, dist_s, 1);
        } else {
            add_tier_cubes(r, dicts, pl, dist_s, 2);
        }
    }
}
