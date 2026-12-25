//! Live C-ABI cutover replacing `src/col/f2/preagg/v2_join.c`, backed by
//! `sift-f2-preagg`.

use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_PDIM_DICT32;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_NULL_GROUPS, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES,
};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::preagg_rollup::sift_preagg_sec_gran_cells;
use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::f2_derived_compact_ffi::{SiftPartBuf, part_buf_append, part_buf_free};
use crate::f2c_preagg_derived_ffi::preagg_decl::sift_preagg_cube_declared;
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::{
    SiftPreaggSecHdr, SiftPreaggSketchSpec, sift_preagg_v2_assemble,
};
use crate::f2c_preagg_derived_ffi::preagg_v2_join::{
    sift_preagg_copy_sketches, sift_preagg_same_cube, sift_preagg_v2_cells_fit,
};
use crate::f2d_storage_ffi::abi::{CGranuleDesc, SEC_PREAGG};
use crate::ffi_guard;

use super::pg_alloc_cur;
use super::preagg_v2_add::{
    budget_add_granule, budget_exempt_fits, budget_fits, budget_use, dist_ref_ptr,
};
use super::preagg_v2_stage::{
    CPreaggBudget, CPreaggBuild, build_seal_impl, sift_preagg_build_fits,
};
use super::preagg_v2_wire::{
    CPreaggPart, check_cubes_impl, check_granule_dir_impl, check_places_impl, check_sketches_impl,
    corrupt, layout_cube_desc_size, sec_within, unpack_cube_desc, wire_layout_buf,
};

const SIFT_PAG_BUDGET_SLACK: u64 = 65536;
const SIFT_GDESC_PREAGG_SKIP: u16 = 1 << 5;
const SIFT_DERIVED_LEAF_BASE: u16 = 0xFF00;
const OFF_PART_HDR_NGRANULES: usize = 48;

pub type CopyKeyFn = unsafe extern "C" fn(arg: *mut c_void, leaf: c_int, key: *mut i64) -> bool;

use crate::f2c_preagg_derived_ffi::host_try::host_try_unit;

unsafe extern "C" {
    fn sift_part_read_section(
        rel: *mut c_void,
        part: *const c_void,
        tag: u16,
        len_out: *mut u64,
    ) -> *mut u8;
}

#[inline]
unsafe fn sift_r3_memctx_switch(cx: *mut c_void) -> *mut c_void {
    // SAFETY: PG MemoryContextSwitchTo.
    unsafe { MemoryContextSwitchTo(cx) }
}

#[inline]
unsafe fn sift_r3_part_read_section_try(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: *mut u64,
    data_out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *len_out = 0;
        *data_out = ptr::null_mut();
        host_try_unit(err, || {
            *data_out = sift_part_read_section(rel, part, tag, len_out);
        })
    }
}

#[inline]
unsafe fn sift_r3_preagg_copy_key_try(
    cb: CopyKeyFn,
    arg: *mut c_void,
    leaf: c_int,
    key: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *ok_out = false;
        host_try_unit(err, || {
            *ok_out = cb(arg, leaf, key);
        })
    }
}

fn copy_cells_impl(
    sec: &[u8],
    layout: u32,
    cubes: &[SiftPreaggCubeDesc],
    k: usize,
    g: u32,
    cells: &mut SiftPartBuf,
    dist: &mut SiftPartBuf,
) -> Result<u64, SiftError> {
    // SAFETY: `sec` holds at least 32 bytes.
    let hdr: SiftPreaggSecHdr = unsafe { ptr::read_unaligned(sec.as_ptr().cast()) };
    let cd = &cubes[k];
    let size = cd.cell_size() as usize;
    let nd = cd.cell_ndist() as usize;
    let before = cells.len + dist.len;
    let cbase = cells.len;
    let mut ncells = 0u32;
    // SAFETY: pure Rust helper in `f2_derived_compact_ffi::preagg_rollup`.
    if !unsafe {
        sift_preagg_sec_gran_cells(
            sec.as_ptr(),
            sec.len() as u64,
            layout,
            cubes.as_ptr(),
            k as c_int,
            g,
            cells,
            &mut ncells,
        )
    } {
        return Err(corrupt("the cells of a granule"));
    }
    for i in 0..(ncells as usize) {
        // SAFETY: `cbase + i * size` lies inside `cells.data`.
        let grp_ptr = unsafe { cells.data.add((cbase as usize) + i * size) };
        // SAFETY: pure Rust helper in `f2c_preagg_derived_ffi::preagg_v2_join`.
        if !unsafe {
            sift_preagg_copy_sketches(
                cd,
                grp_ptr.cast(),
                sec.as_ptr().cast(),
                sec.len() as u64,
                dist,
            )
        } {
            return Err(corrupt("a sketch of a preagg cell"));
        }
        for d in 0..nd {
            // SAFETY: `d < nd` within cell's dist refs.
            let r = unsafe { &mut *dist_ref_ptr(cd, grp_ptr, d) };
            if r.len == 0 {
                continue;
            }
            let off = u64::from(r.off);
            let rlen = u64::from(r.len);
            if hdr.dist_off == 0 || !sec_within(hdr.dist_off, off, rlen, sec.len() as u64) {
                return Err(corrupt("a set of distinct values"));
            }
            r.off = dist.len as u32;
            let start = (hdr.dist_off + off) as usize;
            // SAFETY: `dist` is valid.
            let _ = unsafe { part_buf_append(dist, &sec[start..(start + rlen as usize)]) };
        }
    }
    Ok(cells.len + dist.len - before)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_copy_granule`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_copy_granule(
    b: *mut CPreaggBuild,
    _rel: *mut c_void,
    src: *const CPreaggPart,
    sec: *const c_char,
    from: u32,
    to: u32,
    gd: *const CGranuleDesc,
    map_key: Option<CopyKeyFn>,
    arg: *mut c_void,
    out_complete: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b`, `src`, `gd` are valid.
        let (bld, sp, gdesc) = unsafe { (&mut *b, &*src, &*gd) };
        build_seal_impl(bld, to)?;
        // SAFETY: switches to `bld.cx`.
        let old = unsafe { sift_r3_memctx_switch(bld.cx) };
        let res = (|| -> Result<bool, SiftError> {
            // SAFETY: `bld.budget` is valid.
            budget_add_granule(
                unsafe { &mut *bld.budget },
                u64::from(gdesc.data_len),
                u32::from(gdesc.nrows),
                bld.plan.ncols,
            );
            let nc = bld.plan.ncubes.max(0) as usize;
            // SAFETY: `sec` holds `sp.sec_len` readable bytes.
            let sec_s = unsafe { slice::from_raw_parts(sec.cast::<u8>(), sp.sec_len as usize) };
            let mut complete = true;
            for k in 0..nc {
                let cd = &sp.cube[k];
                let at = bld.cells[k].len;
                let dat = bld.dist.len;
                let csize = u64::from(cd.cell_size());
                let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
                let exempt = ((bld.plan.exempt >> k) & 1) != 0;
                // SAFETY: `to <= bld.ng`.
                unsafe { bld.first[k].add(to as usize).write(bld.ncells[k]) };
                let bytes = copy_cells_impl(
                    sec_s,
                    sp.wire_layout,
                    &sp.cube[..nc],
                    k,
                    from,
                    &mut bld.cells[k],
                    &mut bld.dist,
                )?;
                let ncells = u64::from(bld.ncells[k]) + (bld.cells[k].len - at) / csize;
                // SAFETY: `bld.budget` is valid.
                let b_ref = unsafe { &*bld.budget };
                // SAFETY: pure Rust helper.
                let mut fits = unsafe {
                    sift_preagg_build_fits(
                        bld,
                        bld.ng,
                        &bld.dist,
                        k as c_int,
                        bld.cells[k].len - at,
                        ncells,
                    )
                } && if exempt {
                    budget_exempt_fits(b_ref, bytes)
                } else {
                    budget_fits(b_ref, elements, bytes)
                };
                if fits && let Some(mk) = map_key {
                    let mut i = at;
                    while fits && i < bld.cells[k].len {
                        // SAFETY: `i` points to a cell inside `bld.cells[k].data`.
                        let grp = unsafe {
                            &mut *bld.cells[k]
                                .data
                                .add(i as usize)
                                .cast::<SiftPreaggGroupHdr>()
                        };
                        for d in 0..usize::from(cd.ndims) {
                            if (grp.dim_null_mask & (1u16 << d)) == 0
                                && (cd.dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE
                                    || cd.dim_kind[d] == SIFT_PDIM_DICT32)
                            {
                                let mut ok = false;
                                crate::guard::host_try(|eb| {
                                    // SAFETY: wraps `map_key` in `SIFT_HOST_TRY`.
                                    unsafe {
                                        sift_r3_preagg_copy_key_try(
                                            mk,
                                            arg,
                                            c_int::from(cd.dim_leaf[d]),
                                            &mut grp.keys[d],
                                            &mut ok,
                                            eb,
                                        )
                                    }
                                })?;
                                fits = ok;
                                if !fits {
                                    break;
                                }
                            }
                        }
                        i += csize;
                    }
                }
                if fits {
                    // SAFETY: `bld.budget` is valid.
                    budget_use(unsafe { &mut *bld.budget }, exempt, elements, bytes);
                    bld.ncells[k] = ncells as u32;
                    bld.cube_flags[k] |= cd.flags & SIFT_PCUBE_NULL_GROUPS;
                } else {
                    bld.cells[k].len = at;
                    bld.dist.len = dat;
                }
                // SAFETY: `to + 1 <= bld.ng`.
                unsafe { bld.first[k].add((to + 1) as usize).write(bld.ncells[k]) };
                complete &= fits;
            }
            Ok(complete)
        })();
        // SAFETY: restores caller MemoryContext.
        unsafe {
            let _ = sift_r3_memctx_switch(old);
        }
        let complete = res?;
        // SAFETY: `out_complete` is writable.
        unsafe { out_complete.write(complete) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_put_granule_cells`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_put_granule_cells(
    b: *mut CPreaggBuild,
    cube: c_int,
    to: u32,
    cells: *const c_void,
    ncells: u32,
    extra_flags: u8,
    gd: *const CGranuleDesc,
    out_fits: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        let bld = unsafe { &mut *b };
        let k = cube as usize;
        let cd = &bld.plan.cube[k];
        let csize = u64::from(cd.cell_size());
        let bytes = u64::from(ncells) * csize;
        let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
        let exempt = ((bld.plan.exempt >> k) & 1) != 0;
        build_seal_impl(bld, to)?;
        // SAFETY: switches to `bld.cx`.
        let old = unsafe { sift_r3_memctx_switch(bld.cx) };
        let at = bld.cells[k].len;
        // SAFETY: `gd` is null or valid.
        let gd_opt = unsafe { gd.as_ref() };
        if cube == 0
            && let Some(gdesc) = gd_opt
        {
            // SAFETY: `bld.budget` is valid.
            budget_add_granule(
                unsafe { &mut *bld.budget },
                u64::from(gdesc.data_len),
                u32::from(gdesc.nrows),
                bld.plan.ncols,
            );
        }
        // SAFETY: `to <= bld.ng`.
        unsafe { bld.first[k].add(to as usize).write(bld.ncells[k]) };
        if bytes > 0 {
            // SAFETY: `cells` holds `bytes` readable bytes.
            let _ = unsafe {
                part_buf_append(
                    &mut bld.cells[k],
                    slice::from_raw_parts(cells.cast::<u8>(), bytes as usize),
                )
            };
        }
        // SAFETY: `bld.budget` is valid.
        let b_ref = unsafe { &*bld.budget };
        // SAFETY: pure Rust helper.
        let fits = unsafe {
            sift_preagg_build_fits(
                bld,
                bld.ng,
                &bld.dist,
                cube,
                bytes,
                u64::from(bld.ncells[k]) + u64::from(ncells),
            )
        } && if exempt {
            budget_exempt_fits(b_ref, bytes)
        } else {
            budget_fits(b_ref, elements, bytes)
        };
        if fits {
            // SAFETY: `bld.budget` is valid.
            budget_use(unsafe { &mut *bld.budget }, exempt, elements, bytes);
            bld.ncells[k] += ncells;
            bld.cube_flags[k] |= extra_flags & SIFT_PCUBE_NULL_GROUPS;
        } else {
            bld.cells[k].len = at;
        }
        // SAFETY: `to + 1 <= bld.ng`.
        unsafe { bld.first[k].add((to + 1) as usize).write(bld.ncells[k]) };
        // SAFETY: restores caller MemoryContext.
        unsafe {
            let _ = sift_r3_memctx_switch(old);
            out_fits.write(fits);
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_join`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_join(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    dir: *mut CGranuleDesc,
    decl: *const c_void,
    len_out: *mut u64,
    out_sec: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_sec` is writable.
        unsafe { out_sec.write(ptr::null_mut()) };
        let nu = n.max(0) as usize;
        if nu == 0 {
            return Ok(());
        }
        // SAFETY: `src` holds `nu` part pointers.
        let parts = unsafe { slice::from_raw_parts(src, nu) };
        let mut ng = 0u32;
        for &p in parts {
            // SAFETY: `p` is a valid `SiftPart`.
            let png = unsafe {
                p.cast::<u8>()
                    .add(OFF_PART_HDR_NGRANULES)
                    .cast::<u32>()
                    .read()
            };
            ng = ng.saturating_add(png);
        }

        let mut h0 = SiftPreaggSecHdr::default();
        // SAFETY: `SiftPreaggCubeDesc` is a plain C-ABI POD struct.
        let zero_cd: SiftPreaggCubeDesc = unsafe { core::mem::zeroed() };
        let mut cube = [zero_cd; SIFT_PREAGG_MAX_CUBES];
        let mut sketches =
            [[SiftPreaggSketchSpec::default(); SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES];
        let mut cells = [SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        }; SIFT_PREAGG_MAX_CUBES];
        let mut dist = SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let mut first: [*mut u32; SIFT_PREAGG_MAX_CUBES] = [ptr::null_mut(); SIFT_PREAGG_MAX_CUBES];
        let mut goff = 0u32;
        let mut flags = 0u32;
        let mut budget = CPreaggBudget {
            slack: SIFT_PAG_BUDGET_SLACK,
            ..CPreaggBudget::default()
        };
        let mut out_ptr: *mut c_void = ptr::null_mut();

        let res: Result<(), SiftError> = (|| {
            for (i, &p) in parts.iter().enumerate() {
                let mut slen = 0u64;
                let mut sec_ptr: *mut u8 = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: wraps `sift_part_read_section` in `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_part_read_section_try(
                            rel,
                            p,
                            SEC_PREAGG,
                            &mut slen,
                            &mut sec_ptr,
                            eb,
                        )
                    }
                })?;
                if sec_ptr.is_null() || slen < size_of::<SiftPreaggSecHdr>() as u64 {
                    if !sec_ptr.is_null() {
                        // SAFETY: frees `sec_ptr`.
                        unsafe { sift_host_free(sec_ptr.cast()) };
                    }
                    return Err(corrupt("its size"));
                }
                // SAFETY: `sec_ptr` holds `slen` readable bytes.
                let sec_s = unsafe { slice::from_raw_parts(sec_ptr, slen as usize) };
                let layout = wire_layout_buf(sec_s);
                // SAFETY: `sec_s` holds at least 32 bytes.
                let hdr: SiftPreaggSecHdr = unsafe { ptr::read_unaligned(sec_s.as_ptr().cast()) };
                let step = (|| -> Result<bool, SiftError> {
                    check_places_impl(&hdr, layout, slen)?;
                    let cd_size = layout_cube_desc_size(layout) as usize;
                    let nc = usize::from(hdr.ncubes);
                    let mut cd = [zero_cd; SIFT_PREAGG_MAX_CUBES];
                    for (k, slot) in cd.iter_mut().enumerate().take(nc) {
                        let coff = (hdr.cubes_off as usize) + k * cd_size;
                        *slot = unpack_cube_desc(layout, &sec_s[coff..(coff + cd_size)]);
                    }
                    check_cubes_impl(p, SEC_PREAGG, &hdr, layout, &cd[..nc], slen, 0)?;
                    if i == 0 {
                        h0 = hdr;
                        cube[..nc].copy_from_slice(&cd[..nc]);
                        for slot in first.iter_mut().take(nc) {
                            *slot = pg_alloc_cur(((ng as usize) + 1) * size_of::<u32>(), true)?
                                .cast::<u32>();
                        }
                    } else if hdr.ncubes != h0.ncubes {
                        return Ok(false);
                    }
                    flags |= hdr.flags;
                    for k in 0..usize::from(h0.ncubes) {
                        let gdo = cd[k].gran_dir_off as usize;
                        // SAFETY: validated by `check_cubes_impl`.
                        let pf = unsafe {
                            slice::from_raw_parts(
                                sec_s.as_ptr().add(gdo).cast::<u32>(),
                                (hdr.ngranules as usize) + 1,
                            )
                        };
                        let sk_n = usize::from(cd[k].nsketches);
                        let sk_bytes = sk_n * size_of::<SiftPreaggSketchSpec>();
                        let sk_off = (cd[k].cells_off as usize) - sk_bytes;
                        let mut cur_sk =
                            [SiftPreaggSketchSpec::default(); SIFT_PREAGG_MAX_SKETCHES];
                        for (j, slot) in cur_sk.iter_mut().enumerate().take(sk_n) {
                            // SAFETY: `sk_off + j * 8` lies within `sec_s`.
                            *slot = unsafe {
                                ptr::read_unaligned(sec_s.as_ptr().add(sk_off + j * 8).cast())
                            };
                        }
                        check_sketches_impl(p, &cd[k], &cur_sk[..sk_n])?;
                        if i == 0 {
                            sketches[k][..sk_n].copy_from_slice(&cur_sk[..sk_n]);
                        }
                        // SAFETY: pure Rust helper.
                        if !unsafe { sift_preagg_same_cube(&cd[k], &cube[k]) }
                            || sketches[k][..sk_n] != cur_sk[..sk_n]
                        {
                            return Ok(false);
                        }
                        check_granule_dir_impl(&cd[k], layout, pf, hdr.ngranules, slen)?;
                        cube[k].flags |= cd[k].flags;
                    }
                    for g in 0..hdr.ngranules {
                        // SAFETY: `goff + g < ng` within `dir`.
                        let gd_ref = unsafe { &mut *dir.add((goff + g) as usize) };
                        budget.data += u64::from(gd_ref.data_len);
                        for k in 0..usize::from(h0.ncubes) {
                            let gdo = cd[k].gran_dir_off as usize;
                            // SAFETY: validated by `check_cubes_impl`.
                            let (p0, p1) = unsafe {
                                let pfp = sec_s.as_ptr().add(gdo).cast::<u32>();
                                (
                                    ptr::read_unaligned(pfp.add(g as usize)),
                                    ptr::read_unaligned(pfp.add((g + 1) as usize)),
                                )
                            };
                            let elements = (cd[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
                            // SAFETY: pure Rust helper.
                            let exempt = unsafe { sift_preagg_cube_declared(decl.cast(), &cd[k]) };
                            let csize = u64::from(cd[k].cell_size());
                            let at = cells[k].len;
                            let dat = dist.len;
                            // SAFETY: `goff + g < ng`.
                            unsafe {
                                first[k].add((goff + g) as usize).write((at / csize) as u32);
                            }
                            if p0 == p1 {
                                continue;
                            }
                            let bytes = copy_cells_impl(
                                sec_s,
                                layout,
                                &cd[..usize::from(h0.ncubes)],
                                k,
                                g,
                                &mut cells[k],
                                &mut dist,
                            )?;
                            // SAFETY: pure Rust helper.
                            let fits = unsafe {
                                sift_preagg_v2_cells_fit(
                                    c_int::from(h0.ncubes),
                                    cube.as_ptr(),
                                    ng,
                                    cells.as_ptr(),
                                    &dist,
                                    cells[k].len / csize,
                                )
                            } && (i == 0
                                || if exempt {
                                    budget_exempt_fits(&budget, bytes)
                                } else {
                                    budget_fits(&budget, elements, bytes)
                                });
                            if !fits {
                                cells[k].len = at;
                                dist.len = dat;
                                gd_ref.flags |= SIFT_GDESC_PREAGG_SKIP;
                            } else {
                                budget_use(&mut budget, exempt, elements, bytes);
                            }
                        }
                    }
                    goff += hdr.ngranules;
                    Ok(true)
                })();
                // SAFETY: frees `sec_ptr`.
                unsafe { sift_host_free(sec_ptr.cast()) };
                if !step? {
                    return Ok(());
                }
            }
            for k in 0..usize::from(h0.ncubes) {
                let csize = u64::from(cube[k].cell_size());
                // SAFETY: `ng` within `first[k]`.
                unsafe {
                    first[k]
                        .add(ng as usize)
                        .write((cells[k].len / csize) as u32)
                };
            }
            // SAFETY: pure Rust helper.
            out_ptr = unsafe {
                sift_preagg_v2_assemble(
                    c_int::from(h0.ncubes),
                    cube.as_ptr(),
                    sketches.as_ptr().cast(),
                    ng,
                    flags,
                    first.as_ptr().cast(),
                    cells.as_ptr(),
                    &dist,
                    len_out,
                )
            };
            Ok(())
        })();

        for k in 0..usize::from(h0.ncubes) {
            // SAFETY: frees temp buffers.
            unsafe {
                part_buf_free(&mut cells[k]);
                if !first[k].is_null() {
                    sift_host_free(first[k].cast());
                }
            }
        }
        // SAFETY: frees temp dist buffer.
        unsafe { part_buf_free(&mut dist) };
        res?;
        // SAFETY: `out_sec` is writable.
        unsafe { out_sec.write(out_ptr) };
        Ok(())
    })
}
