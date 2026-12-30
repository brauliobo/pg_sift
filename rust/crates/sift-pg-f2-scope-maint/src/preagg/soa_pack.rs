use super::soa_read::host_alloc_copy;
use super::{
    F2C_PV_ELIDE, F2C_PV_ELIDE_CHILDREN, F2C_PV_ELIDE_GRANULE, F2C_PV_ELIDE_GROUP_END,
    F2C_PV_ELIDE_SAME_REFS, F2C_PV_SOA_BINS_PICK, F2C_PV_SOA_BINS_TRACK, F2C_PV_SOA_PACK_BINS,
    F2C_PV_SOA_PACK_FACT, F2C_PV_SOA_PUT_MEAS_HEAD, f2c_phase_visit, format_24_ext_write_allowed,
};
use crate::host::{
    SiftPreaggRollupElideArgs, host_alloc_bytes, host_free_ptr, part_buf_append, part_buf_free,
    read_u64_le, sift_preagg_rollup_elidable, sift_preagg_rollup_elide,
};
use crate::shared::{SiftPartBuf, SiftPreaggCubeDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::compact::pack_granule;
use sift_f2_preagg::soa::pack::{
    SIFT_PAG_SOA_MIN_CELLS, SIFT_SOA_SLICE_SEEK_BLOCKS, soa_gran_pack,
};
use sift_f2_preagg::wire::{
    PreaggCell, SIFT_PAG_HAS_DIM_NULLS, SIFT_PAG_HAS_DIM_NULLS_ANY, SIFT_PAG_HAS_DIM_NULLS_ZERO,
    SIFT_PAG_HAS_PACKED_DIST, SIFT_PAG_NULLS_HAS_ZERO, SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PREAGG_MAGIC,
    SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES, SIFT_PREAGG_PACKED_VERSION,
    SIFT_PREAGG_SEEK_VERSION, SIFT_PREAGG_SKETCH_VERSION, SIFT_PREAGG_SOA_VERSION,
    SIFT_PREAGG_VERSION, WireLayout,
};
const F2C_PV_NULLS_ASSEMBLE: c_int = 50;
const F2C_PV_NULLS_CUBE: c_int = 51;
const F2C_PV_NULLS_ADD: c_int = 52;
pub use sift_pg_f2_storage::host::SiftPreaggGranNulls;
const _: () = assert!(size_of::<SiftPreaggGranNulls>() == 8);
pub use crate::f2::preagg::common::SiftPreaggSketchSpec;
const _: () = assert!(size_of::<SiftPreaggSketchSpec>() == 8);
pub use sift_pg_f2_storage::host::SiftPreaggSecHdr;
const _: () = assert!(size_of::<SiftPreaggSecHdr>() == 32);
use crate::host::{maxalign as align8, pad8 as pad8_vec};
unsafe fn decode_c_aos_cells_into(
    c_cd: &SiftPreaggCubeDesc,
    cells: *const u8,
    ncells: usize,
    out: &mut Vec<PreaggCell>,
) -> bool {
    out.clear();
    if ncells == 0 {
        return true;
    }
    if cells.is_null() {
        return false;
    }
    let csize = c_cd.cell_size();
    let Some(total) = ncells.checked_mul(csize) else {
        return false;
    };
    let bytes = unsafe { sift_pg_base::guard::opt_slice(cells, total) };
    if out.capacity() < ncells {
        out.reserve(ncells - out.capacity());
    }
    for i in 0..ncells {
        let Ok(cell) = PreaggCell::decode_aos(
            c_cd,
            WireLayout::Compact,
            &bytes[i * csize..(i + 1) * csize],
        ) else {
            return false;
        };
        out.push(cell);
    }
    true
}
pub unsafe fn sift_preagg_soa_should_use(ncubes: c_int, ng: u32, first: *const *mut u32) -> bool {
    unsafe {
        if ncubes <= 0 || ng == 0 || first.is_null() {
            return false;
        }
        let nc = ncubes as usize;
        let ng_u = ng as usize;
        let ptrs = sift_pg_base::guard::opt_slice(first, nc);
        for &fp in ptrs {
            if fp.is_null() {
                continue;
            }
            let offs = sift_pg_base::guard::opt_slice(fp, ng_u + 1);
            for g in 0..ng_u {
                if offs[g + 1].saturating_sub(offs[g]) as usize >= SIFT_PAG_SOA_MIN_CELLS {
                    return true;
                }
            }
        }
        false
    }
}
unsafe fn soa_gran_pack_with_scratch(
    c_cd: &SiftPreaggCubeDesc,
    cells: *const u8,
    ncells: usize,
    out: *mut SiftPartBuf,
    parsed: &mut Vec<PreaggCell>,
    buf: &mut Vec<u8>,
) {
    unsafe {
        if ncells == 0 || !decode_c_aos_cells_into(c_cd, cells, ncells, parsed) {
            return;
        }
        buf.clear();
        soa_gran_pack(c_cd, parsed, format_24_ext_write_allowed(), buf);
        if !buf.is_empty() {
            if buf[0] != 0 {
                if c_cd.nmeasures > 0 {
                    f2c_phase_visit(F2C_PV_SOA_PUT_MEAS_HEAD);
                }
                if c_cd.bin_meas != 0 {
                    f2c_phase_visit(F2C_PV_SOA_PACK_BINS);
                    f2c_phase_visit(F2C_PV_SOA_BINS_TRACK);
                    f2c_phase_visit(F2C_PV_SOA_BINS_PICK);
                }
                if (c_cd.flags & sift_f2_preagg::wire::SIFT_PCUBE_PER_FACT) != 0 {
                    f2c_phase_visit(F2C_PV_SOA_PACK_FACT);
                }
            }
            let _ = part_buf_append(&mut *out, buf);
        }
    }
}
pub unsafe extern "C" fn sift_preagg_soa_gran_pack(
    cd: *const SiftPreaggCubeDesc,
    cells: *const c_void,
    ncells: u32,
    out: *mut SiftPartBuf,
) {
    if cd.is_null() || out.is_null() || ncells == 0 {
        return;
    }
    let c_cd = unsafe { &*cd };
    let mut parsed = Vec::new();
    let mut buf = Vec::new();
    unsafe {
        soa_gran_pack_with_scratch(
            c_cd,
            cells.cast::<u8>(),
            ncells as usize,
            out,
            &mut parsed,
            &mut buf,
        );
    }
}
pub(crate) unsafe fn sift_preagg_soa_cube_pack(
    cd: &SiftPreaggCubeDesc,
    ng: u32,
    first: *const u32,
    cells: *const SiftPartBuf,
    wdir: *mut u32,
    packed: *mut SiftPartBuf,
) {
    unsafe {
        if first.is_null() || cells.is_null() || wdir.is_null() || packed.is_null() {
            return;
        }
        let c_cd = cd;
        let csize = c_cd.cell_size();
        let ng_u = ng as usize;
        let (first_s, wdir_s, cells_ref, packed_ref) = (
            sift_pg_base::guard::opt_slice(first, ng_u + 1),
            sift_pg_base::guard::opt_slice_mut(wdir, ng_u + 1),
            &*cells,
            &mut *packed,
        );
        let mut parsed = Vec::new();
        let mut buf = Vec::new();
        for g in 0..ng_u {
            wdir_s[g] = packed_ref.len as u32;
            let start = first_s[g] as usize;
            let n = first_s[g + 1].saturating_sub(first_s[g]) as usize;
            if n > 0 && !cells_ref.data.is_null() {
                let ptr = cells_ref.data.add(start * csize);
                soa_gran_pack_with_scratch(c_cd, ptr, n, packed, &mut parsed, &mut buf);
            }
        }
        wdir_s[ng_u] = packed_ref.len as u32;
    }
}
pub(crate) fn sift_preagg_gran_nulls_add(g: &mut SiftPreaggGranNulls, mask: u16) {
    f2c_phase_visit(F2C_PV_NULLS_ADD);
    g.pat[1] |= mask;
    if mask == 0 {
        g.n |= SIFT_PAG_NULLS_HAS_ZERO;
        g.pat[0] = 0;
        return;
    }
    if (g.n & SIFT_PAG_NULLS_HAS_ZERO) != 0 {
        return;
    }
    if (g.n & !SIFT_PAG_NULLS_HAS_ZERO) == 0 {
        g.pat[0] = mask;
        g.n = 1;
    } else {
        g.pat[0] &= mask;
    }
}
unsafe fn cube_nulls_into(
    cd: &SiftPreaggCubeDesc,
    ng: usize,
    first: &[u32],
    cells_ptr: *const u8,
    out: &mut [SiftPreaggGranNulls],
) {
    f2c_phase_visit(F2C_PV_NULLS_CUBE);
    let csize = cd.cell_size();
    if cells_ptr.is_null() || csize < 16 {
        return;
    }
    for g in 0..ng {
        let lo = first[g] as usize;
        let hi = first[g + 1] as usize;
        for c in lo..hi {
            let cell = unsafe { sift_pg_base::guard::opt_slice(cells_ptr.add(c * csize), 16) };
            let row_count = read_u64_le(cell, 0);
            if row_count != 0 {
                let mask = u16::from_le_bytes([cell[8], cell[9]]);
                sift_preagg_gran_nulls_add(&mut out[g], mask);
            }
        }
    }
}
pub unsafe fn sift_preagg_cube_nulls(
    cd: *const SiftPreaggCubeDesc,
    cells: *const c_char,
    n: u32,
    out: *mut SiftPreaggGranNulls,
) {
    unsafe {
        if cd.is_null() || out.is_null() || n == 0 {
            return;
        }
        let (c_cd, out_s) = (&*cd, sift_pg_base::guard::opt_slice_mut(out, 1));
        let first = [0u32, n];
        cube_nulls_into(c_cd, 1, &first, cells.cast::<u8>(), out_s);
    }
}
fn compact_cube_pack(
    c_cd: &SiftPreaggCubeDesc,
    ng: usize,
    first: &[u32],
    cells: &SiftPartBuf,
    wdir: &mut [u32],
    packed: &mut SiftPartBuf,
) {
    unsafe {
        let csize = c_cd.cell_size();
        let mut parsed = Vec::new();
        let mut tmp = Vec::new();
        for g in 0..ng {
            wdir[g] = packed.len as u32;
            let start = first[g] as usize;
            let n = first[g + 1].saturating_sub(first[g]) as usize;
            if n > 0 && !cells.data.is_null() {
                let ptr = cells.data.add(start * csize);
                if decode_c_aos_cells_into(c_cd, ptr, n, &mut parsed) {
                    tmp.clear();
                    pack_granule(c_cd, &parsed, &mut tmp);
                    if !tmp.is_empty() {
                        let _ = part_buf_append(packed, &tmp);
                    }
                }
            }
        }
        wdir[ng] = packed.len as u32;
    }
}
#[derive(Debug)]
pub struct SiftPreaggV2AssemblePackedArgs {
    pub ncubes: c_int,
    pub cube: *const SiftPreaggCubeDesc,
    pub sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    pub ng: u32,
    pub flags: u32,
    pub use_soa: bool,
    pub wdir: *const *mut u32,
    pub packed: *mut SiftPartBuf,
    pub nulls: *mut SiftPreaggGranNulls,
    pub dist: *const SiftPartBuf,
    pub len: *mut u64,
}
unsafe fn assemble_cube_count(ncubes: c_int, len: *mut u64) -> Option<usize> {
    let nc = ncubes.max(0) as usize;
    if nc > SIFT_PREAGG_MAX_CUBES {
        if let Some(l) = unsafe { len.as_mut() } {
            *l = 0;
        }
        return None;
    }
    f2c_phase_visit(F2C_PV_NULLS_ASSEMBLE);
    Some(nc)
}
pub unsafe fn sift_preagg_v2_assemble_packed(
    SiftPreaggV2AssemblePackedArgs {
        ncubes,
        cube,
        sketches,
        ng,
        flags,
        use_soa,
        wdir,
        packed,
        nulls,
        dist,
        len,
    }: SiftPreaggV2AssemblePackedArgs,
) -> *mut c_void {
    unsafe {
        let Some(nc) = assemble_cube_count(ncubes, len) else {
            return ptr::null_mut();
        };
        let ng_u = ng as usize;
        let mut hdr = SiftPreaggSecHdr {
            magic: SIFT_PREAGG_MAGIC,
            version: SIFT_PREAGG_VERSION,
            ncubes: nc as u16,
            ngranules: ng,
            flags: flags
                | SIFT_PAG_HAS_DIM_NULLS
                | SIFT_PAG_HAS_DIM_NULLS_ZERO
                | SIFT_PAG_HAS_DIM_NULLS_ANY,
            cubes_off: size_of::<SiftPreaggSecHdr>() as u64,
            dist_off: 0,
        };
        let mut cd = [SiftPreaggCubeDesc::default(); SIFT_PREAGG_MAX_CUBES];
        let cube_s = crate::guard::opt_slice(cube, nc);
        let packed_s = crate::guard::opt_slice_mut(packed, nc);
        let wdir_s = crate::guard::opt_slice(wdir, nc);
        let dist_ref = &*dist;
        let nulls_count = nc.saturating_mul(ng_u);
        let mut at = size_of::<SiftPreaggSecHdr>()
            + nc * size_of::<SiftPreaggCubeDesc>()
            + nulls_count * size_of::<SiftPreaggGranNulls>();
        for k in 0..nc {
            cd[k] = cube_s[k];
            cd[k].gran_dir_off = at as u32;
            at += align8((ng_u + 1) * size_of::<u32>());
            if cd[k].nsketches != 0 {
                hdr.version = SIFT_PREAGG_SKETCH_VERSION;
            }
            at += usize::from(cd[k].nsketches) * size_of::<SiftPreaggSketchSpec>();
            cd[k].cells_off = at as u64;
            at += align8(packed_s[k].len as usize);
        }
        if (flags & SIFT_PAG_HAS_PACKED_DIST) != 0 {
            hdr.version = SIFT_PREAGG_PACKED_VERSION;
        }
        if use_soa {
            let mut has_seek = false;
            'seek_scan: for k in 0..nc {
                if wdir_s[k].is_null() || packed_s[k].data.is_null() {
                    continue;
                }
                let wd = sift_pg_base::guard::opt_slice(wdir_s[k], ng_u + 1);
                let pdata =
                    sift_pg_base::guard::opt_slice(packed_s[k].data, packed_s[k].len as usize);
                for g in 0..ng_u {
                    let s0 = wd[g] as usize;
                    let s1 = wd[g + 1] as usize;
                    if s0 < s1 && s0 < pdata.len() && pdata[s0] == SIFT_SOA_SLICE_SEEK_BLOCKS {
                        has_seek = true;
                        break 'seek_scan;
                    }
                }
            }
            hdr.version = if has_seek {
                SIFT_PREAGG_SEEK_VERSION
            } else {
                SIFT_PREAGG_SOA_VERSION
            };
        }
        hdr.dist_off = if dist_ref.len > 0 { at as u64 } else { 0 };
        let total_cap = at + (dist_ref.len as usize);
        let mut out = Vec::with_capacity(total_cap);
        let hdr_bytes = {
            sift_pg_base::guard::opt_slice(
                (&raw const hdr).cast::<u8>(),
                size_of::<SiftPreaggSecHdr>(),
            )
        };
        out.extend_from_slice(hdr_bytes);
        if nc > 0 {
            let cd_bytes = {
                sift_pg_base::guard::opt_slice(
                    cd.as_ptr().cast::<u8>(),
                    nc * size_of::<SiftPreaggCubeDesc>(),
                )
            };
            out.extend_from_slice(cd_bytes);
        }
        if nulls_count > 0 && !nulls.is_null() {
            let nbytes = {
                sift_pg_base::guard::opt_slice(
                    nulls.cast::<u8>(),
                    nulls_count * size_of::<SiftPreaggGranNulls>(),
                )
            };
            out.extend_from_slice(nbytes);
        }
        host_free_ptr(nulls);
        for k in 0..nc {
            if !wdir_s[k].is_null() {
                let wbytes = {
                    sift_pg_base::guard::opt_slice(
                        wdir_s[k].cast::<u8>(),
                        (ng_u + 1) * size_of::<u32>(),
                    )
                };
                out.extend_from_slice(wbytes);
            }
            pad8_vec(&mut out);
            if cd[k].nsketches != 0 && !sketches.is_null() {
                let ns = usize::from(cd[k].nsketches);
                let sk_ptr = (*sketches.add(k)).as_ptr();
                let sk_bytes = {
                    sift_pg_base::guard::opt_slice(
                        sk_ptr.cast::<u8>(),
                        ns * size_of::<SiftPreaggSketchSpec>(),
                    )
                };
                out.extend_from_slice(sk_bytes);
            }
            if packed_s[k].len > 0 && !packed_s[k].data.is_null() {
                let pbytes =
                    sift_pg_base::guard::opt_slice(packed_s[k].data, packed_s[k].len as usize);
                out.extend_from_slice(pbytes);
            }
            pad8_vec(&mut out);

            part_buf_free(&mut packed_s[k]);
            host_free_ptr(wdir_s[k].cast::<u8>());
        }
        debug_assert_eq!(out.len(), at);
        if dist_ref.len > 0 && !dist_ref.data.is_null() {
            let dbytes = sift_pg_base::guard::opt_slice(dist_ref.data, dist_ref.len as usize);
            out.extend_from_slice(dbytes);
        }
        let dst = host_alloc_copy(&out);
        if !len.is_null() {
            *len = out.len() as u64
        }
        dst.cast()
    }
}
pub unsafe extern "C" fn sift_preagg_v2_assemble(
    ncubes: c_int,
    cube: *const SiftPreaggCubeDesc,
    sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ng: u32,
    flags: u32,
    first: *const *mut u32,
    cells: *const SiftPartBuf,
    dist: *const SiftPartBuf,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        let Some(nc) = assemble_cube_count(ncubes, len) else {
            return ptr::null_mut();
        };
        let ng_u = ng as usize;
        let use_soa = sift_preagg_soa_should_use(ncubes, ng, first);
        let nulls_bytes = nc
            .saturating_mul(ng_u)
            .saturating_mul(size_of::<SiftPreaggGranNulls>());
        let nulls = host_alloc_bytes(nulls_bytes, true).cast::<SiftPreaggGranNulls>();
        let mut packed = [SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        }; SIFT_PREAGG_MAX_CUBES];
        let mut wdir: [*mut u32; SIFT_PREAGG_MAX_CUBES] = [ptr::null_mut(); SIFT_PREAGG_MAX_CUBES];
        let mut cd = [SiftPreaggCubeDesc::default(); SIFT_PREAGG_MAX_CUBES];
        let cube_s = if nc == 0 {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(cube, nc)
        };
        let first_s = if nc == 0 {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(first, nc)
        };
        let cells_s = if nc == 0 {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(cells, nc)
        };
        let mut elided_first = vec![0u32; ng_u + 1];
        for k in 0..nc {
            let mut elided_cells = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let elided = if k > 0 {
                let sketches_ok = cube_s[k].nsketches == 0
                    || (!sketches.is_null() && {
                        let ns = usize::from(cube_s[k].nsketches);
                        let s0 = {
                            {
                                let ptr: *const SiftPreaggSketchSpec = sketches.cast();
                                sift_pg_base::guard::opt_slice(ptr, ns)
                            }
                        };
                        let sk = {
                            {
                                let ptr: *const SiftPreaggSketchSpec = sketches.add(k).cast();
                                sift_pg_base::guard::opt_slice(ptr, ns)
                            }
                        };
                        s0 == sk
                    });
                let can_elide = sketches_ok && sift_preagg_rollup_elidable(&cube_s[0], &cube_s[k]);
                if can_elide {
                    f2c_phase_visit(F2C_PV_ELIDE);
                    if ng > 0 {
                        f2c_phase_visit(F2C_PV_ELIDE_GRANULE);
                        f2c_phase_visit(F2C_PV_ELIDE_CHILDREN);
                        f2c_phase_visit(F2C_PV_ELIDE_GROUP_END);
                        f2c_phase_visit(F2C_PV_ELIDE_SAME_REFS);
                    }
                }
                if can_elide {
                    sift_preagg_rollup_elide(SiftPreaggRollupElideArgs {
                        _full: &cube_s[0],
                        ffirst: first_s[0],
                        fcells: &cells_s[0],
                        cd: &cube_s[k],
                        first: first_s[k],
                        cells: &cells_s[k],
                        ng,
                        dist,
                        out: &mut elided_cells,
                        out_first: elided_first.as_mut_ptr(),
                    })
                } else {
                    false
                }
            } else {
                false
            };
            cd[k] = cube_s[k];
            if ng_u > 0 && !nulls.is_null() && !first_s[k].is_null() {
                let (fk, nk) = {
                    (
                        sift_pg_base::guard::opt_slice(first_s[k], ng_u + 1),
                        sift_pg_base::guard::opt_slice_mut(nulls.add(k * ng_u), ng_u),
                    )
                };
                cube_nulls_into(&cube_s[k], ng_u, fk, cells_s[k].data, nk)
            }
            cd[k].flags = (cd[k].flags & !SIFT_PCUBE_ROLLUP_ELIDED)
                | if elided { SIFT_PCUBE_ROLLUP_ELIDED } else { 0 };
            wdir[k] = (host_alloc_bytes((ng_u + 1) * size_of::<u32>(), false)).cast::<u32>();
            let kcells_ptr = if elided { &elided_cells } else { &cells_s[k] };
            let kfirst_ptr = if elided {
                elided_first.as_ptr()
            } else {
                first_s[k].cast_const()
            };
            if use_soa {
                sift_preagg_soa_cube_pack(
                    &cd[k],
                    ng,
                    kfirst_ptr,
                    kcells_ptr,
                    wdir[k],
                    &mut packed[k],
                );
            } else if !wdir[k].is_null() && !kfirst_ptr.is_null() {
                let (kf, wd) = {
                    (
                        sift_pg_base::guard::opt_slice(kfirst_ptr, ng_u + 1),
                        sift_pg_base::guard::opt_slice_mut(wdir[k], ng_u + 1),
                    )
                };
                compact_cube_pack(&cd[k], ng_u, kf, kcells_ptr, wd, &mut packed[k]);
            }
            if elided {
                part_buf_free(&mut elided_cells)
            }
        }

        sift_preagg_v2_assemble_packed(SiftPreaggV2AssemblePackedArgs {
            ncubes,
            cube: cd.as_ptr(),
            sketches,
            ng,
            flags,
            use_soa,
            wdir: wdir.as_ptr(),
            packed: packed.as_mut_ptr(),
            nulls,
            dist,
            len,
        })
    }
}
