//! Thin C-ABI shims for lookup raw-cube mapping, route directory planning,
//! and derived-list header validation, backed by `#![forbid(unsafe_code)]`
//! `sift-f2-part::lookup`.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::lookup::{
    DerivedHdrErr, DerivedListHdrCheck, RawCubeShape, RouteViewFields, SIFT_DERIVED_LEAF_BASE,
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG, SIFT_PGRP_HDR_BYTES, SIFT_PGRP_KEYS_OFF,
    SIFT_PGRP_MASK_OFF, build_raw_cube_dims,
    cube_has_lookup_out_dim as safe_cube_has_lookup_out_dim, raw_cube_same_payload,
    sort_preagg_group_cells, validate_derived_list_hdr,
};
use sift_f2_preagg::wire::{SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_DIMS};

use crate::f2_derived_compact_ffi::preagg_soa::{
    sift_preagg_cube_dims_subset, sift_preagg_cube_find_dim,
};
use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::f2c_preagg_derived_ffi::preagg_plan::SiftPreaggPlan;
use crate::ffi_guard;

use super::preagg_v2_wire::CPreaggPart;

const OFF_DLPART_PREAGG: usize = 272;

const _: () = assert!(offset_of!(SiftPreaggGroupHdr, dim_null_mask) == SIFT_PGRP_MASK_OFF);
const _: () = assert!(offset_of!(SiftPreaggGroupHdr, keys) == SIFT_PGRP_KEYS_OFF);
const _: () = assert!(size_of::<SiftPreaggGroupHdr>() == SIFT_PGRP_HDR_BYTES);

/// C-ABI mirror of `SiftDerivedListHdr` (`src/col/f2/lookup/sec.h`, 168 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedListHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub entity_relid: u32,
    pub entity_jrnl_oid: u32,
    pub entity_rel_loc: [u32; 3],
    pub entity_jrnl_loc: [u32; 3],
    pub entity_stamp_lineage: u64,
    pub entity_stamp_xmin: u32,
    pub entity_stamp_reserved: u32,
    pub lookup_relid: u32,
    pub lookup_jrnl_oid: u32,
    pub lookup_rel_loc: [u32; 3],
    pub lookup_jrnl_loc: [u32; 3],
    pub lookup_stamp_lineage: u64,
    pub lookup_stamp_xmin: u32,
    pub lookup_stamp_reserved: u32,
    pub fk_leaf: i16,
    pub list_group1: i16,
    pub bypass_leaf: i16,
    pub n_out: u16,
    pub raw_key_leaf: [i16; 2],
    pub out_attnum: [i16; 2],
    pub entity_pk_attnum: i16,
    pub entity_attr_attnum: i16,
    pub lk_attr_attnum: i16,
    pub lk_key_attnum: [i16; 2],
    pub _pad0: u16,
    pub where_str_off: u32,
    pub where_str_len: u32,
    pub dict_off: [u32; 2],
    pub dict_len: [u32; 2],
    pub preagg_off: u32,
    pub preagg_len: u32,
    pub _tail_pad: u32,
}

const _: () = assert!(size_of::<CDerivedListHdr>() == 168);

/// C-ABI mirror of `RawCubeMap` in `src/col/f2/lookup/raw_cube_int.h` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRawCubeMap {
    pub fk_dim: i8,
    pub raw_dim: [i8; 2],
    pub bypass_dim: i8,
    pub out_to_raw: [i8; SIFT_PREAGG_MAX_DIMS],
}

const _: () = assert!(size_of::<CRawCubeMap>() == 20);

#[inline]
fn to_shape(cd: &SiftPreaggCubeDesc) -> RawCubeShape {
    RawCubeShape {
        ndims: cd.ndims,
        nmeasures: cd.nmeasures,
        ndistinct: cd.ndistinct,
        nsketches: cd.nsketches,
        flags: cd.flags,
        bin_meas: cd.bin_meas,
        enum_leaf: cd.enum_leaf,
        bin_cut: cd.bin_cut,
        dim_leaf: cd.dim_leaf,
        dim_kind: cd.dim_kind,
        meas_kind: cd.meas_kind,
        meas_leaf: cd.meas_leaf,
    }
}

pub(crate) fn same_payload_impl(a: &SiftPreaggCubeDesc, b: &SiftPreaggCubeDesc) -> bool {
    raw_cube_same_payload(&to_shape(a), &to_shape(b))
}

fn map_build_typed(
    out_cd: &SiftPreaggCubeDesc,
    h: &CDerivedListHdr,
    base_ncols: c_int,
    raw_cd: &mut SiftPreaggCubeDesc,
    m: &mut CRawCubeMap,
) -> bool {
    let n_raw = if h.raw_key_leaf[1] >= 0 {
        2usize
    } else {
        1usize
    };
    let Some((ndims, dim_leaf, dim_kind, rmap)) = build_raw_cube_dims(
        out_cd.ndims,
        &out_cd.dim_leaf,
        &out_cd.dim_kind,
        h.fk_leaf,
        h.bypass_leaf,
        h.n_out,
        n_raw,
        base_ncols,
    ) else {
        return false;
    };
    *raw_cd = *out_cd;
    raw_cd.ndims = ndims;
    raw_cd.dim_leaf = dim_leaf;
    raw_cd.dim_kind = dim_kind;
    *m = CRawCubeMap {
        fk_dim: rmap.fk_dim,
        raw_dim: rmap.raw_dim,
        bypass_dim: rmap.bypass_dim,
        out_to_raw: rmap.out_to_raw,
    };
    true
}

pub(crate) fn cube_has_lookup_out_dim(
    cd: &SiftPreaggCubeDesc,
    base_ncols: c_int,
    n_out: u16,
) -> bool {
    safe_cube_has_lookup_out_dim(cd.ndims, &cd.dim_leaf, base_ncols, n_out)
}

pub(crate) unsafe fn match_raw_cube(
    out_cd: &SiftPreaggCubeDesc,
    h: *const c_void,
    base_ncols: c_int,
    rpa: &CPreaggPart,
    m_out: &mut CRawCubeMap,
) -> Option<usize> {
    // SAFETY: `h` points to a valid `SiftDerivedListHdr`.
    let hdr = unsafe { &*h.cast::<CDerivedListHdr>() };
    let n_raw = if hdr.raw_key_leaf[1] >= 0 {
        2usize
    } else {
        1usize
    };
    let mut expected = *out_cd;
    let mut em = CRawCubeMap {
        fk_dim: -1,
        raw_dim: [-1, -1],
        bypass_dim: -1,
        out_to_raw: [-1; SIFT_PREAGG_MAX_DIMS],
    };
    if !map_build_typed(out_cd, hdr, base_ncols, &mut expected, &mut em) {
        return None;
    }
    for d in 0..usize::from(expected.ndims) {
        let idx = i32::from(expected.dim_leaf[d]) - base_ncols;
        if idx >= 0 && (idx as usize) < n_raw {
            expected.dim_leaf[d] = SIFT_DERIVED_LEAF_BASE + (idx as u16);
        }
    }
    let mut best: Option<usize> = None;
    for rk in 0..usize::from(rpa.hdr.ncubes) {
        let rcd = &rpa.cube[rk];
        if out_cd.cell_size() != rcd.cell_size() {
            continue;
        }
        // SAFETY: pure Rust helper.
        let is_sub = unsafe { sift_preagg_cube_dims_subset(&expected, rcd) };
        if !same_payload_impl(&expected, rcd)
            || ((out_cd.flags & SIFT_PCUBE_PER_FACT) != 0 && rcd.ndims != expected.ndims)
            || !is_sub
        {
            continue;
        }
        if best.is_none_or(|b| rcd.ndims < rpa.cube[b].ndims) {
            best = Some(rk);
        }
    }
    let best_k = best?;
    let rcd = &rpa.cube[best_k];
    *m_out = CRawCubeMap {
        fk_dim: -1,
        raw_dim: [-1, -1],
        bypass_dim: -1,
        out_to_raw: [-1; SIFT_PREAGG_MAX_DIMS],
    };
    // SAFETY: pure Rust helpers.
    unsafe {
        m_out.fk_dim = sift_preagg_cube_find_dim(rcd, hdr.fk_leaf as u16, SIFT_PDIM_INT64) as i8;
        for i in 0..n_raw {
            m_out.raw_dim[i] = sift_preagg_cube_find_dim(
                rcd,
                SIFT_DERIVED_LEAF_BASE + (i as u16),
                SIFT_PDIM_DICT32,
            ) as i8;
        }
        if hdr.bypass_leaf >= 0 {
            m_out.bypass_dim =
                sift_preagg_cube_find_dim(rcd, hdr.bypass_leaf as u16, SIFT_PDIM_NULLFLAG) as i8;
        }
        for d in 0..usize::from(out_cd.ndims) {
            if em.out_to_raw[d] < 0 {
                m_out.out_to_raw[d] = em.out_to_raw[d];
            } else {
                m_out.out_to_raw[d] =
                    sift_preagg_cube_find_dim(rcd, out_cd.dim_leaf[d], out_cd.dim_kind[d]) as i8;
            }
        }
    }
    Some(best_k)
}

pub(crate) fn sort_cells_vec(cells: &mut [u8], nc: usize, csize: usize) {
    sort_preagg_group_cells(cells, nc, csize);
}

/* ---- Direct Pure Exports ---- */

/// # Safety
/// `src` and `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_matches_plan(
    src: *const c_void,
    plan: *const SiftPreaggPlan,
    base_ncols: c_int,
) -> bool {
    // SAFETY: reads `src->preagg` pointer.
    let pp_ptr = unsafe {
        src.cast::<u8>()
            .add(OFF_DLPART_PREAGG)
            .cast::<*const CPreaggPart>()
            .read()
    };
    // SAFETY: `pp_ptr` is null or valid; `plan` is valid.
    let (Some(pp), pl) = (unsafe { pp_ptr.as_ref() }, unsafe { &*plan }) else {
        return false;
    };
    if c_int::from(pp.hdr.ncubes) != pl.ncubes {
        return false;
    }
    for k in 0..(pl.ncubes.max(0) as usize) {
        let want = &pl.cube[k];
        let stored = &pp.cube[k];
        if stored.ndims != want.ndims
            || stored.cell_size() != want.cell_size()
            || !same_payload_impl(want, stored)
        {
            return false;
        }
        for d in 0..usize::from(want.ndims) {
            let i = i32::from(want.dim_leaf[d]) - base_ncols;
            let expect_leaf = if i < 0 {
                want.dim_leaf[d]
            } else {
                SIFT_DERIVED_LEAF_BASE + (i as u16)
            };
            if stored.dim_kind[d] != want.dim_kind[d] || stored.dim_leaf[d] != expect_leaf {
                return false;
            }
        }
    }
    true
}

unsafe extern "C" {
    fn sift_r3_raw_note_source_view_visit();
}

/// # Safety
/// `raw_plan`, `stored`, `view`, and `dim_from` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_raw_cube_source_view(
    raw_plan: *const SiftPreaggPlan,
    base_ncols: c_int,
    n_raw: c_int,
    stored: *const CPreaggPart,
    view: *mut CPreaggPart,
    dim_from: *mut [i8; SIFT_PREAGG_MAX_DIMS],
) -> bool {
    // SAFETY: records phase visit counter in C without longjmp.
    unsafe { sift_r3_raw_note_source_view_visit() };
    // SAFETY: `raw_plan`, `stored`, `view` are valid per caller contract.
    let (rp, st, vw) = unsafe { (&*raw_plan, &*stored, &mut *view) };
    *vw = *st;
    vw.hdr.ncubes = rp.ncubes as u16;
    let base_u = base_ncols.max(0) as u16;
    let end_u = base_u.saturating_add(n_raw.max(0) as u16);
    for k in 0..(rp.ncubes.max(0) as usize) {
        let mut want = rp.cube[k];
        for d in 0..usize::from(want.ndims) {
            if want.dim_leaf[d] >= base_u && want.dim_leaf[d] < end_u {
                want.dim_leaf[d] = SIFT_DERIVED_LEAF_BASE + (want.dim_leaf[d] - base_u);
            }
        }
        let mut matched = None;
        for rk in 0..usize::from(st.hdr.ncubes) {
            let scd = &st.cube[rk];
            // SAFETY: pure Rust helper.
            let is_sub = unsafe { sift_preagg_cube_dims_subset(&want, scd) };
            if scd.ndims == want.ndims && same_payload_impl(&want, scd) && is_sub {
                matched = Some(rk);
                break;
            }
        }
        let Some(rk) = matched else {
            return false;
        };
        vw.cube[k] = st.cube[rk];
        vw.sketches[k] = st.sketches[rk];
        // SAFETY: `k < rp.ncubes` within `dim_from`.
        let df = unsafe { &mut *dim_from.add(k) };
        for (d, slot) in df.iter_mut().enumerate().take(usize::from(want.ndims)) {
            // SAFETY: pure Rust helper.
            *slot = unsafe {
                sift_preagg_cube_find_dim(&st.cube[rk], want.dim_leaf[d], want.dim_kind[d])
            } as i8;
        }
    }
    true
}

/// # Safety
/// `out_cd`, `h`, `raw_cd`, `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_raw_cube_map_build(
    out_cd: *const SiftPreaggCubeDesc,
    h: *const c_void,
    base_ncols: c_int,
    raw_cd: *mut SiftPreaggCubeDesc,
    m: *mut CRawCubeMap,
) -> bool {
    // SAFETY: pointers valid per caller contract.
    unsafe {
        map_build_typed(
            &*out_cd,
            &*h.cast::<CDerivedListHdr>(),
            base_ncols,
            &mut *raw_cd,
            &mut *m,
        )
    }
}

/* ---- Lookup Route & Derived-List Header Guarded Shims ---- */

pub(crate) fn route_view_fields_of(hdr: &CDerivedListHdr) -> RouteViewFields {
    RouteViewFields {
        fk_leaf: hdr.fk_leaf,
        list_group1: hdr.list_group1,
        bypass_leaf: hdr.bypass_leaf,
        n_out: hdr.n_out,
        raw_key_leaf: hdr.raw_key_leaf,
        out_attnum: hdr.out_attnum,
        entity_pk_attnum: hdr.entity_pk_attnum,
        entity_attr_attnum: hdr.entity_attr_attnum,
        lk_attr_attnum: hdr.lk_attr_attnum,
        lk_key_attnum: hdr.lk_key_attnum,
    }
}

/// Validates `SiftDerivedListHdr` fields (`validate_hdr_fields` in `read.c`).
/// `rc_out`: 0 = ok, 1 = invalid fields, 2 = embedded preagg out of bounds.
///
/// # Safety
/// `h`, `rc_out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_list_validate_hdr(
    h: *const CDerivedListHdr,
    len: u64,
    ncols: c_int,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` is valid.
        let hdr = unsafe { &*h };
        let check = DerivedListHdrCheck {
            magic: hdr.magic,
            version: hdr.version,
            flags: hdr.flags,
            entity_relid: hdr.entity_relid,
            entity_jrnl_oid: hdr.entity_jrnl_oid,
            lookup_relid: hdr.lookup_relid,
            lookup_jrnl_oid: hdr.lookup_jrnl_oid,
            fk_leaf: hdr.fk_leaf,
            list_group1: hdr.list_group1,
            bypass_leaf: hdr.bypass_leaf,
            n_out: hdr.n_out,
            raw_key_leaf: hdr.raw_key_leaf,
            entity_pk_attnum: hdr.entity_pk_attnum,
            entity_attr_attnum: hdr.entity_attr_attnum,
            lk_attr_attnum: hdr.lk_attr_attnum,
            lk_key_attnum0: hdr.lk_key_attnum[0],
            preagg_off: hdr.preagg_off,
            preagg_len: hdr.preagg_len,
        };
        let rc = match validate_derived_list_hdr(&check, len, ncols) {
            Ok(()) => 0,
            Err(DerivedHdrErr::InvalidFields) => 1,
            Err(DerivedHdrErr::PreaggOutOfBounds) => 2,
        };
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}
