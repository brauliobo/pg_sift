use super::distinct::SiftDictEnc;
use super::elem::{
    AddCubeGroupArgs, AddMapRowCubeArgs, PAG_MAP_GROUPS, PAG_MAP_ROW_DIMS, PAG_MAP_ROW_ELEM_GROUPS,
    PAG_MAP_ROW_GROUPS, SIFT_PAG_DERIVED_CARD, SIFT_PCUBE_KIND, add_cube_group, add_map_row_cube,
    attach_elem_enum, best_nullflag_leaf, cube_exists_group, date_time_leaf, elem_cube_flags,
    joint_fits_group, pick_enum_leaf, sort_entity_leaf,
};
use super::plan::{
    SIFT_CELL_INT, SIFT_CHINT_AUTO, SIFT_PAG_DECLARED_GROUPS, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_MONTH, SIFT_PDIM_NULLFLAG, SiftPreaggPlan, SiftRows, sift_pag_derived_dist,
    sift_pag_dict_codes_kept,
};
use core::ffi::c_int;
use sift_f2_preagg::wire::{
    SIFT_PAG_ENUM_SLOTS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS,
    SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST,
};
#[derive(Debug)]
pub struct SiftPagPlanDerivedArgs {
    pub rows: *const SiftRows,
    pub dicts: *const *const SiftDictEnc,
    pub plan: *mut SiftPreaggPlan,
    pub fk: c_int,
    pub month: c_int,
    pub nout: c_int,
    pub raw: *const c_int,
    pub row_card: *const u8,
}
pub unsafe fn sift_pag_plan_derived(
    SiftPagPlanDerivedArgs {
        rows,
        dicts,
        plan,
        fk,
        month,
        nout,
        raw,
        row_card,
    }: SiftPagPlanDerivedArgs,
) -> bool {
    unsafe {
        let (r, pl) = (&*rows, &mut *plan);
        let first = r.ncols - nout;
        let group1 = (*r.cols.add(first as usize)).group1;
        let flags = SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT;
        let enum_exclude = [*raw, *raw.add(1)];
        let enum_leaf = pick_enum_leaf(r, dicts, group1, &enum_exclude);
        let mut dist: [c_int; SIFT_PREAGG_MAX_DIST] = [0; SIFT_PREAGG_MAX_DIST];
        let ndist = sift_pag_derived_dist(r, dicts, first, &mut dist);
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
                add_cube_group(AddCubeGroupArgs {
                    rows: r,
                    plan: pl,
                    flags,
                    group1,
                    dims: &dims[..n + 2],
                    dkind: &kinds[..n + 2],
                    groups: cap,
                    dist: &[],
                });
            }
            add_cube_group(AddCubeGroupArgs {
                rows: r,
                plan: pl,
                flags,
                group1,
                dims: &dims[2..2 + n],
                dkind: &kinds[2..2 + n],
                groups: 4096,
                dist: &dist[..ndist],
            });
        }
        pl.exempt = (1u64 << pl.ncubes) - 1;
        let mut best: [(c_int, u8, u32); PAG_MAP_ROW_DIMS] = [(0, 0, 0); PAG_MAP_ROW_DIMS];
        if month >= 0 {
            for c in 0..(first.max(0) as usize) {
                let ci_i = c as i32;
                let (rc, col) = (*row_card.add(c), &*r.cols.add(c));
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
                    let dp = *dicts.add(c);
                    if sift_pag_dict_codes_kept(col, dp.as_ref()) {
                        ((*dp).n, SIFT_PDIM_DICT32)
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
            add_cube_group(AddCubeGroupArgs {
                rows: r,
                plan: pl,
                flags,
                group1,
                dims: &[fk, month, leaf, first],
                dkind: &[SIFT_PDIM_INT64, SIFT_PDIM_MONTH, kind, SIFT_PDIM_DICT32],
                groups: 4096,
                dist: &[],
            });
            if nout == 2 {
                add_cube_group(AddCubeGroupArgs {
                    rows: r,
                    plan: pl,
                    flags,
                    group1,
                    dims: &[fk, leaf, first, first + 1],
                    dkind: &[SIFT_PDIM_INT64, kind, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32],
                    groups: 4096,
                    dist: &[],
                });
                add_cube_group(AddCubeGroupArgs {
                    rows: r,
                    plan: pl,
                    flags,
                    group1,
                    dims: &[month, leaf, first, first + 1],
                    dkind: &[SIFT_PDIM_MONTH, kind, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32],
                    groups: 4096,
                    dist: &[fk],
                });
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
struct AddElemComboGroupArgs<'a2> {
    k0: u8,
    d1: c_int,
    k1: u8,
    elem_leaf: c_int,
    elem_kind: u8,
    groups: u32,
    dist: &'a2 [c_int],
}
impl<'a2> AddElemComboGroupArgs<'a2> {
    #[inline(always)]
    fn new(
        k0: u8,
        d1: c_int,
        k1: u8,
        elem_leaf: c_int,
        elem_kind: u8,
        groups: u32,
        dist: &'a2 [c_int],
    ) -> Self {
        Self {
            k0,
            d1,
            k1,
            elem_leaf,
            elem_kind,
            groups,
            dist,
        }
    }
}

fn add_elem_combo_group(
    rows: &SiftRows,
    plan: &mut SiftPreaggPlan,
    flags: u8,
    group1: u16,
    nf_leaf: c_int,
    d0: c_int,
    AddElemComboGroupArgs {
        k0,
        d1,
        k1,
        elem_leaf,
        elem_kind,
        groups,
        dist,
    }: AddElemComboGroupArgs<'_>,
) {
    {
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
        if !cube_exists_group(Some(rows), plan, flags, group1, &dims[..nd], &dkind[..nd]) {
            add_cube_group(AddCubeGroupArgs {
                rows,
                plan,
                flags,
                group1,
                dims: &dims[..nd],
                dkind: &dkind[..nd],
                groups,
                dist,
            });
        }
    }
}
struct AddElemComboArgs<'a0, 'a1, 'a2> {
    rows: &'a0 SiftRows,
    plan: &'a1 mut SiftPreaggPlan,
    flags: u8,
    nf_leaf: c_int,
    d0: c_int,
    k0: u8,
    d1: c_int,
    k1: u8,
    elem_leaf: c_int,
    elem_kind: u8,
    groups: u32,
    dist: &'a2 [c_int],
}
fn add_elem_combo(
    AddElemComboArgs {
        rows,
        plan,
        flags,
        nf_leaf,
        d0,
        k0,
        d1,
        k1,
        elem_leaf,
        elem_kind,
        groups,
        dist,
    }: AddElemComboArgs<'_, '_, '_>,
) {
    unsafe {
        let g1 = (*rows.cols.add(elem_leaf as usize)).group1;
        add_elem_combo_group(
            rows,
            plan,
            flags,
            g1,
            nf_leaf,
            d0,
            AddElemComboGroupArgs::new(k0, d1, k1, elem_leaf, elem_kind, groups, dist),
        );
    }
}
fn is_primary_bucket_cube(rows: &SiftRows, plan: &SiftPreaggPlan, k: usize) -> bool {
    unsafe {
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
        let g1 = (*rows.cols.add(usize::from(cd.dim_leaf[0]))).group1;
        for j in 0..k {
            let cj = &plan.cube[j];
            if cj.ndims == 1 && (cj.flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_KIND {
                if (*rows.cols.add(usize::from(cj.dim_leaf[0]))).group1 == g1 {
                    return false;
                }
            }
        }
        true
    }
}
struct AddMapRowDimCubesArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    rows: &'a0 SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: &'a1 mut SiftPreaggPlan,
    flags: u8,
    g1: u16,
    nf_leaf: c_int,
    ent_leaf: c_int,
    mon_leaf: c_int,
    elem_leaf: c_int,
    elem_kind: u8,
    cand_dims: &'a2 [c_int],
    cand_kinds: &'a3 [u8],
    dist: &'a4 [c_int],
}
unsafe fn add_map_row_dim_cubes(
    AddMapRowDimCubesArgs {
        rows,
        dicts,
        plan,
        flags,
        g1,
        nf_leaf,
        ent_leaf,
        mon_leaf,
        elem_leaf,
        elem_kind,
        cand_dims,
        cand_kinds,
        dist,
    }: AddMapRowDimCubesArgs<'_, '_, '_, '_, '_>,
) {
    unsafe {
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
            if rdim == ent_leaf
                || rdim == mon_leaf
                || rdim == nf_leaf
                || rdim < 0
                || rdim >= rows.ncols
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
            let exists = cube_exists_group(Some(rows), plan, flags, g1, &dims[..nd], &dkind[..nd]);
            let fits = !exists
                && joint_fits_group(rows, dicts, flags, g1, &dims[..nd], &dkind[..nd], groups);
            if !fits {
                continue;
            }
            add_cube_group(AddCubeGroupArgs {
                rows,
                plan,
                flags,
                group1: g1,
                dims: &dims[..nd],
                dkind: &dkind[..nd],
                groups,
                dist,
            });
            if flags == SIFT_PCUBE_KIND {
                let last = (plan.ncubes - 1) as usize;
                attach_elem_enum(rows, dicts, &mut plan.cube[last], g1);
            }
            emitted += 1;
        }
    }
}
pub(crate) struct SiftPagAddMapRowCubesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) r: &'a0 SiftRows,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) pl: &'a1 mut SiftPreaggPlan,
    pub(crate) row_first: c_int,
    pub(crate) row_last: c_int,
    pub(crate) rank_s: &'a2 [u32],
    pub(crate) cdims: &'a3 [c_int],
    pub(crate) ckinds: &'a4 [u8],
    pub(crate) dist_s: &'a5 [c_int],
}
pub(crate) unsafe fn sift_pag_add_map_row_cubes(
    SiftPagAddMapRowCubesArgs {
        r,
        dicts,
        pl,
        row_first,
        row_last,
        rank_s,
        cdims,
        ckinds,
        dist_s,
    }: SiftPagAddMapRowCubesArgs<'_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let rf = row_first.max(0) as usize;
        let rl = row_last.max(0) as usize;
        let nelem = pl.ncubes.max(0) as usize;
        let nf_leaf = if rf < rl {
            best_nullflag_leaf(pl, rf, rl)
        } else {
            -1
        };
        let ent_leaf = sort_entity_leaf(r, nf_leaf);
        let mon_leaf = date_time_leaf(r, nf_leaf, ent_leaf);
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
            if !is_primary_bucket_cube(r, pl, k) {
                return None;
            }
            let flags = pl.cube[k].flags & SIFT_PCUBE_KIND;
            let el = c_int::from(pl.cube[k].dim_leaf[0]);
            let ek = pl.cube[k].dim_kind[0];
            let g1 = (*r.cols.add(el as usize)).group1;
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
                add_map_row_cube(AddMapRowCubeArgs {
                    rows: r,
                    dicts,
                    plan: pl,
                    row_first: rf,
                    row_last: rl,
                    rank: rank_s,
                    cube_idx: k,
                    dist: dist_s,
                });
            }
            let before = pl.ncubes as usize;
            if flags == SIFT_PCUBE_KIND && nf_leaf >= 0 {
                add_elem_combo(AddElemComboArgs {
                    rows: r,
                    plan: pl,
                    flags,
                    nf_leaf,
                    d0: -1,
                    k0: 0,
                    d1: -1,
                    k1: 0,
                    elem_leaf: el,
                    elem_kind: ek,
                    groups: PAG_MAP_GROUPS,
                    dist: dist_s,
                });
            }
            for (d1, k1, d2, k2) in [
                (ent_leaf, SIFT_PDIM_INT64, -1, 0),
                (mon_leaf, SIFT_PDIM_MONTH, -1, 0),
                (ent_leaf, SIFT_PDIM_INT64, mon_leaf, SIFT_PDIM_MONTH),
            ] {
                if d1 >= 0 && (d2 >= 0 || k2 == 0) {
                    add_elem_combo(AddElemComboArgs {
                        rows: r,
                        plan: pl,
                        flags,
                        nf_leaf,
                        d0: d1,
                        k0: k1,
                        d1: d2,
                        k1: k2,
                        elem_leaf: el,
                        elem_kind: ek,
                        groups: PAG_MAP_ROW_GROUPS,
                        dist: dist_s,
                    });
                }
            }
            if flags == SIFT_PCUBE_KIND {
                for j in before..(pl.ncubes as usize) {
                    attach_elem_enum(r, dicts, &mut pl.cube[j], g1);
                }
            }
            if flags == SIFT_PCUBE_KIND {
                let before = pl.ncubes as usize;
                if ent_leaf >= 0 && mon_leaf >= 0 {
                    add_elem_combo_group(
                        r,
                        pl,
                        flags,
                        g1,
                        nf_leaf,
                        ent_leaf,
                        AddElemComboGroupArgs::new(
                            SIFT_PDIM_INT64,
                            mon_leaf,
                            SIFT_PDIM_MONTH,
                            -1,
                            0,
                            PAG_MAP_ROW_GROUPS,
                            &ent_dist,
                        ),
                    );
                }
                if ent_leaf >= 0 {
                    add_elem_combo_group(
                        r,
                        pl,
                        flags,
                        g1,
                        nf_leaf,
                        ent_leaf,
                        AddElemComboGroupArgs::new(
                            SIFT_PDIM_INT64,
                            -1,
                            0,
                            -1,
                            0,
                            PAG_MAP_ROW_GROUPS,
                            &ent_dist,
                        ),
                    );
                }
                if mon_leaf >= 0 {
                    add_elem_combo_group(
                        r,
                        pl,
                        flags,
                        g1,
                        nf_leaf,
                        mon_leaf,
                        AddElemComboGroupArgs::new(
                            SIFT_PDIM_MONTH,
                            -1,
                            0,
                            -1,
                            0,
                            PAG_MAP_ROW_GROUPS,
                            dist_s,
                        ),
                    );
                }
                add_elem_combo_group(
                    r,
                    pl,
                    flags,
                    g1,
                    nf_leaf,
                    -1,
                    AddElemComboGroupArgs::new(0, -1, 0, -1, 0, PAG_MAP_GROUPS, dist_s),
                );
                for j in before..(pl.ncubes as usize) {
                    attach_elem_enum(r, dicts, &mut pl.cube[j], g1);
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
                add_map_row_dim_cubes(AddMapRowDimCubesArgs {
                    rows: r,
                    dicts,
                    plan: pl,
                    flags,
                    g1,
                    nf_leaf,
                    ent_leaf,
                    mon_leaf,
                    elem_leaf: -1,
                    elem_kind: 0,
                    cand_dims: cdims,
                    cand_kinds: ckinds,
                    dist: d_use,
                });
            } else if flags == SIFT_PCUBE_ELEMENTS {
                let d_use: &[c_int] = if ent_leaf >= 0 { &[] } else { dist_s };
                add_map_row_dim_cubes(AddMapRowDimCubesArgs {
                    rows: r,
                    dicts,
                    plan: pl,
                    flags,
                    g1,
                    nf_leaf,
                    ent_leaf,
                    mon_leaf,
                    elem_leaf: el,
                    elem_kind: ek,
                    cand_dims: cdims,
                    cand_kinds: ckinds,
                    dist: d_use,
                });
            }
        }
        if ent_leaf >= 0 {
            for k in 0..nelem {
                if (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                    break;
                }
                if !is_primary_bucket_cube(r, pl, k)
                    || (pl.cube[k].flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_KIND
                {
                    continue;
                }
                let el = c_int::from(pl.cube[k].dim_leaf[0]);
                let g1 = (*r.cols.add(el as usize)).group1;
                let mut emitted = 0usize;
                for pass in 0..2 {
                    for sec in 0..(r.ncols.max(0) as usize) {
                        if emitted >= 2 || (pl.ncubes as usize) >= SIFT_PREAGG_MAX_CUBES {
                            break;
                        }
                        let sec_g1 = (*r.cols.add(sec)).group1;
                        let sec_flags = elem_cube_flags(r, dicts, sec);
                        if sec as i32 == el || sec_g1 != g1 || sec_flags != SIFT_PCUBE_KIND {
                            continue;
                        }
                        let hi_card = !dicts.is_null() && {
                            let dp = *dicts.add(sec);
                            !dp.is_null() && ((*dp).n as usize) > SIFT_PAG_ENUM_SLOTS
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
                        dims[nd] = sec as i32;
                        dkind[nd] = SIFT_PDIM_DICT32;
                        nd += 1;
                        let exists = cube_exists_group(
                            Some(r),
                            pl,
                            SIFT_PCUBE_KIND,
                            g1,
                            &dims[..nd],
                            &dkind[..nd],
                        );
                        let fits = !exists
                            && joint_fits_group(
                                r,
                                dicts,
                                SIFT_PCUBE_KIND,
                                g1,
                                &dims[..nd],
                                &dkind[..nd],
                                SIFT_PAG_DECLARED_GROUPS,
                            );
                        if fits {
                            add_cube_group(AddCubeGroupArgs {
                                rows: r,
                                plan: pl,
                                flags: SIFT_PCUBE_KIND,
                                group1: g1,
                                dims: &dims[..nd],
                                dkind: &dkind[..nd],
                                groups: SIFT_PAG_DECLARED_GROUPS,
                                dist: &[],
                            });
                            let last = (pl.ncubes - 1) as usize;
                            attach_elem_enum(r, dicts, &mut pl.cube[last], g1);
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
                        add_map_row_cube(AddMapRowCubeArgs {
                            rows: r,
                            dicts,
                            plan: pl,
                            row_first: rf,
                            row_last: rl,
                            rank: rank_s,
                            cube_idx: k,
                            dist: dist_s,
                        });
                    } else if kind == SIFT_PCUBE_KIND && nf_leaf >= 0 {
                        add_elem_combo(AddElemComboArgs {
                            rows: r,
                            plan: pl,
                            flags: kind,
                            nf_leaf,
                            d0: -1,
                            k0: 0,
                            d1: -1,
                            k1: 0,
                            elem_leaf: c_int::from(cd.dim_leaf[0]),
                            elem_kind: cd.dim_kind[0],
                            groups: PAG_MAP_GROUPS,
                            dist: dist_s,
                        });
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
                let is_prim = tier < 3 && is_primary_bucket_cube(r, pl, k);
                if (cd.flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_KIND
                    || cd.ndims != 1
                    || cd.bin_meas == 0
                    || cd.dim_kind[0] != SIFT_PDIM_DICT32
                    || is_prim
                    || dicts.is_null()
                {
                    continue;
                }
                let dp = *dicts.add(el as usize);
                if dp.is_null() || (*dp).n > 8 {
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
                    add_elem_combo(AddElemComboArgs {
                        rows: r,
                        plan: pl,
                        flags: SIFT_PCUBE_KIND,
                        nf_leaf,
                        d0: d1,
                        k0: k1,
                        d1: d2,
                        k1: k2,
                        elem_leaf: el,
                        elem_kind: SIFT_PDIM_DICT32,
                        groups: PAG_MAP_ROW_GROUPS,
                        dist: &[],
                    });
                } else if tier == 3 {
                    let g1 = (*r.cols.add(el as usize)).group1;
                    add_map_row_dim_cubes(AddMapRowDimCubesArgs {
                        rows: r,
                        dicts,
                        plan: pl,
                        flags: SIFT_PCUBE_KIND,
                        g1,
                        nf_leaf,
                        ent_leaf,
                        mon_leaf,
                        elem_leaf: el,
                        elem_kind: SIFT_PDIM_DICT32,
                        cand_dims: cdims,
                        cand_kinds: ckinds,
                        dist: &[],
                    });
                }
            }
        }
    }
}
