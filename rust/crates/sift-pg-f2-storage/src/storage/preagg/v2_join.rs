use crate::c::sift_host_free;
use crate::f2::storage::abi::SIFT_DERIVED_LEAF_BASE;
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::abi::base::{CGranuleDesc, SEC_PREAGG};
use crate::f2::storage::abi::consts::SIFT_GDESC_PREAGG_SKIP;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::common::{part_buf_append, part_buf_free};
use crate::f2::storage::preagg::rollup::{SiftPreaggSecGranCellsArgs, sift_preagg_sec_gran_cells};
use crate::f2::storage::preagg::types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::f2::storage::preagg::v2_add::dist_ref;
use crate::f2::storage::preagg::v2_stage::{CPreaggBudget, CPreaggBuild, build_seal_impl, sift_preagg_build_fits};
use crate::f2::storage::preagg::v2_wire::{
    CPreaggPart, check_cubes_impl, check_granule_dir_impl, check_places_impl, check_sketches_impl, corrupt,
    layout_cube_desc_size, sec_within, unpack_cube_desc, wire_layout_buf,
};
use crate::host::{SiftPreaggSecHdr, SiftPreaggSketchSpec};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PDIM_DICT32;
use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_NULL_GROUPS, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES,
};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{OpenPart, PartReader};
/// Gives a key that is a code in a dictionary of the source its code in the copy, or `None` if it cannot have one.
pub type MapKey<'a> = dyn FnMut(c_int, i64) -> Result<Option<i64>, SiftError> + 'a;

fn copy_cells_impl(
    sec: &[u8],
    layout: u32,
    cubes: &[SiftPreaggCubeDesc],
    k: usize,
    g: u32,
    cells: &mut SiftPartBuf,
    dist: &mut SiftPartBuf,
) -> Result<u64, SiftError> {
    unsafe {
        let hdr: SiftPreaggSecHdr = ptr::read_unaligned(sec.as_ptr().cast());
        let cd = &cubes[k];
        let size = cd.cell_size();
        let nd = cd.cell_ndist();
        let before = cells.len + dist.len;
        let (cbase, mut ncells) = (cells.len, 0u32);
        if !sift_preagg_sec_gran_cells(SiftPreaggSecGranCellsArgs {
            sec: sec.as_ptr(),
            slen: sec.len() as u64,
            layout,
            cubes: cubes.as_ptr(),
            k: k as i32,
            g,
            cells,
            ncells_ref: &mut ncells,
        }) {
            return Err(corrupt("the cells of a granule"));
        }
        for i in 0..(ncells as usize) {
            let grp_ptr = cells.data.add((cbase as usize) + i * size);
            if !(crate::host::bindings().preagg.sift_preagg_copy_sketches)(
                cd,
                grp_ptr.cast(),
                sec.as_ptr().cast(),
                sec.len() as u64,
                dist,
            ) {
                return Err(corrupt("a sketch of a preagg cell"));
            }
            for d in 0..nd {
                let r = dist_ref(cd, sift_pg_base::guard::opt_slice_mut(grp_ptr, size), d);
                if r.len == 0 {
                    continue;
                }
                let (off, rlen) = (u64::from(r.off), u64::from(r.len));
                if hdr.dist_off == 0 || !sec_within(hdr.dist_off, off, rlen, sec.len() as u64) {
                    return Err(corrupt("a set of distinct values"));
                }
                r.off = dist.len as u32;
                let start = (hdr.dist_off + off) as usize;
                let _ = part_buf_append(dist, &sec[start..(start + rlen as usize)]);
            }
        }
        Ok(cells.len + dist.len - before)
    }
}
struct CubeCommit {
    k: usize,
    to: u32,
    at: u64,
    grown: u64,
    bytes: u64,
    ncells_after: u64,
    extra_flags: u8,
    fits: bool,
}
fn commit_granule_cube(bld: &mut CPreaggBuild, c: CubeCommit) -> bool {
    let cd = &bld.plan.cube[c.k];
    let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
    let exempt = ((bld.plan.exempt >> c.k) & 1) != 0;
    // SAFETY: `bld.budget` is valid and `bld.first[c.k]` has an entry at `c.to + 1`.
    unsafe {
        let ok = c.fits
            && sift_preagg_build_fits(bld, bld.ng, &bld.dist, c.k as i32, c.grown, c.ncells_after)
            && (*bld.budget).fits(exempt, elements, c.bytes);
        if ok {
            (*bld.budget).spend(exempt, elements, c.bytes);
            bld.ncells[c.k] = c.ncells_after as u32;
            bld.cube_flags[c.k] |= c.extra_flags & SIFT_PCUBE_NULL_GROUPS;
        } else {
            bld.cells[c.k].len = c.at;
        }
        bld.first[c.k].add((c.to + 1) as usize).write(bld.ncells[c.k]);
        ok
    }
}
/// Copies the cells of granule `from` of a summary to granule `to` of a build. Returns `false` if a cube was left out.
pub fn sift_preagg_v2_copy_granule(
    bld: &mut CPreaggBuild,
    source: &CPreaggPart,
    section: &[u8],
    from: u32,
    to: u32,
    granule: &CGranuleDesc,
    mut map_key: Option<&mut MapKey<'_>>,
) -> Result<bool, SiftError> {
    // SAFETY: the caller upholds the same contract. The directory of a build has an entry behind each of its granules.
    unsafe {
        build_seal_impl(bld, to)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(bld.cx);
        (*bld.budget).add_granule(u64::from(granule.data_len), u32::from(granule.nrows), bld.plan.ncols);
        let cubes = &source.cube[..bld.plan.ncubes.max(0) as usize];
        let mut complete = true;
        for (k, cd) in cubes.iter().enumerate() {
            let (at, dat, csize) = (bld.cells[k].len, bld.dist.len, cd.cell_size() as u64);
            bld.first[k].add(to as usize).write(bld.ncells[k]);
            let bytes = copy_cells_impl(section, source.wire_layout, cubes, k, from, &mut bld.cells[k], &mut bld.dist)?;
            let grown = bld.cells[k].len - at;
            let ncells = u64::from(bld.ncells[k]) + grown / csize;
            let mut fits = true;
            if let Some(map_key) = map_key.as_deref_mut() {
                let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
                let exempt = ((bld.plan.exempt >> k) & 1) != 0;
                if sift_preagg_build_fits(&*bld, bld.ng, &bld.dist, k as i32, grown, ncells)
                    && (*bld.budget).fits(exempt, elements, bytes)
                {
                    fits = map_keys(
                        cd,
                        sift_pg_base::guard::opt_slice_mut(bld.cells[k].data.add(at as usize), grown as usize),
                        map_key,
                    )?;
                } else {
                    fits = false;
                }
            }
            let ok = commit_granule_cube(
                bld,
                CubeCommit { k, to, at, grown, bytes, ncells_after: ncells, extra_flags: cd.flags, fits },
            );
            if !ok {
                bld.dist.len = dat;
            }
            complete &= ok;
        }
        Ok(complete)
    }
}

/// Maps the keys in a span of cells that are codes. Returns `false` if one cannot be.
fn map_keys(cd: &SiftPreaggCubeDesc, cells: &mut [u8], map_key: &mut MapKey<'_>) -> Result<bool, SiftError> {
    let is_code = |d: usize| cd.dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE || cd.dim_kind[d] == SIFT_PDIM_DICT32;
    for cell in cells.chunks_exact_mut(cd.cell_size()) {
        // SAFETY: a whole cell is at each step of the span.
        let group = unsafe { &mut *cell.as_mut_ptr().cast::<SiftPreaggGroupHdr>() };
        for d in (0..usize::from(cd.ndims)).filter(|&d| is_code(d)) {
            if group.dim_null_mask & (1 << d) != 0 {
                continue;
            }
            let Some(key) = map_key(c_int::from(cd.dim_leaf[d]), group.keys[d])? else {
                return Ok(false);
            };
            group.keys[d] = key;
        }
    }
    Ok(true)
}

pub(crate) fn sift_rs_preagg_v2_put_granule_cells(
    bld: &mut CPreaggBuild,
    cube: c_int,
    to: u32,
    cells: &[u8],
    extra_flags: u8,
    gd: &CGranuleDesc,
) -> Result<bool, SiftError> {
    unsafe {
        let k = cube as usize;
        let csize = bld.plan.cube[k].cell_size() as u64;
        let bytes = cells.len() as u64;
        let ncells = u64::from(bld.ncells[k]) + bytes / csize;
        build_seal_impl(bld, to)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(bld.cx);
        let at = bld.cells[k].len;
        if cube == 0 {
            (*bld.budget).add_granule(u64::from(gd.data_len), u32::from(gd.nrows), bld.plan.ncols);
        }
        bld.first[k].add(to as usize).write(bld.ncells[k]);
        if bytes > 0 {
            let _ = part_buf_append(&mut bld.cells[k], cells);
        }
        Ok(commit_granule_cube(
            bld,
            CubeCommit { k, to, at, grown: bytes, bytes, ncells_after: ncells, extra_flags, fits: true },
        ))
    }
}
pub fn sift_rs_preagg_v2_join<'a>(
    rel: &HostRel,
    parts: &[OpenPart<'_>],
    dir: &mut [CGranuleDesc],
    decl: Option<&crate::host::SiftPreaggDecl>,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, u8>>, SiftError> {
    unsafe {
        if parts.is_empty() {
            return Ok(None);
        }
        let ng = dir.len() as u32;
        let mut len = 0;
        let mut h0 = SiftPreaggSecHdr::default();
        let zero_cd: SiftPreaggCubeDesc = FromZeros::new_zeroed();
        let mut cube = [zero_cd; SIFT_PREAGG_MAX_CUBES];
        let mut sketches = [[SiftPreaggSketchSpec::default(); SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES];
        let mut cells = [SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 }; SIFT_PREAGG_MAX_CUBES];
        let mut dist = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        let mut first: [*mut u32; SIFT_PREAGG_MAX_CUBES] = [ptr::null_mut(); SIFT_PREAGG_MAX_CUBES];
        let (mut goff, mut flags) = (0u32, 0u32);
        let mut budget = CPreaggBudget::capped(0);
        let mut out_ptr: *mut c_void = ptr::null_mut();
        let res: Result<(), SiftError> = (|| {
            for (i, &part) in parts.iter().enumerate() {
                let p = part.raw().as_ptr();
                let section =
                    crate::storage::part::base::api::sift_r3_part_read_section(PartReader { rel, part }, SEC_PREAGG)?
                        .filter(|sec| sec.len() >= size_of::<SiftPreaggSecHdr>())
                        .ok_or_else(|| corrupt("its size"))?;
                let sec_s = &*section;
                let slen = sec_s.len() as u64;
                let layout = wire_layout_buf(sec_s);
                let hdr: SiftPreaggSecHdr = ptr::read_unaligned(sec_s.as_ptr().cast());
                let step = (|| -> Result<bool, SiftError> {
                    check_places_impl(&hdr, layout, slen)?;
                    let cd_size = layout_cube_desc_size(layout) as usize;
                    let nc = usize::from(hdr.ncubes);
                    let mut cd = [zero_cd; SIFT_PREAGG_MAX_CUBES];
                    for (k, slot) in cd.iter_mut().enumerate().take(nc) {
                        let coff = (hdr.cubes_off as usize) + k * cd_size;
                        *slot = unpack_cube_desc(layout, &sec_s[coff..(coff + cd_size)]);
                    }
                    check_cubes_impl(&*p, SEC_PREAGG, &hdr, layout, &cd[..nc], slen, 0)?;
                    if i == 0 {
                        h0 = hdr;
                        cube[..nc].copy_from_slice(&cd[..nc]);
                        for slot in first.iter_mut().take(nc) {
                            *slot = pg_alloc_cur(((ng as usize) + 1) * size_of::<u32>(), true)?.cast::<u32>();
                        }
                    } else if hdr.ncubes != h0.ncubes {
                        return Ok(false);
                    }
                    flags |= hdr.flags;
                    for k in 0..usize::from(h0.ncubes) {
                        let gdo = cd[k].gran_dir_off as usize;
                        let pf_len = (hdr.ngranules as usize) + 1;
                        let pf_end = gdo.saturating_add(pf_len.saturating_mul(4)).min(sec_s.len());
                        let pf: Vec<u32> = sec_s[gdo.min(pf_end)..pf_end]
                            .chunks_exact(4)
                            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                            .collect();
                        let sk_n = usize::from(cd[k].nsketches);
                        let sk_bytes = sk_n * size_of::<SiftPreaggSketchSpec>();
                        let sk_off = (cd[k].cells_off as usize) - sk_bytes;
                        let mut cur_sk = [SiftPreaggSketchSpec::default(); SIFT_PREAGG_MAX_SKETCHES];
                        for (j, slot) in cur_sk.iter_mut().enumerate().take(sk_n) {
                            *slot = ptr::read_unaligned(sec_s.as_ptr().add(sk_off + j * 8).cast());
                        }
                        check_sketches_impl(&*p, &cd[k], &cur_sk[..sk_n])?;
                        if i == 0 {
                            sketches[k][..sk_n].copy_from_slice(&cur_sk[..sk_n]);
                        }
                        if !(crate::host::bindings().preagg.sift_preagg_same_cube)(&cd[k], &cube[k])
                            || sketches[k][..sk_n] != cur_sk[..sk_n]
                        {
                            return Ok(false);
                        }
                        check_granule_dir_impl(&cd[k], layout, &pf, hdr.ngranules, slen)?;
                        cube[k].flags |= cd[k].flags;
                    }
                    for g in 0..hdr.ngranules {
                        let gd_ref = &mut dir[(goff + g) as usize];
                        budget.data += u64::from(gd_ref.data_len);
                        for k in 0..usize::from(h0.ncubes) {
                            let gdo = cd[k].gran_dir_off as usize;
                            let (p0, p1) = {
                                let pfp = sec_s.as_ptr().add(gdo).cast::<u32>();
                                (
                                    ptr::read_unaligned(pfp.add(g as usize)),
                                    ptr::read_unaligned(pfp.add((g + 1) as usize)),
                                )
                            };
                            let elements = (cd[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
                            let exempt = (crate::host::bindings().preagg.sift_preagg_cube_declared)(
                                decl.map_or(ptr::null(), ptr::from_ref),
                                &cd[k],
                            );
                            let csize = cd[k].cell_size() as u64;
                            let at = cells[k].len;
                            let dat = dist.len;
                            first[k].add((goff + g) as usize).write((at / csize) as u32);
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
                            let fits = (crate::host::bindings().preagg.sift_preagg_v2_cells_fit)(
                                c_int::from(h0.ncubes),
                                cube.as_ptr(),
                                ng,
                                cells.as_ptr(),
                                &dist,
                                cells[k].len / csize,
                            ) && (i == 0 || budget.fits(exempt, elements, bytes));
                            if !fits {
                                cells[k].len = at;
                                dist.len = dat;
                                gd_ref.flags |= SIFT_GDESC_PREAGG_SKIP;
                            } else {
                                budget.spend(exempt, elements, bytes);
                            }
                        }
                    }
                    goff += hdr.ngranules;
                    Ok(true)
                })();
                if !step? {
                    return Ok(());
                }
            }
            for k in 0..usize::from(h0.ncubes) {
                let csize = cube[k].cell_size() as u64;
                first[k].add(ng as usize).write((cells[k].len / csize) as u32);
            }
            out_ptr = (crate::host::bindings().preagg.sift_preagg_v2_assemble)(
                c_int::from(h0.ncubes),
                cube.as_ptr(),
                sketches.as_ptr(),
                ng,
                flags,
                first.as_ptr(),
                cells.as_ptr(),
                &dist,
                &mut len,
            );
            Ok(())
        })();
        for k in 0..usize::from(h0.ncubes) {
            part_buf_free(&mut cells[k]);
            if !first[k].is_null() {
                sift_host_free(first[k]);
            }
        }
        part_buf_free(&mut dist);
        res?;
        Ok(sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(out_ptr.cast(), len as usize)))
    }
}
