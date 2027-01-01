use crate::c::sift_host_free;
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::abi::base::{CGranuleDesc, SEC_PREAGG};
use crate::f2::storage::abi::consts::SIFT_GDESC_PREAGG_SKIP;
use crate::f2::storage::abi::{OFF_PART_HDR_NGRANULES, SIFT_DERIVED_LEAF_BASE};
use crate::f2::storage::common::part_read_section;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::common::{part_buf_append, part_buf_free};
use crate::f2::storage::preagg::rollup::{SiftPreaggSecGranCellsArgs, sift_preagg_sec_gran_cells};
use crate::f2::storage::preagg::types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::f2::storage::preagg::v2_add::dist_ref_ptr;
use crate::f2::storage::preagg::v2_stage::{CPreaggBudget, CPreaggBuild, build_seal_impl, sift_preagg_build_fits};
use crate::f2::storage::preagg::v2_wire::{
    CPreaggPart, check_cubes_impl, check_granule_dir_impl, check_places_impl, check_sketches_impl, corrupt,
    layout_cube_desc_size, sec_within, unpack_cube_desc, wire_layout_buf,
};
use crate::host::{SiftPreaggSecHdr, SiftPreaggSketchSpec};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ops::Range;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PDIM_DICT32;
use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_NULL_GROUPS, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES,
};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
/// Gives a key that is a code in a dictionary of the source its code in the copy, or `None` if it cannot have one.
pub type MapKey<'a> = dyn FnMut(c_int, i64) -> Result<Option<i64>, SiftError> + 'a;
use self::part_read_section as sift_part_read_section;
use sift_pg_base::pg::pg_try_call;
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
                let r = &mut *dist_ref_ptr(cd, grp_ptr, d);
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
/// Copies the cells of granule `from` of a summary to granule `to` of a build. Returns `false` if a cube was left out.
///
/// # Safety
/// The build is live, and `section` is the one that `source` was opened from.
pub unsafe fn sift_preagg_v2_copy_granule(
    build: *mut CPreaggBuild,
    source: &CPreaggPart,
    section: *const c_char,
    from: u32,
    to: u32,
    granule: &CGranuleDesc,
    mut map_key: Option<&mut MapKey<'_>>,
) -> Result<bool, SiftError> {
    // SAFETY: the caller upholds the same contract. The directory of a build has an entry behind each of its granules.
    unsafe {
        let bld = &mut *build;
        build_seal_impl(bld, to)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(bld.cx);
        (*bld.budget).add_granule(u64::from(granule.data_len), u32::from(granule.nrows), bld.plan.ncols);
        let cubes = &source.cube[..bld.plan.ncubes.max(0) as usize];
        let section = sift_pg_base::guard::opt_slice(section.cast::<u8>(), source.sec_len as usize);
        let mut complete = true;
        for (k, cd) in cubes.iter().enumerate() {
            let (at, dat, csize) = (bld.cells[k].len, bld.dist.len, cd.cell_size() as u64);
            let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
            let exempt = ((bld.plan.exempt >> k) & 1) != 0;
            bld.first[k].add(to as usize).write(bld.ncells[k]);
            let bytes = copy_cells_impl(section, source.wire_layout, cubes, k, from, &mut bld.cells[k], &mut bld.dist)?;
            let ncells = u64::from(bld.ncells[k]) + (bld.cells[k].len - at) / csize;
            let grown = bld.cells[k].len - at;
            let mut fits = sift_preagg_build_fits(&*bld, bld.ng, &bld.dist, k as i32, grown, ncells)
                && (*bld.budget).fits(exempt, elements, bytes);
            if let Some(map_key) = map_key.as_deref_mut().filter(|_| fits) {
                fits = map_keys(cd, bld.cells[k].data, at..bld.cells[k].len, map_key)?;
            }
            if fits {
                (*bld.budget).spend(exempt, elements, bytes);
                bld.ncells[k] = ncells as u32;
                bld.cube_flags[k] |= cd.flags & SIFT_PCUBE_NULL_GROUPS;
            } else {
                bld.cells[k].len = at;
                bld.dist.len = dat;
            }
            bld.first[k].add((to + 1) as usize).write(bld.ncells[k]);
            complete &= fits;
        }
        Ok(complete)
    }
}

/// Maps the keys in a span of cells that are codes. Returns `false` if one cannot be.
unsafe fn map_keys(
    cd: &SiftPreaggCubeDesc,
    cells: *mut u8,
    span: Range<u64>,
    map_key: &mut MapKey<'_>,
) -> Result<bool, SiftError> {
    let is_code = |d: usize| cd.dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE || cd.dim_kind[d] == SIFT_PDIM_DICT32;
    for at in span.step_by(cd.cell_size()) {
        // SAFETY: a whole cell is at each step of the span.
        let group = unsafe { &mut *cells.add(at as usize).cast::<SiftPreaggGroupHdr>() };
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

pub(crate) unsafe fn sift_rs_preagg_v2_put_granule_cells(
    b: *mut CPreaggBuild,
    cube: c_int,
    to: u32,
    cells: *const c_void,
    ncells: u32,
    extra_flags: u8,
    gd: *const CGranuleDesc,
    out_fits: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let bld = &mut *b;
        let k = cube as usize;
        let cd = &bld.plan.cube[k];
        let csize = cd.cell_size() as u64;
        let bytes = u64::from(ncells) * csize;
        let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
        let exempt = ((bld.plan.exempt >> k) & 1) != 0;
        build_seal_impl(bld, to)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(bld.cx);
        let at = bld.cells[k].len;
        let gd_opt = gd.as_ref();
        if cube == 0
            && let Some(gdesc) = gd_opt
        {
            (*bld.budget).add_granule(u64::from(gdesc.data_len), u32::from(gdesc.nrows), bld.plan.ncols);
        }
        bld.first[k].add(to as usize).write(bld.ncells[k]);
        if bytes > 0 {
            let _ =
                part_buf_append(&mut bld.cells[k], sift_pg_base::guard::opt_slice(cells.cast::<u8>(), bytes as usize));
        }
        let fits =
            sift_preagg_build_fits(bld, bld.ng, &bld.dist, cube, bytes, u64::from(bld.ncells[k]) + u64::from(ncells))
                && (*bld.budget).fits(exempt, elements, bytes);
        if fits {
            (*bld.budget).spend(exempt, elements, bytes);
            bld.ncells[k] += ncells;
            bld.cube_flags[k] |= extra_flags & SIFT_PCUBE_NULL_GROUPS;
        } else {
            bld.cells[k].len = at;
        }
        bld.first[k].add((to + 1) as usize).write(bld.ncells[k]);
        {
            drop(_mcxt);
            out_fits.write(fits);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_v2_join(
    rel: &HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    n: c_int,
    dir: *mut CGranuleDesc,
    decl: *const c_void,
    len_out: *mut u64,
    out_sec: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        out_sec.write(ptr::null_mut());
        let nu = n.max(0) as usize;
        if nu == 0 {
            return Ok(());
        }
        let parts = sift_pg_base::guard::opt_slice(src, nu);
        let mut ng = 0u32;
        for &p in parts {
            let png = p.byte_add(OFF_PART_HDR_NGRANULES).cast::<u32>().read_unaligned();
            ng = ng.saturating_add(png);
        }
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
            for (i, &p) in parts.iter().enumerate() {
                let (sec_ptr, slen) = pg_try_call(|| {
                    let mut len = 0;
                    let data: *mut u8 = sift_part_read_section(rel, p, SEC_PREAGG, &mut len);
                    (data, len)
                })?;
                if sec_ptr.is_null() || slen < size_of::<SiftPreaggSecHdr>() as u64 {
                    sift_pg_base::guard::free_opt(sec_ptr);
                    return Err(corrupt("its size"));
                }
                let sec_s = sift_pg_base::guard::opt_slice(sec_ptr, slen as usize);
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
                    check_cubes_impl(p, SEC_PREAGG, &hdr, layout, &cd[..nc], slen, 0)?;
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
                        check_sketches_impl(p, &cd[k], &cur_sk[..sk_n])?;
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
                        let gd_ref = &mut *dir.add((goff + g) as usize);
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
                            let exempt =
                                (crate::host::bindings().preagg.sift_preagg_cube_declared)(decl.cast(), &cd[k]);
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
                sift_host_free(sec_ptr);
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
                len_out,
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
        out_sec.write(out_ptr);
        Ok(())
    }
}
