//! Safe Rust lookup route directory, derived-list header validation, and raw-cube
//! dimension mapping algorithms (`src/col/f2/lookup/{route.c, read.c, raw_cube_remap.c}`).

pub mod cache;
pub mod codecs;
pub mod decl;
pub mod deps_writer;
pub mod dict;
pub mod raw_cube;
pub mod route_engine;
use sift_f2_wire::page::Crc32cHasher;

use crate::le;

pub const SIFT_PREAGG_MAX_DIMS: usize = 16;
pub const SIFT_PREAGG_MAX_MEAS: usize = 16;
pub const SIFT_DERIVED_LEAF_BASE: u16 = 0xFF00;
pub use sift_abi::format::{
    SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_NULLFLAG,
};

pub const SIFT_DERIVED_MAGIC: u32 = 0x5453_4C44;
pub const SIFT_DERIVED_VERSION: u16 = 1;
pub(crate) const SIFT_DERIVED_LIST_BYPASS_ONLY: u16 = 1;
pub(crate) const SIFT_DERIVED_LIST_REFS: u16 = 2;
pub(crate) const SIFT_DERIVED_LIST_DEPS: u16 = 4;
pub(crate) const SIFT_DERIVED_LIST_HDR_BYTES: u32 = 168;

/// Mapping between output lookup cube dimensions and lookup-independent raw cube dimensions.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RawCubeMap {
    pub fk_dim: i8,
    pub raw_dim: [i8; 2],
    pub bypass_dim: i8,
    pub out_to_raw: [i8; SIFT_PREAGG_MAX_DIMS],
}

impl Default for RawCubeMap {
    fn default() -> Self {
        Self {
            fk_dim: -1,
            raw_dim: [-1, -1],
            bypass_dim: -1,
            out_to_raw: [-1; SIFT_PREAGG_MAX_DIMS],
        }
    }
}

/// Pure-Rust view of cube descriptor fields needed for payload equality & raw-dim mapping.
#[derive(Copy, Clone, Debug)]
pub struct RawCubeShape {
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub nsketches: u8,
    pub flags: u8,
    pub bin_meas: u8,
    pub enum_leaf: u16,
    pub bin_cut: [f64; 2],
    pub dim_leaf: [u16; SIFT_PREAGG_MAX_DIMS],
    pub dim_kind: [u8; SIFT_PREAGG_MAX_DIMS],
    pub meas_kind: [u8; SIFT_PREAGG_MAX_MEAS],
    pub meas_leaf: [u16; SIFT_PREAGG_MAX_MEAS],
}

/// Returns true iff `a` and `b` carry identical measure/distinct/sketch payload layouts.
pub fn raw_cube_same_payload(a: &RawCubeShape, b: &RawCubeShape) -> bool {
    let storage_flags = SIFT_PCUBE_NULL_GROUPS | SIFT_PCUBE_ROLLUP_ELIDED;
    if a.nmeasures != b.nmeasures
        || a.ndistinct != b.ndistinct
        || a.nsketches != b.nsketches
        || (a.flags & !storage_flags) != (b.flags & !storage_flags)
        || a.bin_meas != b.bin_meas
        || a.enum_leaf != b.enum_leaf
    {
        return false;
    }
    if a.bin_meas != 0
        && (a.bin_cut[0].to_bits() != b.bin_cut[0].to_bits()
            || a.bin_cut[1].to_bits() != b.bin_cut[1].to_bits())
    {
        return false;
    }
    for i in 0..usize::from(a.nmeasures) {
        if a.meas_kind[i] != b.meas_kind[i] || a.meas_leaf[i] != b.meas_leaf[i] {
            return false;
        }
    }
    true
}

/// Sorts the first `n_prefix` raw dimensions by `(dim_leaf, dim_kind)` and updates `m`.
pub(crate) fn canonicalize_raw_dims(
    dim_leaf: &mut [u16; SIFT_PREAGG_MAX_DIMS],
    dim_kind: &mut [u8; SIFT_PREAGG_MAX_DIMS],
    m: &mut RawCubeMap,
    n_prefix: usize,
    out_ndims: usize,
) {
    let mut perm = [0u8; SIFT_PREAGG_MAX_DIMS];
    let mut inv = [0u8; SIFT_PREAGG_MAX_DIMS];
    let mut leaf_tmp = [0u16; SIFT_PREAGG_MAX_DIMS];
    let mut kind_tmp = [0u8; SIFT_PREAGG_MAX_DIMS];
    for (i, slot) in perm.iter_mut().enumerate().take(n_prefix) {
        *slot = i as u8;
    }
    for i in 1..n_prefix {
        let cur = perm[i];
        let mut j = i;
        while j > 0 {
            let prev = perm[j - 1] as usize;
            let cu = cur as usize;
            let gt = dim_leaf[prev] > dim_leaf[cu]
                || (dim_leaf[prev] == dim_leaf[cu] && dim_kind[prev] > dim_kind[cu]);
            if !gt {
                break;
            }
            perm[j] = perm[j - 1];
            j -= 1;
        }
        perm[j] = cur;
    }
    for i in 0..n_prefix {
        let pi = perm[i] as usize;
        leaf_tmp[i] = dim_leaf[pi];
        kind_tmp[i] = dim_kind[pi];
        inv[pi] = i as u8;
    }
    dim_leaf[..n_prefix].copy_from_slice(&leaf_tmp[..n_prefix]);
    dim_kind[..n_prefix].copy_from_slice(&kind_tmp[..n_prefix]);
    if m.fk_dim >= 0 && (m.fk_dim as usize) < n_prefix {
        m.fk_dim = inv[m.fk_dim as usize] as i8;
    }
    for d in 0..out_ndims {
        if m.out_to_raw[d] >= 0 && (m.out_to_raw[d] as usize) < n_prefix {
            m.out_to_raw[d] = inv[m.out_to_raw[d] as usize] as i8;
        }
    }
}

/// Builds the canonical raw-cube dimension layout and [`RawCubeMap`] for an output cube.
#[allow(clippy::too_many_arguments)]
pub fn build_raw_cube_dims(
    out_ndims: u8,
    out_dim_leaf: &[u16; SIFT_PREAGG_MAX_DIMS],
    out_dim_kind: &[u8; SIFT_PREAGG_MAX_DIMS],
    fk_leaf: i16,
    bypass_leaf: i16,
    n_out: u16,
    n_raw: usize,
    base_ncols: i32,
) -> Option<(
    u8,
    [u16; SIFT_PREAGG_MAX_DIMS],
    [u8; SIFT_PREAGG_MAX_DIMS],
    RawCubeMap,
)> {
    let mut m = RawCubeMap::default();
    let mut dim_leaf = [0u16; SIFT_PREAGG_MAX_DIMS];
    let mut dim_kind = [0u8; SIFT_PREAGG_MAX_DIMS];
    let mut rd = 0usize;
    let base_u = base_ncols.max(0) as u16;
    for d in 0..usize::from(out_ndims) {
        let leaf = out_dim_leaf[d];
        if leaf >= base_u && leaf < base_u + n_out {
            m.out_to_raw[d] = -1 - ((leaf - base_u) as i8);
            continue;
        }
        if leaf >= SIFT_DERIVED_LEAF_BASE && leaf < SIFT_DERIVED_LEAF_BASE + n_out {
            m.out_to_raw[d] = -1 - ((leaf - SIFT_DERIVED_LEAF_BASE) as i8);
            continue;
        }
        if rd >= SIFT_PREAGG_MAX_DIMS {
            return None;
        }
        dim_leaf[rd] = leaf;
        dim_kind[rd] = out_dim_kind[d];
        m.out_to_raw[d] = rd as i8;
        if leaf == fk_leaf as u16 && out_dim_kind[d] == SIFT_PDIM_INT64 {
            m.fk_dim = rd as i8;
        }
        rd += 1;
    }
    if m.fk_dim < 0 {
        if rd >= SIFT_PREAGG_MAX_DIMS {
            return None;
        }
        dim_leaf[rd] = fk_leaf as u16;
        dim_kind[rd] = SIFT_PDIM_INT64;
        m.fk_dim = rd as i8;
        rd += 1;
    }
    let n_prefix = rd;
    canonicalize_raw_dims(
        &mut dim_leaf,
        &mut dim_kind,
        &mut m,
        n_prefix,
        usize::from(out_ndims),
    );
    for i in 0..n_raw {
        if rd >= SIFT_PREAGG_MAX_DIMS {
            return None;
        }
        dim_leaf[rd] = base_u + (i as u16);
        dim_kind[rd] = SIFT_PDIM_DICT32;
        m.raw_dim[i] = rd as i8;
        rd += 1;
    }
    if bypass_leaf >= 0 {
        if rd >= SIFT_PREAGG_MAX_DIMS {
            return None;
        }
        dim_leaf[rd] = bypass_leaf as u16;
        dim_kind[rd] = SIFT_PDIM_NULLFLAG;
        m.bypass_dim = rd as i8;
        rd += 1;
    }
    Some((rd as u8, dim_leaf, dim_kind, m))
}

/// Returns true iff any dimension of the cube references a lookup output leaf.
pub fn cube_has_lookup_out_dim(
    ndims: u8,
    dim_leaf: &[u16; SIFT_PREAGG_MAX_DIMS],
    base_ncols: i32,
    n_out: u16,
) -> bool {
    let base_u = base_ncols.max(0) as u16;
    for &leaf in dim_leaf.iter().take(usize::from(ndims)) {
        if (leaf >= base_u && leaf < base_u + n_out)
            || (leaf >= SIFT_DERIVED_LEAF_BASE && leaf < SIFT_DERIVED_LEAF_BASE + n_out)
        {
            return true;
        }
    }
    false
}

/// `SiftPreaggGroupHdr` wire layout: `row_count: u64`, `dim_null_mask: u16`, padding, `keys: [i64; 16]`.
pub const SIFT_PGRP_MASK_OFF: usize = 8;
pub const SIFT_PGRP_KEYS_OFF: usize = 16;
pub const SIFT_PGRP_HDR_BYTES: usize = SIFT_PGRP_KEYS_OFF + SIFT_PREAGG_MAX_DIMS * 8;

/// Reads `(dim_null_mask, keys)` of the group cell starting at `cell`.
pub(crate) fn group_dims(cell: &[u8]) -> (u16, [i64; SIFT_PREAGG_MAX_DIMS]) {
    let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
    for (k, key) in keys.iter_mut().enumerate() {
        *key = le::i64_at(cell, SIFT_PGRP_KEYS_OFF + k * 8);
    }
    (le::u16_at(cell, SIFT_PGRP_MASK_OFF), keys)
}

/// Safe in-place sort of fixed-size `SiftPreaggGroupHdr`-prefixed cells by `(dim_null_mask, keys)`.
pub fn sort_preagg_group_cells(cells: &mut [u8], nc: usize, csize: usize) {
    if nc <= 1 || csize < SIFT_PGRP_HDR_BYTES {
        return;
    }
    let mut order: Vec<usize> = (0..nc).collect();
    order.sort_by_cached_key(|&i| group_dims(&cells[i * csize..]));
    let mut sorted = vec![0u8; nc * csize];
    for (di, &si) in order.iter().enumerate() {
        sorted[di * csize..(di + 1) * csize].copy_from_slice(&cells[si * csize..(si + 1) * csize]);
    }
    cells[..nc * csize].copy_from_slice(&sorted);
}

// ---------------------------------------------------------------------------
// Reverse routing directory (`src/col/f2/lookup/route.c`)
// ---------------------------------------------------------------------------

/// View-defining fields hashed into `SiftLookupRouteHdr.view_hash`.
#[derive(Copy, Clone, Debug, Default)]
pub struct RouteViewFields {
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
}

/// Computes `compute_view_hash` (`src/col/f2/lookup/route.c`) using PG-compatible Castagnoli CRC32C.
pub fn compute_route_view_hash(f: &RouteViewFields, where_sql: Option<&[u8]>) -> u32 {
    let mut crc = Crc32cHasher::new();
    crc.update(&f.fk_leaf.to_le_bytes());
    crc.update(&f.list_group1.to_le_bytes());
    crc.update(&f.bypass_leaf.to_le_bytes());
    crc.update(&f.n_out.to_le_bytes());
    for v in f.raw_key_leaf {
        crc.update(&v.to_le_bytes());
    }
    for v in f.out_attnum {
        crc.update(&v.to_le_bytes());
    }
    crc.update(&f.entity_pk_attnum.to_le_bytes());
    crc.update(&f.entity_attr_attnum.to_le_bytes());
    crc.update(&f.lk_attr_attnum.to_le_bytes());
    for v in f.lk_key_attnum {
        crc.update(&v.to_le_bytes());
    }
    if let Some(w) = where_sql {
        crc.update(w);
    }
    crc.finalize()
}

/// Binary-searches sorted `gens` for `payload_id` (`route_find_payload` in `route.c`).
#[inline]
pub fn route_find_payload(gens: &[u64], payload_id: u64) -> Option<usize> {
    gens.binary_search(&payload_id).ok()
}

/// Plans geometric folding of prior route leaves (`plan_folds` in `route.c`).
///
/// Returns `(fold_flags, new_leaf_size)` where `fold_flags[i]` is true when prior leaf `i`
/// must be folded into the newly published route leaf.
pub fn route_plan_folds(
    prior_live: &[u32],
    prior_npayloads: &[u32],
    unowned_live: u32,
    max_leaves: usize,
) -> (Vec<bool>, u32) {
    let n = prior_live.len().min(prior_npayloads.len());
    let mut fold = vec![false; n];
    let mut size = unowned_live;
    for i in 0..n {
        if prior_live[i] == 0 || prior_live[i].saturating_mul(2) < prior_npayloads[i] {
            fold[i] = true;
            size = size.saturating_add(prior_live[i]);
        }
    }
    for i in (0..n).rev() {
        if size == 0 {
            break;
        }
        if fold[i] {
            continue;
        }
        if prior_live[i] > size.saturating_mul(2) {
            break;
        }
        fold[i] = true;
        size = size.saturating_add(prior_live[i]);
    }
    let mut kept = fold.iter().filter(|&&f| !f).count();
    for i in (0..n).rev() {
        if kept + usize::from(size > 0) <= max_leaves {
            break;
        }
        if !fold[i] {
            fold[i] = true;
            size = size.saturating_add(prior_live[i]);
            kept -= 1;
        }
    }
    (fold, size)
}

// ---------------------------------------------------------------------------
// Derived-list header validation (`src/col/f2/lookup/read.c`)
// ---------------------------------------------------------------------------

/// Error kind from `validate_derived_list_hdr`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DerivedHdrErr {
    InvalidFields,
    PreaggOutOfBounds,
}

/// Scalar fields of `SiftDerivedListHdr` checked by `validate_hdr_fields` in `read.c`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DerivedListHdrCheck {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub entity_relid: u32,
    pub entity_jrnl_oid: u32,
    pub lookup_relid: u32,
    pub lookup_jrnl_oid: u32,
    pub fk_leaf: i16,
    pub list_group1: i16,
    pub bypass_leaf: i16,
    pub n_out: u16,
    pub raw_key_leaf: [i16; 2],
    pub entity_pk_attnum: i16,
    pub entity_attr_attnum: i16,
    pub lk_attr_attnum: i16,
    pub lk_key_attnum0: i16,
    pub preagg_off: u32,
    pub preagg_len: u32,
}

/// Validates `SiftDerivedListHdr` fields and embedded `PAG2` bounds (`validate_hdr_fields`).
pub fn validate_derived_list_hdr(
    h: &DerivedListHdrCheck,
    section_len: u64,
    ncols: i32,
) -> Result<(), DerivedHdrErr> {
    let valid_flags =
        SIFT_DERIVED_LIST_BYPASS_ONLY | SIFT_DERIVED_LIST_REFS | SIFT_DERIVED_LIST_DEPS;
    let nc = i32::from(h.fk_leaf) >= 0
        && i32::from(h.fk_leaf) < ncols
        && i32::from(h.list_group1) >= 1
        && i32::from(h.list_group1) <= ncols
        && i32::from(h.bypass_leaf) >= -1
        && i32::from(h.bypass_leaf) < ncols
        && i32::from(h.raw_key_leaf[0]) >= 0
        && i32::from(h.raw_key_leaf[0]) < ncols
        && i32::from(h.raw_key_leaf[1]) >= -1
        && i32::from(h.raw_key_leaf[1]) < ncols;
    if h.magic != SIFT_DERIVED_MAGIC
        || h.version != SIFT_DERIVED_VERSION
        || (h.flags & !valid_flags) != 0
        || h.n_out < 1
        || h.n_out > 2
        || !nc
        || h.entity_pk_attnum < 1
        || h.entity_attr_attnum < 1
        || h.lk_attr_attnum < 1
        || h.lk_key_attnum0 < 1
        || h.entity_relid == 0
        || h.entity_jrnl_oid == 0
        || h.lookup_relid == 0
        || h.lookup_jrnl_oid == 0
    {
        return Err(DerivedHdrErr::InvalidFields);
    }
    let off = u64::from(h.preagg_off);
    let plen = u64::from(h.preagg_len);
    if !h.preagg_off.is_multiple_of(8)
        || h.preagg_off < SIFT_DERIVED_LIST_HDR_BYTES
        || off > section_len
        || plen > section_len - off
        || off + plen != section_len
    {
        return Err(DerivedHdrErr::PreaggOutOfBounds);
    }
    Ok(())
}
