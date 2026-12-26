//! SQL test harnesses for `check` (`sift_test_check_flip`, `sift_test_check_legacy_delvec`,
//! `sift_test_check_rewrite`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggDistRef, SiftPreaggGroupHdr};
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2c_preagg_derived_ffi::preagg_distinct::sift_preagg_distinct_unpack;
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::sift_preagg_v2_assemble;
use crate::f2c_preagg_derived_ffi::preagg_v2_join::sift_preagg_copy_sketches;
use crate::f2d_storage_ffi::abi::{CPartBuf, SEC_PREAGG, pg_free};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPreaggSecHdr};
use crate::f2d_storage_ffi::hybrid_splice_ffi::{CSiftPreaggCubeDesc, CSiftPreaggSketchSpec};
use crate::f2d_storage_ffi::test_sql::common::{
    col_meta_read, part_open_desc_rs, part_read_sec_rs,
};
use crate::f2d_storage_ffi::test_sql::host::{F2tCall, check_st, err_msg, host_call};
use crate::r3_f2_fm_ffi::fsm_release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_track_part,
};

use crate::f2::storage::abi::consts::F2T_AM_PREAGG;
use crate::f2::storage::abi::consts::F2T_PREAGG_MAGIC;
const F2T_PREAGG_MAX_CUBES: usize = 16;
const F2T_PREAGG_MAX_SKETCHES: usize = 16;
const F2T_PREAGG_V2_MAX_DIMS: usize = 4;
const F2T_PREAGG_V2_MAX_MEAS: usize = 8;
const F2T_PREAGG_V2_MAX_DIST: usize = 4;
const F2T_PAG_HAS_DIM_NULLS: u32 = 1 << 4;
const F2T_PAG_DIST_PACKED_MAX: usize = 1024;
const F2T_PAG_DIST_LIST_MAX: usize = 64;
const F2T_PDIST_EMPTY: u8 = 0;
use crate::f2::storage::abi::consts::F2T_PDIST_I64_LIST;
use crate::f2::storage::abi::consts::F2T_PDIST_U32_LIST;
const F2T_PDIST_OVERFLOW: u8 = 4;
const F2T_PDIST_I64_DELTA: u8 = 5;
use crate::f2::storage::abi::consts::F2T_PDIST_I64_COUNTED;
use crate::f2::storage::abi::consts::F2T_PDIST_I64_DELTA_C;
use crate::f2::storage::abi::consts::F2T_PDIST_INLINE_I64;
use crate::f2::storage::abi::consts::F2T_PDIST_INLINE_U32;
const F2T_PDIST_MODE_MASK: u8 = 0x0F;
const F2T_PAG_NBINS: usize = 3;
const F2T_PCUBE_PER_FACT: u8 = 1 << 2;
const F2T_PCUBE_ELEM_ENUM: u8 = 1 << 4;
const F2T_BLCKSZ: u64 = 8192;

#[repr(C)]
#[derive(Copy, Clone)]
struct CPreaggCubeDescV2 {
    ndims: u8,
    nmeasures: u8,
    ndistinct: u8,
    flags: u8,
    gran_dir_off: u32,
    cells_off: u64,
    dim_leaf: [u16; F2T_PREAGG_V2_MAX_DIMS],
    dim_kind: [u8; F2T_PREAGG_V2_MAX_DIMS],
    meas_kind: [u8; F2T_PREAGG_V2_MAX_MEAS],
    meas_leaf: [u16; F2T_PREAGG_V2_MAX_MEAS],
    dist_leaf: [u16; F2T_PREAGG_V2_MAX_DIST],
    max_groups_per_gran: u32,
    bin_meas: u8,
    nsketches: u8,
    enum_leaf: u16,
    pad: [u8; 4],
    bin_cut: [f64; 2],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CPreaggGroupHdrV2 {
    row_count: u64,
    dim_null_mask: u8,
    flags: u8,
    pad: u16,
    pad2: u32,
    keys: [i64; F2T_PREAGG_V2_MAX_DIMS],
}

use super::check::*;

/* ---- check_rewrite ---- */

pub(super) fn pag_cell_ndist(c: &CSiftPreaggCubeDesc) -> usize {
    (c.ndistinct as usize)
        * if c.bin_meas != 0 {
            F2T_PAG_NBINS + 1
        } else {
            1
        }
}

pub(super) fn pag_cell_size(c: &CSiftPreaggCubeDesc) -> usize {
    let bins = if c.bin_meas != 0 { 48 } else { 0 };
    let fact = if (c.flags & F2T_PCUBE_PER_FACT) != 0 {
        let mut s = 16;
        if (c.flags & F2T_PCUBE_ELEM_ENUM) != 0 {
            s += 24;
        }
        s
    } else {
        0
    };
    size_of::<SiftPreaggGroupHdr>()
        + (c.nmeasures as usize) * 48
        + bins
        + fact
        + pag_cell_ndist(c) * size_of::<SiftPreaggDistRef>()
        + (c.nsketches as usize) * 8
}

pub(super) fn pag_dist_off(c: &CSiftPreaggCubeDesc, d: usize) -> usize {
    pag_cell_size(c) - (pag_cell_ndist(c) - d) * size_of::<SiftPreaggDistRef>()
}

fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

pub(super) fn pad8(buf: &mut Vec<u8>) {
    while buf.len() % 8 != 0 {
        buf.push(0);
    }
}

fn read_cube_descs(sec: &[u8], cubes_off: u64, ncubes: usize) -> Vec<CSiftPreaggCubeDesc> {
    let mut cds = Vec::with_capacity(ncubes);
    for k in 0..ncubes {
        let off = cubes_off as usize + k * size_of::<CSiftPreaggCubeDesc>();
        // SAFETY: `CSiftPreaggCubeDesc` is POD.
        cds.push(unsafe {
            ptr::read_unaligned(sec.as_ptr().add(off).cast::<CSiftPreaggCubeDesc>())
        });
    }
    cds
}

pub(super) fn preagg_cells_rewrite<F>(sec: &mut Vec<u8>, mut f: F) -> Result<String, SiftError>
where
    F: FnMut(&CSiftPreaggSecHdr, &CSiftPreaggCubeDesc, &mut [u8], &mut [u8]) -> Option<String>,
{
    // SAFETY: `sec` starts with `CSiftPreaggSecHdr`.
    let h = unsafe { ptr::read_unaligned(sec.as_ptr().cast::<CSiftPreaggSecHdr>()) };
    let ncubes = h.ncubes as usize;
    let ngran = h.ngranules as usize;
    let cds = read_cube_descs(sec, h.cubes_off, ncubes);
    let mut sketches =
        [[CSiftPreaggSketchSpec::default(); F2T_PREAGG_MAX_SKETCHES]; F2T_PREAGG_MAX_CUBES];
    let mut cells: Vec<CPartBuf> = vec![
        CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        F2T_PREAGG_MAX_CUBES
    ];
    let mut first_vecs: Vec<Vec<u32>> = vec![Vec::new(); F2T_PREAGG_MAX_CUBES];

    for k in 0..ncubes {
        let csize = pag_cell_size(&cds[k]);
        let ns = cds[k].nsketches as usize;
        if ns != 0 {
            let soff = cds[k].cells_off as usize - ns * size_of::<CSiftPreaggSketchSpec>();
            for i in 0..ns {
                // SAFETY: `CSiftPreaggSketchSpec` is POD.
                sketches[k][i] = unsafe {
                    ptr::read_unaligned(
                        sec.as_ptr()
                            .add(soff + i * size_of::<CSiftPreaggSketchSpec>())
                            .cast::<CSiftPreaggSketchSpec>(),
                    )
                };
            }
        }
        first_vecs[k] = vec![0u32; ngran + 1];
        for g in 0..ngran {
            let p0 = u32::from_ne_bytes(
                sec[cds[k].gran_dir_off as usize + g * 4
                    ..cds[k].gran_dir_off as usize + (g + 1) * 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            let p1 = u32::from_ne_bytes(
                sec[cds[k].gran_dir_off as usize + (g + 1) * 4
                    ..cds[k].gran_dir_off as usize + (g + 2) * 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            first_vecs[k][g] = (cells[k].len as usize / csize) as u32;
            if p0 < p1 {
                let mut uc = F2tCall::default();
                uc.p[0] = (&raw const cds[k]).cast_mut().cast();
                uc.p[1] = sec[cds[k].cells_off as usize + p0 as usize..]
                    .as_ptr()
                    .cast_mut()
                    .cast();
                uc.u[0] = u64::from(p1 - p0);
                uc.p[2] = (&raw mut cells[k]).cast();
                host_call(146, &mut uc)?;
                if !uc.b[0] {
                    return Err(err_msg("failed to unpack compact preagg granule"));
                }
            }
        }
        first_vecs[k][ngran] = (cells[k].len as usize / csize) as u32;
    }

    let mut what = None;
    'outer: for k in 0..ncubes {
        let csize = pag_cell_size(&cds[k]);
        for i in first_vecs[k][0]..first_vecs[k][1] {
            let off = (i as usize) * csize;
            // SAFETY: `cells[k].data` holds unpacked cells of size `csize`.
            let cell = unsafe { slice::from_raw_parts_mut(cells[k].data.add(off), csize) };
            if let Some(msg) = f(&h, &cds[k], cell, sec) {
                what = Some(msg);
                break 'outer;
            }
        }
    }
    let what =
        what.ok_or_else(|| err_msg("no cell of the pre-aggregates is of the kind the test needs"))?;

    let mut dist_bytes = if h.dist_off != 0 && (sec.len() as u64) > h.dist_off {
        sec[h.dist_off as usize..].to_vec()
    } else {
        Vec::new()
    };
    let dist_buf = CPartBuf {
        data: dist_bytes.as_mut_ptr(),
        len: dist_bytes.len() as u64,
        cap: dist_bytes.capacity() as u64,
    };
    let first_ptrs: Vec<*mut u32> = (0..F2T_PREAGG_MAX_CUBES)
        .map(|k| {
            if k < ncubes {
                first_vecs[k].as_mut_ptr()
            } else {
                ptr::null_mut()
            }
        })
        .collect();
    let mut nlen = 0u64;
    // SAFETY: `sift_preagg_v2_assemble` builds the repacked section buffer.
    let repacked = unsafe {
        sift_preagg_v2_assemble(
            ncubes as c_int,
            cds.as_ptr().cast(),
            sketches.as_ptr().cast(),
            h.ngranules,
            h.flags,
            first_ptrs.as_ptr(),
            cells.as_ptr().cast(),
            (&raw const dist_buf).cast(),
            &mut nlen,
        )
    };
    // SAFETY: copy assembled bytes into `sec` and free C buffers.
    unsafe {
        *sec = slice::from_raw_parts(repacked.cast::<u8>(), nlen as usize).to_vec();
        if !repacked.is_null() {
            pg_free(repacked);
        }
        for cb in &cells[..ncubes] {
            if !cb.data.is_null() {
                pg_free(cb.data.cast());
            }
        }
    }
    Ok(what)
}

fn repack_legacy_dist_ref(
    ref_: &mut SiftPreaggDistRef,
    sec: &[u8],
    dist_off: u64,
    ldist: &mut Vec<u8>,
) -> Result<(), SiftError> {
    let mode = ref_.mode & F2T_PDIST_MODE_MASK;
    if mode == F2T_PDIST_EMPTY || mode == F2T_PDIST_OVERFLOW {
        return Ok(());
    }
    if mode == F2T_PDIST_INLINE_I64 {
        let v = i64::from(ref_.off as i32);
        let m = ref_.count;
        ref_.off = ldist.len() as u32;
        ldist.extend_from_slice(&v.to_ne_bytes());
        ldist.push(m);
        ref_.len = 9;
        ref_.mode = F2T_PDIST_I64_LIST;
        ref_.count = 1;
        return Ok(());
    }
    if mode == F2T_PDIST_INLINE_U32 {
        let code = ref_.off;
        ref_.off = ldist.len() as u32;
        ldist.extend_from_slice(&code.to_ne_bytes());
        ref_.len = 4;
        ref_.mode = F2T_PDIST_U32_LIST;
        ref_.count = 0;
        return Ok(());
    }
    if mode == F2T_PDIST_I64_DELTA_C || mode == F2T_PDIST_I64_COUNTED {
        let mut vals = vec![0i64; F2T_PAG_DIST_PACKED_MAX];
        let mut mult = vec![0u32; F2T_PAG_DIST_PACKED_MAX];
        let src = &sec[dist_off as usize + ref_.off as usize..];
        // SAFETY: `sift_preagg_distinct_unpack` is pure Rust.
        let n = unsafe {
            sift_preagg_distinct_unpack(
                ref_,
                src.as_ptr(),
                vals.as_mut_ptr(),
                mult.as_mut_ptr(),
                F2T_PAG_DIST_PACKED_MAX as u32,
            )
        };
        if n == u32::MAX || (n as usize) > F2T_PAG_DIST_PACKED_MAX {
            return Err(err_msg("failed to unpack compact distinct set"));
        }
        let nu = n as usize;
        let mut mbuf = vec![0u8; (nu + 3) / 4];
        for i in 0..nu {
            mbuf[i >> 2] |= ((mult[i].min(3)) as u8) << ((i & 3) * 2);
        }
        ref_.off = ldist.len() as u32;
        if nu <= F2T_PAG_DIST_LIST_MAX {
            for &v in &vals[..nu] {
                ldist.extend_from_slice(&v.to_ne_bytes());
            }
            ldist.extend_from_slice(&mbuf);
            ref_.len = (ldist.len() - ref_.off as usize) as u16;
            ref_.mode = F2T_PDIST_I64_LIST;
            ref_.count = nu as u8;
        } else {
            ldist.extend_from_slice(&(nu as u16).to_ne_bytes());
            ldist.extend_from_slice(&vals[0].to_ne_bytes());
            for i in 1..nu {
                put_varint(ldist, (vals[i] as u64).wrapping_sub(vals[i - 1] as u64));
            }
            ldist.extend_from_slice(&mbuf);
            ref_.len = (ldist.len() - ref_.off as usize) as u16;
            ref_.mode = F2T_PDIST_I64_DELTA;
            ref_.count = 0;
        }
        return Ok(());
    }
    if ref_.len > 0 {
        let old_off = ref_.off as usize;
        let len = ref_.len as usize;
        ref_.off = ldist.len() as u32;
        ldist.extend_from_slice(
            &sec[dist_off as usize + old_off..dist_off as usize + old_off + len],
        );
    }
    Ok(())
}

pub(super) fn preagg_repack_legacy(sec: &[u8]) -> Result<(Vec<u8>, u16, u16), SiftError> {
    if sec.len() < size_of::<CSiftPreaggSecHdr>() {
        return Err(err_msg("preagg section shorter than header"));
    }
    // SAFETY: `CSiftPreaggSecHdr` is POD.
    let mut hdr = unsafe { ptr::read_unaligned(sec.as_ptr().cast::<CSiftPreaggSecHdr>()) };
    if hdr.magic != F2T_PREAGG_MAGIC || !(5..=7).contains(&hdr.version) {
        return Err(err_msg(format!(
            "expected compact PAG2 section (v5..v7), got version {}",
            hdr.version
        )));
    }
    let old_ver = hdr.version;
    let new_ver = hdr.version - 3;
    let ncubes = hdr.ncubes as usize;
    let ngran = hdr.ngranules as usize;
    let cds = read_cube_descs(sec, hdr.cubes_off, ncubes);
    let mut v2cd: Vec<CPreaggCubeDescV2> = vec![unsafe { zeroed() }; ncubes];
    let mut cells: Vec<CPartBuf> = vec![
        CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        ncubes
    ];
    let mut cdir: Vec<Vec<u32>> = vec![Vec::new(); ncubes];
    let mut ldist_buf = CPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
    let mut ldist_vec = Vec::new();
    let mut at = size_of::<CSiftPreaggSecHdr>() + ncubes * size_of::<CPreaggCubeDescV2>();

    for k in 0..ncubes {
        let cd = &cds[k];
        if cd.ndims as usize > F2T_PREAGG_V2_MAX_DIMS
            || cd.nmeasures as usize > F2T_PREAGG_V2_MAX_MEAS
            || cd.ndistinct as usize > F2T_PREAGG_V2_MAX_DIST
            || cd.nsketches as usize > F2T_PREAGG_V2_MAX_MEAS
        {
            return Err(err_msg(format!(
                "cube {k} exceeds legacy PAG2 v2..v4 limits"
            )));
        }
        let csize = pag_cell_size(cd);
        let wsize = size_of::<CPreaggGroupHdrV2>() + (csize - size_of::<SiftPreaggGroupHdr>());
        let nd = pag_cell_ndist(cd);
        cdir[k] = vec![0u32; ngran + 1];
        for g in 0..ngran {
            let p0 = u32::from_ne_bytes(
                sec[cd.gran_dir_off as usize + g * 4..cd.gran_dir_off as usize + (g + 1) * 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            let p1 = u32::from_ne_bytes(
                sec[cd.gran_dir_off as usize + (g + 1) * 4..cd.gran_dir_off as usize + (g + 2) * 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            cdir[k][g] = (cells[k].len as usize / csize) as u32;
            if p0 < p1 {
                let mut uc = F2tCall::default();
                uc.p[0] = (&raw const *cd).cast_mut().cast();
                uc.p[1] = sec[cd.cells_off as usize + p0 as usize..]
                    .as_ptr()
                    .cast_mut()
                    .cast();
                uc.u[0] = u64::from(p1 - p0);
                uc.p[2] = (&raw mut cells[k]).cast();
                host_call(146, &mut uc)?;
                if !uc.b[0] {
                    return Err(err_msg(format!(
                        "failed to unpack compact preagg cube {k} granule {g}"
                    )));
                }
            }
        }
        let ncells = cells[k].len as usize / csize;
        cdir[k][ngran] = ncells as u32;
        for i in 0..ncells {
            let off = i * csize;
            // SAFETY: copy any sketches via `sift_preagg_copy_sketches` and append into `ldist_vec`.
            if cd.nsketches != 0 {
                ldist_buf.len = 0;
                let ok = unsafe {
                    sift_preagg_copy_sketches(
                        (&raw const *cd).cast(),
                        cells[k].data.add(off).cast(),
                        sec.as_ptr().cast(),
                        sec.len() as u64,
                        (&raw mut ldist_buf).cast(),
                    )
                };
                if !ok {
                    return Err(err_msg("failed to copy sketch for legacy downgrade"));
                }
                if ldist_buf.len > 0 && !ldist_buf.data.is_null() {
                    // SAFETY: copy sketch bytes into `ldist_vec`.
                    let sb =
                        unsafe { slice::from_raw_parts(ldist_buf.data, ldist_buf.len as usize) };
                    ldist_vec.extend_from_slice(sb);
                }
            }
            for d in 0..nd {
                let doff = off + pag_dist_off(cd, d);
                // SAFETY: `SiftPreaggDistRef` is POD inside cell.
                let mut dr = unsafe {
                    ptr::read_unaligned(cells[k].data.add(doff).cast::<SiftPreaggDistRef>())
                };
                repack_legacy_dist_ref(&mut dr, sec, hdr.dist_off, &mut ldist_vec)?;
                // SAFETY: write updated `SiftPreaggDistRef` back.
                unsafe {
                    ptr::write_unaligned(cells[k].data.add(doff).cast::<SiftPreaggDistRef>(), dr);
                }
            }
        }
        v2cd[k].ndims = cd.ndims;
        v2cd[k].nmeasures = cd.nmeasures;
        v2cd[k].ndistinct = cd.ndistinct;
        v2cd[k].flags = cd.flags;
        v2cd[k].gran_dir_off = at as u32;
        at += (((ngran + 1) * 4) + 7) & !7;
        at += (cd.nsketches as usize) * size_of::<CSiftPreaggSketchSpec>();
        v2cd[k].cells_off = at as u64;
        at += ncells * wsize;
        v2cd[k]
            .dim_leaf
            .copy_from_slice(&cd.dim_leaf[..F2T_PREAGG_V2_MAX_DIMS]);
        v2cd[k]
            .dim_kind
            .copy_from_slice(&cd.dim_kind[..F2T_PREAGG_V2_MAX_DIMS]);
        v2cd[k]
            .meas_kind
            .copy_from_slice(&cd.meas_kind[..F2T_PREAGG_V2_MAX_MEAS]);
        v2cd[k]
            .meas_leaf
            .copy_from_slice(&cd.meas_leaf[..F2T_PREAGG_V2_MAX_MEAS]);
        v2cd[k]
            .dist_leaf
            .copy_from_slice(&cd.dist_leaf[..F2T_PREAGG_V2_MAX_DIST]);
        v2cd[k].max_groups_per_gran = cd.max_groups_per_gran;
        v2cd[k].bin_meas = cd.bin_meas;
        v2cd[k].nsketches = cd.nsketches;
        v2cd[k].enum_leaf = cd.enum_leaf;
        v2cd[k].bin_cut = cd.bin_cut;
    }

    hdr.version = new_ver;
    hdr.flags &= !F2T_PAG_HAS_DIM_NULLS;
    hdr.cubes_off = size_of::<CSiftPreaggSecHdr>() as u64;
    hdr.dist_off = if ldist_vec.is_empty() { 0 } else { at as u64 };
    let mut out = Vec::with_capacity(at + ldist_vec.len());
    // SAFETY: `hdr` and `v2cd` are POD.
    unsafe {
        out.extend_from_slice(slice::from_raw_parts(
            (&raw const hdr).cast::<u8>(),
            size_of::<CSiftPreaggSecHdr>(),
        ));
        out.extend_from_slice(slice::from_raw_parts(
            v2cd.as_ptr().cast::<u8>(),
            ncubes * size_of::<CPreaggCubeDescV2>(),
        ));
    }
    for k in 0..ncubes {
        let cd = &cds[k];
        let ncells = cdir[k][ngran] as usize;
        let csize = pag_cell_size(cd);
        let tail = csize - size_of::<SiftPreaggGroupHdr>();
        for &v in &cdir[k] {
            out.extend_from_slice(&v.to_ne_bytes());
        }
        pad8(&mut out);
        if cd.nsketches != 0 {
            let sbytes = (cd.nsketches as usize) * size_of::<CSiftPreaggSketchSpec>();
            let soff = cd.cells_off as usize - sbytes;
            out.extend_from_slice(&sec[soff..soff + sbytes]);
        }
        for i in 0..ncells {
            let off = i * csize;
            // SAFETY: `cells[k].data` holds unpacked `SiftPreaggGroupHdr` + tail.
            let gh =
                unsafe { ptr::read_unaligned(cells[k].data.add(off).cast::<SiftPreaggGroupHdr>()) };
            let mut gh2 = CPreaggGroupHdrV2 {
                row_count: gh.row_count,
                dim_null_mask: gh.dim_null_mask as u8,
                flags: gh.flags,
                pad: 0,
                pad2: 0,
                keys: [0; F2T_PREAGG_V2_MAX_DIMS],
            };
            gh2.keys.copy_from_slice(&gh.keys[..F2T_PREAGG_V2_MAX_DIMS]);
            // SAFETY: `CPreaggGroupHdrV2` is POD.
            unsafe {
                out.extend_from_slice(slice::from_raw_parts(
                    (&raw const gh2).cast::<u8>(),
                    size_of::<CPreaggGroupHdrV2>(),
                ));
                if tail > 0 {
                    out.extend_from_slice(slice::from_raw_parts(
                        cells[k].data.add(off + size_of::<SiftPreaggGroupHdr>()),
                        tail,
                    ));
                }
            }
        }
        if !cells[k].data.is_null() {
            // SAFETY: free unpacked cell buffer.
            unsafe { pg_free(cells[k].data.cast()) };
        }
    }
    if !ldist_buf.data.is_null() {
        // SAFETY: free temporary sketch buffer.
        unsafe { pg_free(ldist_buf.data.cast()) };
    }
    out.extend_from_slice(&ldist_vec);
    Ok((out, old_ver, new_ver))
}

pub(super) fn preagg_wire_op(
    rel: *mut c_void,
    inspect_only: bool,
) -> Result<Option<String>, SiftError> {
    let meta = col_meta_read(rel)?;
    if meta.common.am_kind == F2T_AM_PREAGG {
        let ledger = derived_ledger_read_rs(rel)?;
        let pid = derived_part_id(rel)?;
        if inspect_only {
            for i in 0..ledger.n {
                // SAFETY: `SiftDerivedRecord` is POD.
                let mut rec: SiftDerivedRecord = unsafe { zeroed() };
                let mut gc = F2tCall::default();
                gc.p[0] = (&raw const ledger).cast_mut().cast();
                gc.i[0] = i64::from(i);
                gc.p[1] = (&raw mut rec).cast();
                host_call(151, &mut gc)?;
                if rec.link.derived_gen == 0 {
                    continue;
                }
                // SAFETY: `rec.part` matches `CSiftPartDesc`.
                let pd =
                    unsafe { ptr::read_unaligned((&raw const rec.part).cast::<CSiftPartDesc>()) };
                let part = part_open_desc_rs(rel, &pd, pid)?;
                if let Some((ptr, len)) = part_read_sec_rs(rel, part, SEC_PREAGG)? {
                    if len as usize >= size_of::<CSiftPreaggSecHdr>() {
                        // SAFETY: `CSiftPreaggSecHdr` is POD.
                        let ver = unsafe { (*ptr.cast::<CSiftPreaggSecHdr>()).version };
                        // SAFETY: free section bytes.
                        unsafe { pg_free(ptr.cast()) };
                        return Ok(Some(format!("v{ver}")));
                    }
                    // SAFETY: free section bytes.
                    unsafe { pg_free(ptr.cast()) };
                }
            }
            return Err(err_msg("derived preagg index has no SEC_PREAGG part"));
        }
        let mut next = ledger;
        let mut next_recs: Vec<SiftDerivedRecord> =
            vec![unsafe { zeroed() }; (ledger.n.max(1)) as usize];
        next.records = next_recs.as_mut_ptr();
        next.header.total_derived_bytes = 0;
        next.total_slack_bytes = 0;
        // SAFETY: `CSiftUncommittedGuard` is POD.
        let mut guard: CSiftUncommittedGuard = unsafe { zeroed() };
        let mut old_ver = 0u16;
        let mut new_ver = 0u16;
        let mut rewritten = 0i32;
        let mut eb = SiftErrBuf::zeroed();

        for i in 0..ledger.n {
            // SAFETY: `SiftDerivedRecord` is POD.
            let mut rec: SiftDerivedRecord = unsafe { zeroed() };
            let mut gc = F2tCall::default();
            gc.p[0] = (&raw const ledger).cast_mut().cast();
            gc.i[0] = i64::from(i);
            gc.p[1] = (&raw mut rec).cast();
            host_call(151, &mut gc)?;
            if rec.link.derived_gen == 0 {
                next_recs[i as usize] = rec;
                continue;
            }
            // SAFETY: `rec.part` matches `CSiftPartDesc`.
            let pd = unsafe { ptr::read_unaligned((&raw const rec.part).cast::<CSiftPartDesc>()) };
            let part = part_open_desc_rs(rel, &pd, pid)?;
            // SAFETY: `part` is valid.
            let (hdr, secdir) = unsafe {
                (
                    (*part).hdr,
                    slice::from_raw_parts((*part).secdir, (*part).hdr.nsec as usize),
                )
            };
            let mut sec_bufs: Vec<Vec<u8>> = Vec::with_capacity(secdir.len());
            let mut changed = false;
            for sd in secdir {
                let raw = match part_read_sec_rs(rel, part, sd.tag)? {
                    Some((ptr, len)) => {
                        // SAFETY: copy section bytes and free PG buffer.
                        let v = unsafe { slice::from_raw_parts(ptr, len as usize) }.to_vec();
                        unsafe { pg_free(ptr.cast()) };
                        v
                    }
                    None => Vec::new(),
                };
                if sd.tag == SEC_PREAGG {
                    let (repacked, ov, nv) = preagg_repack_legacy(&raw)?;
                    old_ver = ov;
                    new_ver = nv;
                    sec_bufs.push(repacked);
                    changed = true;
                } else {
                    sec_bufs.push(raw);
                }
            }
            if changed {
                let npd = write_rewritten_part(
                    rel, pid, pd.level, &hdr, pd.min_xid, pd.max_xid, secdir, &sec_bufs,
                )?;
                // SAFETY: `rec.part` has identical 312-byte C layout as `CSiftPartDesc`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        (&raw const npd).cast::<u8>(),
                        (&raw mut rec.part).cast::<u8>(),
                        size_of::<CSiftPartDesc>(),
                    );
                }
                rec.link.derived_gen = npd.part_gen;
                // SAFETY: `sift_rs_uncommitted_guard_track_part` returns `SiftStatus`.
                check_st(
                    unsafe {
                        sift_rs_uncommitted_guard_track_part(
                            &mut guard,
                            (&raw const npd).cast::<u8>(),
                            pid,
                            &mut eb,
                        )
                    },
                    &eb,
                )?;
                rewritten += 1;
            }
            next.header.total_derived_bytes += rec.part.nbytes;
            if rec.part.nbytes > 0 {
                let pages =
                    (rec.part.nbytes + SIFT_PAGE_PAYLOAD as u64 - 1) / (SIFT_PAGE_PAYLOAD as u64);
                next.total_slack_bytes += pages * F2T_BLCKSZ - rec.part.nbytes;
            }
            next_recs[i as usize] = rec;
        }
        if rewritten == 0 {
            return Err(err_msg("derived preagg index has no SEC_PREAGG part"));
        }
        let mut wc = F2tCall::default();
        wc.p[0] = rel;
        wc.p[1] = (&raw const next).cast_mut().cast();
        wc.p[2] = (&raw const ledger).cast_mut().cast();
        wc.p[3] = (&raw mut guard).cast();
        host_call(154, &mut wc)?;
        return Ok(Some(format!("v{old_ver}->v{new_ver}")));
    }
    if inspect_only {
        let (_, _, part) = first_part(rel)?;
        let Some((ptr, len)) = part_read_sec_rs(rel, part, SEC_PREAGG)? else {
            return Err(err_msg("the first part has no SEC_PREAGG section"));
        };
        if (len as usize) < size_of::<CSiftPreaggSecHdr>() {
            // SAFETY: free section bytes.
            unsafe { pg_free(ptr.cast()) };
            return Err(err_msg("the first part has no SEC_PREAGG section"));
        }
        // SAFETY: `CSiftPreaggSecHdr` is POD.
        let ver = unsafe { (*ptr.cast::<CSiftPreaggSecHdr>()).version };
        // SAFETY: free section bytes.
        unsafe { pg_free(ptr.cast()) };
        return Ok(Some(format!("v{ver}")));
    }
    Ok(None)
}
