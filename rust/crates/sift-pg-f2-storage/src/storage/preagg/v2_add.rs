use crate::c::sift_host_free;
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::abi::mcxt_reset_raw;
use crate::f2::storage::common::{part_buf_append, part_buf_free};
use crate::f2::storage::common::{pg_alloc_cur, pg_alloc_in};
use crate::f2::storage::preagg::types::{
    SiftPreaggCubeDesc, SiftPreaggDistRef, SiftPreaggGroupHdr,
};
use crate::f2::storage::preagg::v2_stage::{
    CPreaggBudget, CPreaggBuild, build_cube_bytes, build_granule_cells_impl, build_seal_impl,
    sift_preagg_build_fits, stage_run_impl,
};
use crate::f2::storage::preagg::v2_wire::align8;
use crate::host::sift_preagg_v2_cube_granule;
use crate::host::{
    SiftColIn, SiftDictEnc, SiftPreaggSketchRef, SiftPreaggSketchSpec, sift_preagg_distinct_remap,
};
use crate::host::{sift_f2c_limit_preagg_off_max, sift_r3_memctx_switch};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_IMAGE32};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEMENTS, SIFT_PDIST_INLINE_U32, SIFT_PDIST_OVERFLOW, SIFT_PGRP_DIST_OVERFLOW,
};
use sift_host::SiftError;
const SIFT_PAG_BUDGET_PERCENT: u64 = 4;
const SIFT_PAG_EXPLICIT_PCT: u64 = 50;
const SIFT_PAG_EXPLICIT_SLACK: u64 = 16 << 20;
use self::mcxt_reset_raw as sift_r3_f2pc_memctx_reset;
use crate::f2::consts::SIFT_PAG_AGG_CAP;
use crate::host::{host_try_unit, sift_preagg_v2_finish_ng};

#[inline]
unsafe fn sift_r3_preagg_v2_cube_granule_try(
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    plan: *const sift_abi::handles::Plan,
    budget: *mut CPreaggBudget,
    cells: *mut SiftPartBuf,
    dist: *mut SiftPartBuf,
    ncells_out: *mut u32,
    cflags_out: *mut u8,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_unit(err, || {
            *ok_out = sift_preagg_v2_cube_granule(
                cd,
                sketches,
                cols,
                ncols,
                nrows,
                dicts,
                selected,
                plan.cast(),
                budget,
                cells,
                dist,
                ncells_out,
                cflags_out,
            );
        })
    }
}
#[inline]
pub(crate) fn budget_add_granule(b: &mut CPreaggBudget, bytes: u64, nrows: u32, ncols: c_int) {
    b.data += bytes.max(u64::from(nrows) * 8);
    b.elem_data += bytes.max(u64::from(nrows) * (ncols.max(1) as u64) * 4);
}
#[inline]
pub(crate) fn budget_fits(b: &CPreaggBudget, elements: bool, bytes: u64) -> bool {
    let data = if elements {
        b.data.max(b.elem_data)
    } else {
        b.data
    };
    b.used[usize::from(elements)] + bytes <= data / 100 * SIFT_PAG_BUDGET_PERCENT + b.slack
        && b.used[0] + b.used[1] + b.used_exempt + bytes <= SIFT_PAG_AGG_CAP
}
#[inline]
pub(crate) fn budget_exempt_fits(b: &CPreaggBudget, add_bytes: u64) -> bool {
    let mut cap = SIFT_PAG_EXPLICIT_SLACK
        .max(b.data / 100 * SIFT_PAG_EXPLICIT_PCT)
        .min(SIFT_PAG_AGG_CAP);
    if b.cap != 0 {
        cap = cap.min(b.cap);
    }
    b.used_exempt + add_bytes <= cap
}
#[inline]
pub(crate) fn budget_use(b: &mut CPreaggBudget, exempt: bool, elements: bool, bytes: u64) {
    if exempt {
        b.used_exempt += bytes;
    } else {
        b.used[usize::from(elements)] += bytes;
    }
}
#[inline]
pub(crate) fn sketch_ref_ptr(
    cd: &SiftPreaggCubeDesc,
    grp: *mut u8,
    j: usize,
) -> *mut SiftPreaggSketchRef {
    let sk_off = cd.refs_offset();
    unsafe { grp.add(sk_off).cast::<SiftPreaggSketchRef>().add(j) }
}
#[inline]
pub(crate) fn dist_ref_ptr(
    cd: &SiftPreaggCubeDesc,
    grp: *mut u8,
    slot: usize,
) -> *mut SiftPreaggDistRef {
    unsafe { grp.add(cd.dist_offset(slot)).cast() }
}
fn grow_impl(b: &mut CPreaggBuild, mut new_ng: u32) -> Result<(), SiftError> {
    unsafe {
        if new_ng <= b.ng {
            return Ok(());
        }
        if b.ng <= u32::MAX / 2 {
            new_ng = new_ng.max(b.ng * 2);
        }
        let (old_n, new_n) = ((b.ng as usize) + 1, (new_ng as usize) + 1);
        let nc = b.plan.ncubes.max(0) as usize;
        for k in 0..nc {
            let nf = pg_alloc_in(b.cx, new_n * size_of::<u32>(), false)?.cast::<u32>();
            if !b.first[k].is_null() {
                sift_pg_base::guard::copy_opt(b.first[k], nf, old_n);
                sift_host_free(b.first[k]);
            }
            for g in old_n..new_n {
                nf.add(g).write(b.ncells[k]);
            }
            b.first[k] = nf;
            if !b.staged_at[k].is_null() {
                let ns = pg_alloc_in(b.cx, new_n * size_of::<u64>(), true)?.cast::<u64>();
                sift_pg_base::guard::copy_opt(b.staged_at[k], ns, old_n);
                sift_host_free(b.staged_at[k]);
                b.staged_at[k] = ns;
            }
        }
        b.ng = new_ng;
        Ok(())
    }
}
fn sort_cells_by_key(cells: &mut [u8], n: usize, csize: usize) {
    crate::f2::storage::lookup::raw_map::sort_cells_vec(cells, n, csize);
}
/* ---- Direct Non-Throwing Exports ---- */
pub unsafe fn sift_preagg_v2_cube_elems(b: *const CPreaggBuild) -> *const u64 {
    unsafe { b.as_ref() }.map_or(ptr::null(), |bld| bld.cube_elems.as_ptr())
}
pub unsafe fn sift_preagg_v2_member_rows(b: *const CPreaggBuild) -> u64 {
    unsafe { b.as_ref() }.map_or(0, |bld| bld.member_rows)
}
pub unsafe extern "C" fn sift_preagg_v2_finish(b: *mut CPreaggBuild, len: *mut u64) -> *mut c_void {
    unsafe { sift_preagg_v2_finish_ng(b, (*b).ng, len) }
}
/* ---- SIFT_RS_CALL Entrypoints ---- */
pub unsafe fn sift_rs_preagg_v2_grow(
    b: *mut CPreaggBuild,
    new_ng: u32,
) -> Result<(), sift_host::SiftError> {
    grow_impl(unsafe { &mut *b }, new_ng)
}
pub unsafe fn sift_rs_preagg_v2_skip_granule(
    bld: &mut CPreaggBuild,
    g: u32,
) -> Result<(), SiftError> {
    unsafe {
        grow_impl(bld, g + 1)?;
        let nc = bld.plan.ncubes.max(0) as usize;
        for k in 0..nc {
            bld.first[k].add((g + 1) as usize).write(bld.ncells[k]);
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggV2AddSelectedArgs {
    pub b: *mut CPreaggBuild,
    pub g: u32,
    pub cols: *const SiftColIn,
    pub nrows: c_int,
    pub dicts: *const *const SiftDictEnc,
    pub selected: *const bool,
    pub granule_bytes: u64,
    pub out_all: *mut bool,
}
pub unsafe fn sift_rs_preagg_v2_add_selected(
    SiftRsPreaggV2AddSelectedArgs {
        b,
        g,
        cols,
        nrows,
        dicts,
        selected,
        granule_bytes,
        out_all,
    }: SiftRsPreaggV2AddSelectedArgs,
) -> Result<(), SiftError> {
    unsafe {
        let bld = &mut *b;
        let off_max = sift_f2c_limit_preagg_off_max();
        let dir_bytes = align8((u64::from(bld.ng) + 1) * 4);
        let nc = bld.plan.ncubes.max(0) as usize;
        let mut used_all = 32u64 + (nc as u64) * (152 + dir_bytes) + bld.dist.len;
        let mut all = true;
        build_seal_impl(bld, g)?;
        let old = sift_r3_memctx_switch(bld.gcx);
        let res = (|| -> Result<(), SiftError> {
            budget_add_granule(
                &mut *bld.budget,
                granule_bytes,
                nrows.max(0) as u32,
                bld.plan.ncols,
            );
            if selected.is_null() {
                bld.member_rows += nrows.max(0) as u64;
            } else {
                let sel = sift_pg_base::guard::opt_slice(selected, nrows.max(0) as usize);
                bld.member_rows += sel.iter().filter(|&&v| v).count() as u64;
            }
            for k in 0..nc {
                used_all += build_cube_bytes(bld, k) + u64::from(bld.plan.cube[k].nsketches) * 8;
            }
            struct HoistedBorrowGuard {
                plan: *const sift_abi::handles::Plan,
                active: bool,
            }
            impl Drop for HoistedBorrowGuard {
                fn drop(&mut self) {
                    if self.active {
                        let _ = sift_pg_base::guard::host_out(false, |output, eb| {
                            // SAFETY: Clearing the hoisted granule borrow only reads `self.plan`.
                            unsafe {
                                sift_r3_preagg_v2_cube_granule_try(
                                    ptr::null(),
                                    ptr::null(),
                                    ptr::null(),
                                    0,
                                    0,
                                    ptr::null(),
                                    ptr::null(),
                                    self.plan,
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    output,
                                    eb,
                                )
                            }
                        });
                    }
                }
            }
            let mut _hoist_guard = HoistedBorrowGuard {
                plan: (&raw const bld.plan).cast(),
                active: false,
            };
            if nc > 1 {
                _hoist_guard.active = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_r3_preagg_v2_cube_granule_try(
                        ptr::null(),
                        ptr::null(),
                        cols,
                        bld.plan.ncols,
                        nrows,
                        dicts,
                        selected,
                        (&raw const bld.plan).cast(),
                        bld.budget,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        output,
                        eb,
                    )
                })?;
            }
            for k in 0..nc {
                let mut cells = SiftPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                let mut dist = SiftPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                let (mut ncells, mut cflags) = (0u32, 0u8);
                let elements = (bld.plan.cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
                let exempt = ((bld.plan.exempt >> k) & 1) != 0;
                let min_bytes = if nrows > 0 {
                    bld.plan.cube[k].cell_size() as u64
                } else {
                    0
                };
                let b_ref = &*bld.budget;
                let mut ok = if exempt {
                    budget_exempt_fits(b_ref, min_bytes)
                } else {
                    budget_fits(b_ref, elements, min_bytes)
                };
                if ok {
                    let gran_ok = sift_pg_base::guard::host_out(false, |output, eb| {
                        sift_r3_preagg_v2_cube_granule_try(
                            &bld.plan.cube[k],
                            bld.plan.sketches[k].as_ptr(),
                            cols,
                            bld.plan.ncols,
                            nrows,
                            dicts,
                            selected,
                            (&raw const bld.plan).cast(),
                            bld.budget,
                            &mut cells,
                            &mut dist,
                            &mut ncells,
                            &mut cflags,
                            output,
                            eb,
                        )
                    })?;
                    let b_ref2 = &*bld.budget;
                    ok = gran_ok
                        && u64::from(bld.ncells[k]) + u64::from(ncells) <= u64::from(u32::MAX)
                        && bld.dist.len + dist.len <= off_max
                        && used_all + cells.len + dist.len <= SIFT_PAG_AGG_CAP
                        && if exempt {
                            budget_exempt_fits(b_ref2, cells.len + dist.len)
                        } else {
                            budget_fits(b_ref2, elements, cells.len + dist.len)
                        };
                }
                if ok {
                    let mut dir_off = 32u64 + (nc as u64) * 152;
                    for j in 0..(nc.saturating_sub(1)) {
                        dir_off += dir_bytes
                            + u64::from(bld.plan.cube[j].nsketches) * 8
                            + if j == k {
                                cells.len
                            } else {
                                build_cube_bytes(bld, j)
                            };
                    }
                    if k + 1 < nc {
                        dir_off += build_cube_bytes(bld, k);
                    }
                    ok = dir_off <= off_max
                        && used_all + cells.len + dist.len <= u64::from(u32::MAX);
                }
                bld.first[k].add(g as usize).write(bld.ncells[k]);
                if ok {
                    let cd = &bld.plan.cube[k];
                    let csize = cd.cell_size();
                    let nd = cd.cell_ndist();
                    for i in 0..(ncells as usize) {
                        let grp_ptr = cells.data.add(i * csize);
                        let grp = &*grp_ptr.cast::<SiftPreaggGroupHdr>();
                        let skip_elem = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0
                            && cd.ndims > 1
                            && (grp.dim_null_mask & (1u16 << (cd.ndims - 1))) != 0;
                        if !skip_elem {
                            bld.cube_elems[k] += grp.row_count;
                        }
                        for j in 0..usize::from(cd.nsketches) {
                            let r = &mut *sketch_ref_ptr(cd, grp_ptr, j);
                            if r.len != 0 {
                                r.off += bld.dist.len as u32;
                            }
                        }
                        for slot in 0..nd {
                            let r = &mut *dist_ref_ptr(cd, grp_ptr, slot);
                            if r.len != 0 {
                                r.off += bld.dist.len as u32;
                            }
                        }
                    }
                    {
                        let _ = sift_r3_memctx_switch(bld.cx);
                        if cells.len > 0 {
                            let _ = part_buf_append(
                                &mut bld.cells[k],
                                sift_pg_base::guard::opt_slice(cells.data, cells.len as usize),
                            );
                        }
                        if dist.len > 0 {
                            let _ = part_buf_append(
                                &mut bld.dist,
                                sift_pg_base::guard::opt_slice(dist.data, dist.len as usize),
                            );
                        }
                        let _ = sift_r3_memctx_switch(bld.gcx);
                    }
                    bld.ncells[k] += ncells;
                    budget_use(&mut *bld.budget, exempt, elements, cells.len + dist.len);
                    used_all += cells.len + dist.len;
                    bld.cube_flags[k] |= cflags;
                }
                all &= ok;
                sift_r3_f2pc_memctx_reset(bld.gcx);
            }
            Ok(())
        })();
        {
            let _ = sift_r3_memctx_switch(old);
        }
        res?;
        for k in 0..nc {
            bld.first[k].add((g + 1) as usize).write(bld.ncells[k]);
        }
        out_all.write(all);
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_v2_remap_images(
    bld: &mut CPreaggBuild,
    ng: u32,
    dicts: *const *const SiftDictEnc,
    ndicts: c_int,
    out_fits: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let nc = bld.plan.ncubes.max(0) as usize;
        let mut dist = SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let (mut budget, mut cells_bytes) = (*bld.budget, 0u64);
        for k in 0..nc {
            cells_bytes += build_cube_bytes(bld, k);
        }
        let dist_cap = SIFT_PAG_AGG_CAP.saturating_sub(cells_bytes);
        let mut fits = true;
        let nd_u = ndicts.max(0) as usize;
        for k in 0..nc {
            if !fits {
                break;
            }
            let cd = bld.plan.cube[k];
            let csize = cd.cell_size();
            let nd_slots = cd.cell_ndist();
            let mut staged = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let mut scratch = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let at = if bld.sealed > 0 {
                pg_alloc_cur(((bld.ng as usize) + 1) * size_of::<u64>(), true)?.cast::<u64>()
            } else {
                ptr::null_mut()
            };
            for g in 0..ng {
                let n = *bld.first[k].add((g + 1) as usize) - *bld.first[k].add(g as usize);
                if n > 0 {
                    let cells_ptr = build_granule_cells_impl(bld, k, g, &mut scratch)?;
                    for i in 0..(n as usize) {
                        let grp_ptr = cells_ptr.add(i * csize);
                        let grp = &mut *grp_ptr.cast::<SiftPreaggGroupHdr>();
                        if grp.row_count != 0 {
                            for d in 0..usize::from(cd.ndims) {
                                let leaf = usize::from(cd.dim_leaf[d]);
                                let is_dict = cd.dim_kind[d] == SIFT_PDIM_DICT32
                                    || cd.dim_kind[d] == SIFT_PDIM_IMAGE32;
                                if is_dict && leaf < nd_u && (grp.dim_null_mask & (1u16 << d)) == 0
                                {
                                    let dict_opt = (*dicts.add(leaf)).as_ref();
                                    if let Some(dict) = dict_opt
                                        && !dict.row_codes.is_null()
                                    {
                                        grp.keys[d] =
                                            i64::from(*dict.row_codes.add(grp.keys[d] as usize));
                                    }
                                }
                            }
                        }
                        for s in 0..usize::from(cd.nsketches) {
                            let r = &mut *sketch_ref_ptr(&cd, grp_ptr, s);
                            if r.len > 0 {
                                let slice_b = sift_pg_base::guard::opt_slice(
                                    bld.dist.data.add(r.off as usize),
                                    r.len as usize,
                                );
                                let _ = part_buf_append(&mut dist, slice_b);
                                r.off = (dist.len - u64::from(r.len)) as u32;
                            }
                        }
                        for slot in 0..nd_slots {
                            let d_idx = if cd.bin_meas != 0 { slot / 6 } else { slot };
                            let leaf = usize::from(cd.dist_leaf[d_idx]);
                            let dp = if leaf < nd_u {
                                *dicts.add(leaf)
                            } else {
                                ptr::null()
                            };
                            let r = &mut *dist_ref_ptr(&cd, grp_ptr, slot);
                            let bytes_ptr = if bld.dist.data.is_null() {
                                ptr::null()
                            } else {
                                bld.dist.data.add(r.off as usize).cast_const()
                            };
                            let dict_opt = dp.as_ref();
                            if (r.mode == SIFT_PDIST_INLINE_U32 || r.len != 0)
                                && let Some(dict) = dict_opt
                                && !dict.row_codes.is_null()
                            {
                                *r = sift_preagg_distinct_remap(&mut dist, r, bytes_ptr, dp);
                                if r.mode == SIFT_PDIST_OVERFLOW {
                                    grp.flags |= SIFT_PGRP_DIST_OVERFLOW;
                                }
                            } else if r.len != 0 {
                                r.off = dist.len as u32;
                                let _ = part_buf_append(
                                    &mut dist,
                                    sift_pg_base::guard::opt_slice(bytes_ptr, usize::from(r.len)),
                                );
                            }
                        }
                        if dist.len > dist_cap {
                            fits = false;
                            break;
                        }
                    }
                    if !fits {
                        break;
                    }
                    let cs = sift_pg_base::guard::opt_slice_mut(cells_ptr, (n as usize) * csize);
                    sort_cells_by_key(cs, n as usize, csize);
                    if g < bld.sealed {
                        stage_run_impl(bld.stage_alg, &mut staged, cs)?;
                    }
                }
                if g < bld.sealed && !at.is_null() {
                    at.add((g + 1) as usize).write(staged.len);
                }
            }
            if fits && !at.is_null() {
                part_buf_free(&mut bld.staged[k]);
                sift_host_free(bld.staged_at[k]);
                bld.staged[k] = staged;
                bld.staged_at[k] = at;
            }
            part_buf_free(&mut scratch);
        }
        budget.used_exempt = 0;
        fits = fits
            && sift_preagg_build_fits(bld, ng, &dist, -1, 0, 0)
            && budget_exempt_fits(&budget, cells_bytes + dist.len);
        part_buf_free(&mut bld.dist);
        bld.dist = dist;
        out_fits.write(fits);
        Ok(())
    }
}
