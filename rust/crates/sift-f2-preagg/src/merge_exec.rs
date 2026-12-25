#![forbid(unsafe_code)]

//! Safe stateful group-merging and subtracted-cell repacking engines backing
//! `src/col/f2/preagg/{merge,merge_subtract,merge_lookup}.c`.

use std::collections::HashMap;

use sift_host::SiftError;

use crate::distinct::{DistinctSet, SketchState, decode_int_distinct};
use crate::fold::SIFT_PAG_AGG_CAP;
use crate::merge::merge_cell;
use crate::wire::{
    DimKind, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggSketchSpec, SIFT_PAG_NBINS,
    SIFT_PCUBE_NULL_GROUPS, SIFT_PDIST_DICT_BM, SIFT_PDIST_EMPTY, SIFT_PDIST_I64_COUNTED,
    SIFT_PDIST_I64_DELTA, SIFT_PDIST_I64_DELTA_C, SIFT_PDIST_I64_FIXED, SIFT_PDIST_I64_LIST,
    SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32, SIFT_PDIST_OVERFLOW, SIFT_PDIST_SAT_TOUCHED,
    SIFT_PDIST_U32_LIST, SIFT_PGRP_DIST_OVERFLOW, SIFT_PREAGG_MAX_DIMS, SketchKind, WireLayout,
    corrupt, key_cmp,
};

const SIFT_HLL_MAX_WIRE: u32 = 8 + 16384 * 6 / 8; // SIFT_HLL_HDR + SIFT_HLL_M * 6 / 8
const SIFT_KLL_MAX_WIRE: u32 = 65536;

#[inline]
fn is_int_dist_mode(mode: u8) -> bool {
    matches!(
        mode,
        SIFT_PDIST_I64_LIST
            | SIFT_PDIST_I64_DELTA
            | SIFT_PDIST_I64_FIXED
            | SIFT_PDIST_INLINE_I64
            | SIFT_PDIST_I64_DELTA_C
            | SIFT_PDIST_I64_COUNTED
    )
}

#[inline]
fn is_inline_dist_mode(mode: u8) -> bool {
    matches!(mode, SIFT_PDIST_INLINE_I64 | SIFT_PDIST_INLINE_U32)
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct MergeGroupKey {
    null_mask: u16,
    keys: [i64; SIFT_PREAGG_MAX_DIMS],
}

#[derive(Clone, Debug)]
struct MergedGroup {
    cell: PreaggCell,
    dists: Vec<DistinctSet>,
    sketches: Vec<SketchState>,
}

/// Stateful per-cube group merger replacing `MergeGroups` in `src/col/f2/preagg/merge.c`.
#[derive(Debug)]
pub struct MergeGroupsState {
    pub cd: PreaggCubeDesc,
    pub sketches: Vec<PreaggSketchSpec>,
    pub packed: bool,
    groups: Vec<MergedGroup>,
    index: HashMap<MergeGroupKey, usize>,
    approx_bytes: u64,
}

impl MergeGroupsState {
    pub fn new(cd: PreaggCubeDesc, sketches: Vec<PreaggSketchSpec>, packed: bool) -> Self {
        Self {
            cd,
            sketches,
            packed,
            groups: Vec::new(),
            index: HashMap::new(),
            approx_bytes: 0,
        }
    }

    pub fn reset(&mut self) {
        self.groups.clear();
        self.index.clear();
        self.approx_bytes = 0;
    }

    #[inline]
    pub fn ngroups(&self) -> u32 {
        self.groups.len() as u32
    }

    /// Merges all `ncells` AoS cells from `cells_raw` into `self`.
    /// Returns `Ok(true)` on success, `Ok(false)` on soft cap/validation fallback,
    /// or `Err(SiftError)` on corrupt distinct/sketch payload.
    #[allow(clippy::too_many_arguments)]
    pub fn merge_granule(
        &mut self,
        cells_raw: &[u8],
        ncells: usize,
        remap: &impl Fn(u16, u32) -> u32,
        dict_len: &impl Fn(u16) -> Option<u32>,
        read_sketch: &mut impl FnMut(u32, u32) -> Result<Vec<u8>, SiftError>,
        read_dist: &mut impl FnMut(PreaggDistRef) -> Result<Vec<u8>, SiftError>,
    ) -> Result<bool, SiftError> {
        let cell_size = self.cd.cell_size();
        if cell_size == 0 || cells_raw.len() < ncells * cell_size {
            return Ok(false);
        }
        let max_groups = (SIFT_PAG_AGG_CAP / cell_size as u64) as usize;
        let ndims = usize::from(self.cd.ndims);
        let nd = self.cd.cell_ndist();
        let nsk = usize::from(self.cd.nsketches);

        for i in 0..ncells {
            let slice = &cells_raw[i * cell_size..(i + 1) * cell_size];
            let Ok(mut cell) = PreaggCell::decode_aos(&self.cd, WireLayout::Compact, slice) else {
                return Ok(false);
            };
            let mut key = cell.hdr.keys;
            for (d, kslot) in key.iter_mut().enumerate().take(SIFT_PREAGG_MAX_DIMS) {
                if d >= ndims || (cell.hdr.dim_null_mask & (1u16 << d)) != 0 {
                    *kslot = 0;
                } else if self.cd.dim_kind_at(d).is_some_and(DimKind::is_dict) {
                    let leaf = self.cd.dim_leaf[d];
                    let mapped = remap(leaf, *kslot as u32);
                    let Some(dlen) = dict_len(leaf) else {
                        return Ok(false);
                    };
                    if mapped >= dlen {
                        return Ok(false);
                    }
                    *kslot = i64::from(mapped);
                }
            }
            cell.hdr.keys = key;

            let gkey = MergeGroupKey {
                null_mask: cell.hdr.dim_null_mask,
                keys: key,
            };
            let gid = if let Some(&existing) = self.index.get(&gkey) {
                if !merge_cell(&self.cd, &mut self.groups[existing].cell, &cell) {
                    return Ok(false);
                }
                existing
            } else {
                if self.groups.len() >= max_groups {
                    return Ok(false);
                }
                let id = self.groups.len();
                self.groups.push(MergedGroup {
                    cell: cell.clone(),
                    dists: vec![DistinctSet::new(self.packed); nd],
                    sketches: vec![SketchState::Empty; nsk],
                });
                self.index.insert(gkey, id);
                self.approx_bytes = self
                    .approx_bytes
                    .saturating_add((cell_size + 96 + nd * 32 + nsk * 32) as u64);
                if self.approx_bytes > SIFT_PAG_AGG_CAP {
                    return Ok(false);
                }
                id
            };

            let grp = &mut self.groups[gid];
            for s in 0..nsk {
                let sref = cell.sketches[s];
                if sref.len == 0 {
                    continue;
                }
                let sp = &self.sketches[s];
                let max_len = if SketchKind::from_u16(sp.kind).is_some_and(SketchKind::is_kll) {
                    SIFT_KLL_MAX_WIRE
                } else {
                    SIFT_HLL_MAX_WIRE
                };
                if sref.len > max_len {
                    return Ok(false);
                }
                let blob = read_sketch(sref.off, sref.len)?;
                let was_empty = matches!(grp.sketches[s], SketchState::Empty);
                if grp.sketches[s].merge_blob(sp, &blob).is_err() {
                    return Ok(false);
                }
                if was_empty {
                    self.approx_bytes = self.approx_bytes.saturating_add(blob.len() as u64 + 256);
                    if self.approx_bytes > SIFT_PAG_AGG_CAP {
                        return Ok(false);
                    }
                }
            }

            for d in 0..nd {
                let d_idx = if self.cd.bin_meas != 0 {
                    d / (SIFT_PAG_NBINS + 1)
                } else {
                    d
                };
                let leaf = self.cd.dist_leaf[d_idx];
                let dref = cell.dists[d];
                let set = &mut grp.dists[d];
                set.packed = self.packed;
                let before = set.entry_count();
                if !merge_one_distinct(set, dref, leaf, remap, dict_len(leaf), read_dist)? {
                    return Ok(false);
                }
                if set.entry_count() > before {
                    let delta = (set.entry_count() - before) as u64;
                    self.approx_bytes = self.approx_bytes.saturating_add(delta * 16);
                    if self.approx_bytes > SIFT_PAG_AGG_CAP {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Flushes sidecars, sorts accumulated groups canonically, appends AoS cells to `cells_out`
    /// and sidecar blobs to `dist_out`, and clears the accumulator.
    /// Returns `Some(ngroups)` or `None` if `SIFT_PAG_AGG_CAP` is exceeded.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_groups(
        &mut self,
        dict_len: &impl Fn(u16) -> Option<u32>,
        existing_cells_len: u64,
        existing_dist_len: u64,
        cells_out: &mut Vec<u8>,
        dist_out: &mut Vec<u8>,
    ) -> Option<u32> {
        let cell_size = self.cd.cell_size() as u64;
        let groups_bytes = (self.groups.len() as u64) * cell_size;
        let nd = self.cd.cell_ndist();
        let nsk = usize::from(self.cd.nsketches);
        let mut local_dist = Vec::new();
        let dist_base = existing_dist_len as u32;

        for grp in &mut self.groups {
            for s in 0..nsk {
                let mut sref = grp.sketches[s].write_to(&mut local_dist);
                if sref.len > 0 {
                    sref.off = sref.off.wrapping_add(dist_base);
                }
                grp.cell.sketches[s] = sref;
                if existing_dist_len + local_dist.len() as u64 + existing_cells_len + groups_bytes
                    > SIFT_PAG_AGG_CAP
                {
                    return None;
                }
            }
            grp.cell.hdr.flags &= !SIFT_PGRP_DIST_OVERFLOW;
            for d in 0..nd {
                let d_idx = if self.cd.bin_meas != 0 {
                    d / (SIFT_PAG_NBINS + 1)
                } else {
                    d
                };
                let leaf = self.cd.dist_leaf[d_idx];
                let mut dref = grp.dists[d].write_to(&mut local_dist, dict_len(leaf));
                if dref.mode == SIFT_PDIST_OVERFLOW {
                    grp.cell.hdr.flags |= SIFT_PGRP_DIST_OVERFLOW;
                }
                if !is_inline_dist_mode(dref.base_mode()) {
                    dref.off = dref.off.wrapping_add(dist_base);
                }
                grp.cell.dists[d] = dref;
                if existing_dist_len + local_dist.len() as u64 + existing_cells_len + groups_bytes
                    > SIFT_PAG_AGG_CAP
                {
                    return None;
                }
            }
        }

        if self.groups.len() > 1 {
            self.groups.sort_by(|a, b| {
                key_cmp(
                    a.cell.hdr.dim_null_mask,
                    &a.cell.hdr.keys,
                    b.cell.hdr.dim_null_mask,
                    &b.cell.hdr.keys,
                    SIFT_PREAGG_MAX_DIMS,
                )
            });
        }
        let ng = self.groups.len() as u32;
        for grp in &self.groups {
            grp.cell
                .encode_aos_into(&self.cd, WireLayout::Compact, cells_out);
        }
        dist_out.extend_from_slice(&local_dist);
        self.reset();
        Some(ng)
    }
}

fn merge_one_distinct(
    set: &mut DistinctSet,
    dref: PreaggDistRef,
    leaf: u16,
    remap: &impl Fn(u16, u32) -> u32,
    dict_len: Option<u32>,
    read_dist: &mut impl FnMut(PreaggDistRef) -> Result<Vec<u8>, SiftError>,
) -> Result<bool, SiftError> {
    let mode = dref.base_mode();
    if mode == SIFT_PDIST_EMPTY {
        return Ok(true);
    }
    if mode == SIFT_PDIST_OVERFLOW {
        set.overflow = true;
    }
    if set.overflow {
        return Ok(true);
    }
    let is_int = is_int_dist_mode(mode);
    if (!is_int
        && mode != SIFT_PDIST_DICT_BM
        && mode != SIFT_PDIST_U32_LIST
        && mode != SIFT_PDIST_INLINE_U32)
        || dict_len.is_none() != is_int
        || (dref.len == 0 && !is_inline_dist_mode(mode))
        || (mode == SIFT_PDIST_U32_LIST && !dref.len.is_multiple_of(4))
    {
        return Ok(false);
    }
    if mode == SIFT_PDIST_INLINE_U32 {
        set.add_dict_code(remap(leaf, dref.off), dict_len.unwrap_or(0));
        return Ok(true);
    }
    let bytes = if dref.len > 0 {
        read_dist(dref)?
    } else {
        Vec::new()
    };
    if is_int {
        let pairs = decode_int_distinct(&dref, &bytes)
            .map_err(|_| corrupt("Invalid packed set of distinct values."))?;
        for (val, mult) in pairs {
            if mult != 0 {
                set.add_i64(val, mult);
            }
        }
    } else if mode == SIFT_PDIST_DICT_BM {
        let dlen = dict_len.unwrap_or(0);
        for (byte_i, &b) in bytes.iter().enumerate() {
            let mut bits = u32::from(b);
            while bits != 0 {
                let tz = bits.trailing_zeros();
                set.add_dict_code(remap(leaf, (byte_i as u32) * 8 + tz), dlen);
                bits &= bits - 1;
            }
        }
    } else {
        let dlen = dict_len.unwrap_or(0);
        for chunk in bytes.chunks_exact(4) {
            let code = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            set.add_dict_code(remap(leaf, code), dlen);
        }
    }
    Ok(true)
}

/// Filters live cells after DV subtraction and repacks distinct sidecars into `dist_out`
/// (`sift_preagg_dv_subtract_section` tail loop in `src/col/f2/preagg/merge_subtract.c`).
pub fn pack_subtracted_cells(
    cd: &PreaggCubeDesc,
    cells_raw: &[u8],
    ncells: usize,
    existing_dist_len: u32,
    read_dist: &mut impl FnMut(PreaggDistRef) -> Result<Vec<u8>, SiftError>,
    cells_out: &mut Vec<u8>,
    dist_out: &mut Vec<u8>,
) -> Result<Option<(u32, u8)>, SiftError> {
    let cell_size = cd.cell_size();
    if cell_size == 0 || cells_raw.len() < ncells * cell_size {
        return Ok(None);
    }
    let nd = cd.cell_ndist();
    let mut new_flags = cd.flags & !SIFT_PCUBE_NULL_GROUPS;
    let mut nlive = 0u32;
    let mut dist_cur = existing_dist_len;

    for i in 0..ncells {
        let slice = &cells_raw[i * cell_size..(i + 1) * cell_size];
        let Ok(mut cell) = PreaggCell::decode_aos(cd, WireLayout::Compact, slice) else {
            return Ok(None);
        };
        if cell.hdr.row_count == 0 {
            continue;
        }
        if cell.hdr.dim_null_mask != 0 {
            new_flags |= SIFT_PCUBE_NULL_GROUPS;
        }
        cell.hdr.flags &= !SIFT_PGRP_DIST_OVERFLOW;
        for d in 0..nd {
            let r = &mut cell.dists[d];
            let mode = r.base_mode();
            if (r.mode & SIFT_PDIST_SAT_TOUCHED) != 0 {
                return Ok(None);
            }
            if is_inline_dist_mode(mode) {
                r.mode = mode;
            } else if mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || r.len == 0 {
                r.off = dist_cur;
                r.len = 0;
                r.mode = mode;
                if mode == SIFT_PDIST_OVERFLOW {
                    cell.hdr.flags |= SIFT_PGRP_DIST_OVERFLOW;
                }
            } else {
                let dbytes = read_dist(*r)?;
                let off = dist_cur;
                dist_out.extend_from_slice(&dbytes);
                dist_cur = dist_cur.wrapping_add(dbytes.len() as u32);
                r.off = off;
                r.mode = mode;
            }
        }
        cell.encode_aos_into(cd, WireLayout::Compact, cells_out);
        nlive += 1;
    }
    Ok(Some((nlive, new_flags)))
}
