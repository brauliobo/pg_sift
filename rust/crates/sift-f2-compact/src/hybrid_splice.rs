//! Safe Rust pre-aggregate cell splicing, distinct-set remapping, and `SEC_DICTS`
//! assembly backing `src/col/f2/compact/hybrid_splice.c`.

use crate::lineage_codec::{RemappedDist, remap_distinct_bitmap, remap_distinct_u32_list};

pub(crate) const SIFT_DERIVED_LEAF_BASE: u16 = 0xFF00;
pub use sift_abi::format::SIFT_PDIM_DICT32;
pub(crate) const SIFT_PDIST_DICT_BM: u8 = 1;
pub(crate) const SIFT_PDIST_U32_LIST: u8 = 2;
pub(crate) const SIFT_PDIST_OVERFLOW: u8 = 4;
pub(crate) const SIFT_PDIST_INLINE_U32: u8 = 8;
pub(crate) const SIFT_PDIST_MODE_MASK: u8 = 0x0F;
pub(crate) const SIFT_PGRP_DIST_OVERFLOW: u8 = 1 << 0;
pub(crate) const SIFT_PAG_DIST_LIST_MAX: u32 = 64;
pub(crate) const SIFT_PAG_DIST_BM_BITS: u32 = 32_768;
pub(crate) const SIFT_PAG_NBINS: usize = 5;

/// Error kind returned by [`splice_cells_in_place`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SpliceCellErr {
    MissingDerivedCode,
    MissingDictCode { col: usize, code: u64, map_n: u32 },
    InvalidDistRange,
    MissingDistListCode,
    MissingDistBitmapCode,
}

/// Read-only cube metadata needed to remap dims and distinct refs in a cell slice.
#[derive(Copy, Clone, Debug)]
pub struct SpliceCubeInfo<'a> {
    pub cell_size: usize,
    pub ndims: usize,
    pub dim_kind: &'a [u8],
    pub dim_leaf: &'a [u16],
    pub ndist_refs: usize,
    pub bin_meas: u8,
    pub dist_leaf: &'a [u16],
}

/// Optional per-column remap lookup for one source part (`None` for rewritten granules).
#[derive(Debug)]
pub struct SpliceRemapCtx<'a> {
    pub ncols: usize,
    pub code_maps: &'a [Option<&'a [u32]>],
    pub map_identity: &'a [bool],
    pub derived_codes: [Option<&'a [u32]>; 2],
}

use sift_abi::bytes::{i64_at as read_i64_le, u16_at as read_u16_le, u32_at as read_u32_le};

#[derive(Debug)]
pub struct SpliceCellsInPlaceArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub cells_slice: &'a0 mut [u8],
    pub ncells: usize,
    pub cube: &'a1 SpliceCubeInfo<'a2>,
    pub src_sec: &'a3 [u8],
    pub src_dist_off: usize,
    pub dist_base_len: usize,
    pub dist_append: &'a4 mut Vec<u8>,
    pub remap: Option<&'a5 SpliceRemapCtx<'a6>>,
}
/// Remaps dictionary-coded dimension keys and copies/remaps distinct-set payloads for `ncells`
/// freshly appended cells (`cells_slice.len() == ncells * cube.cell_size`).
///
/// Mirrors `sift_hybrid_splice_cells` and `splice_rew_preagg_gran` in `hybrid_splice.c`.
pub fn splice_cells_in_place(
    SpliceCellsInPlaceArgs {
        cells_slice,
        ncells,
        cube,
        src_sec,
        src_dist_off,
        dist_base_len,
        dist_append,
        remap,
    }: SpliceCellsInPlaceArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SpliceCellErr> {
    let csize = cube.cell_size;
    if csize < 16 || cells_slice.len() < ncells.saturating_mul(csize) {
        return Err(SpliceCellErr::InvalidDistRange);
    }
    let dist_refs_off = csize.saturating_sub(cube.ndist_refs * 8);

    for ci in 0..ncells {
        let cell = &mut cells_slice[ci * csize..(ci + 1) * csize];
        if let Some(rc) = remap {
            let null_mask = read_u16_le(cell, 8);
            for d in 0..cube.ndims {
                if cube.dim_kind[d] != SIFT_PDIM_DICT32 || (null_mask & (1u16 << d)) != 0 {
                    continue;
                }
                let lc = cube.dim_leaf[d];
                let key_off = 16 + d * 8;
                let code = read_i64_le(cell, key_off) as u64;
                if lc >= SIFT_DERIVED_LEAF_BASE {
                    let idx = (lc - SIFT_DERIVED_LEAF_BASE) as usize;
                    let dmap = rc
                        .derived_codes
                        .get(idx)
                        .and_then(|o| *o)
                        .ok_or(SpliceCellErr::MissingDerivedCode)?;
                    if code >= dmap.len() as u64 {
                        return Err(SpliceCellErr::MissingDerivedCode);
                    }
                    let mapped = i64::from(dmap[code as usize]);
                    cell[key_off..key_off + 8].copy_from_slice(&mapped.to_le_bytes());
                } else if (lc as usize) < rc.ncols
                    && !rc.map_identity[lc as usize]
                    && let Some(cmap) = rc.code_maps[lc as usize]
                {
                    if code >= cmap.len() as u64 {
                        return Err(SpliceCellErr::MissingDictCode {
                            col: lc as usize,
                            code,
                            map_n: cmap.len() as u32,
                        });
                    }
                    let mapped = i64::from(cmap[code as usize]);
                    cell[key_off..key_off + 8].copy_from_slice(&mapped.to_le_bytes());
                }
            }
        }

        for d in 0..cube.ndist_refs {
            let roff = dist_refs_off + d * 8;
            let off = read_u32_le(cell, roff) as usize;
            let len = read_u16_le(cell, roff + 4) as usize;
            let mode = cell[roff + 6];

            let col_map: Option<(usize, &[u32])> = if let Some(rc) = remap {
                let di = if cube.bin_meas != 0 {
                    d / (SIFT_PAG_NBINS + 1)
                } else {
                    d
                };
                let lc = cube.dist_leaf[di] as usize;
                if lc < rc.ncols && !rc.map_identity[lc] {
                    rc.code_maps[lc].map(|m| (lc, m))
                } else {
                    None
                }
            } else {
                None
            };

            if mode == SIFT_PDIST_INLINE_U32 {
                if let Some((lc, cmap)) = col_map {
                    let code = off as u64;
                    if code >= cmap.len() as u64 {
                        return Err(SpliceCellErr::MissingDictCode {
                            col: lc,
                            code,
                            map_n: cmap.len() as u32,
                        });
                    }
                    cell[roff..roff + 4].copy_from_slice(&cmap[off].to_le_bytes());
                }
                continue;
            }
            if len == 0 {
                continue;
            }
            if src_dist_off == 0
                || src_dist_off > src_sec.len()
                || off
                    .checked_add(len)
                    .is_none_or(|e| e > src_sec.len() - src_dist_off)
                || ((mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_U32_LIST && !len.is_multiple_of(4))
            {
                return Err(SpliceCellErr::InvalidDistRange);
            }
            let src_bytes = &src_sec[src_dist_off + off..src_dist_off + off + len];
            let new_off = (dist_base_len + dist_append.len()) as u32;

            let Some((_, cmap)) = col_map else {
                cell[roff..roff + 4].copy_from_slice(&new_off.to_le_bytes());
                dist_append.extend_from_slice(src_bytes);
                continue;
            };
            if mode == SIFT_PDIST_U32_LIST {
                let remapped = remap_distinct_u32_list(src_bytes, cmap)
                    .ok_or(SpliceCellErr::MissingDistListCode)?;
                cell[roff..roff + 4].copy_from_slice(&new_off.to_le_bytes());
                dist_append.extend_from_slice(&remapped);
            } else if mode == SIFT_PDIST_DICT_BM {
                match remap_distinct_bitmap(
                    src_bytes,
                    cmap,
                    SIFT_PAG_DIST_LIST_MAX as usize,
                    SIFT_PAG_DIST_BM_BITS,
                )
                .ok_or(SpliceCellErr::MissingDistBitmapCode)?
                {
                    RemappedDist::U32List(buf) => {
                        cell[roff..roff + 4].copy_from_slice(&new_off.to_le_bytes());
                        cell[roff + 4..roff + 6].copy_from_slice(&(buf.len() as u16).to_le_bytes());
                        cell[roff + 6] = SIFT_PDIST_U32_LIST;
                        dist_append.extend_from_slice(&buf);
                    }
                    RemappedDist::DictBitmap(buf) => {
                        cell[roff..roff + 4].copy_from_slice(&new_off.to_le_bytes());
                        cell[roff + 4..roff + 6].copy_from_slice(&(buf.len() as u16).to_le_bytes());
                        cell[roff + 6] = SIFT_PDIST_DICT_BM;
                        dist_append.extend_from_slice(&buf);
                    }
                    RemappedDist::Overflow => {
                        cell[roff..roff + 4].copy_from_slice(&0u32.to_le_bytes());
                        cell[roff + 4..roff + 6].copy_from_slice(&0u16.to_le_bytes());
                        cell[roff + 6] = SIFT_PDIST_OVERFLOW;
                        cell[10] |= SIFT_PGRP_DIST_OVERFLOW;
                    }
                }
            } else {
                cell[roff..roff + 4].copy_from_slice(&new_off.to_le_bytes());
                dist_append.extend_from_slice(src_bytes);
            }
        }
    }
    Ok(())
}

const SIFT_PAG_BUDGET_PERCENT: u64 = 4;
const SIFT_PAG_EXPLICIT_PCT: u64 = 50;
const SIFT_PAG_EXPLICIT_SLACK: u64 = 16 << 20;
const SIFT_PAG_AGG_CAP: u64 = 64 << 20;

/// Safe Rust mirror of `SiftPreaggBudget` (`src/col/f2/preagg/v2.h`).
#[derive(Copy, Clone, Debug, Default)]
pub struct PreaggBudgetState {
    pub data: u64,
    pub elem_data: u64,
    pub used: [u64; 2],
    pub used_exempt: u64,
    pub slack: u64,
    pub cap: u64,
}

impl PreaggBudgetState {
    #[inline]
    pub const fn new(slack: u64) -> Self {
        Self {
            data: 0,
            elem_data: 0,
            used: [0, 0],
            used_exempt: 0,
            slack,
            cap: 0,
        }
    }

    #[inline]
    pub fn add_granule(&mut self, bytes: u64, nrows: u32, ncols: usize) {
        self.data = self.data.saturating_add(bytes.max(u64::from(nrows) * 8));
        self.elem_data = self
            .elem_data
            .saturating_add(bytes.max(u64::from(nrows) * (ncols.max(1) as u64) * 4));
    }

    #[inline]
    pub const fn fits(&self, elements: bool, bytes: u64) -> bool {
        let data = if elements && self.elem_data > self.data {
            self.elem_data
        } else {
            self.data
        };
        let slot = self.used[elements as usize];
        slot.saturating_add(bytes) <= (data / 100) * SIFT_PAG_BUDGET_PERCENT + self.slack
            && self.used[0]
                .saturating_add(self.used[1])
                .saturating_add(self.used_exempt)
                .saturating_add(bytes)
                <= SIFT_PAG_AGG_CAP
    }

    #[inline]
    pub const fn exempt_fits(&self, add_bytes: u64) -> bool {
        let scaled = (self.data / 100) * SIFT_PAG_EXPLICIT_PCT;
        let mut cap = if scaled > SIFT_PAG_EXPLICIT_SLACK {
            scaled
        } else {
            SIFT_PAG_EXPLICIT_SLACK
        };
        if cap > SIFT_PAG_AGG_CAP {
            cap = SIFT_PAG_AGG_CAP;
        }
        if self.cap != 0 && cap > self.cap {
            cap = self.cap;
        }
        self.used_exempt.saturating_add(add_bytes) <= cap
    }

    #[inline]
    pub fn record_use(&mut self, exempt: bool, elements: bool, bytes: u64) {
        if exempt {
            self.used_exempt = self.used_exempt.saturating_add(bytes);
        } else {
            self.used[elements as usize] = self.used[elements as usize].saturating_add(bytes);
        }
    }
}

/// Assembles a complete `SEC_DERIVED_LIST` (`DLST` v1) wire payload from its 168-byte header,
/// optional `where` SQL text, up to 2 serialized string dictionaries, and embedded `PAG2` payload
/// (`sift_derived_list_assemble` / `sift_hybrid_lookup_splice` in `hybrid_lookup.c`).
pub fn assemble_derived_list_wire(
    mut hdr: [u8; 168],
    where_bytes: Option<&[u8]>,
    dict_wires: &[&[u8]],
    pa_bytes: &[u8],
) -> Option<Vec<u8>> {
    hdr[132..156].fill(0);
    let mut out = Vec::with_capacity(
        168 + where_bytes.map_or(0, <[u8]>::len)
            + dict_wires.iter().map(|d| d.len() + 8).sum::<usize>()
            + pa_bytes.len()
            + 16,
    );
    out.extend_from_slice(&hdr);
    if let Some(w) = where_bytes {
        let off = u32::try_from(out.len()).ok()?;
        let len = u32::try_from(w.len()).ok()?;
        out.extend_from_slice(w);
        out[132..136].copy_from_slice(&off.to_le_bytes());
        out[136..140].copy_from_slice(&len.to_le_bytes());
    }
    for (d, dw) in dict_wires.iter().enumerate().take(2) {
        let pad = (8 - (out.len() & 7)) & 7;
        out.resize(out.len() + pad, 0);
        let off = u32::try_from(out.len()).ok()?;
        out.extend_from_slice(dw);
        let len = u32::try_from(dw.len()).ok()?;
        let o_off = 140 + d * 4;
        let l_off = 148 + d * 4;
        out[o_off..o_off + 4].copy_from_slice(&off.to_le_bytes());
        out[l_off..l_off + 4].copy_from_slice(&len.to_le_bytes());
    }
    if pa_bytes.len() as u64 >= u64::from(u32::MAX).saturating_sub(out.len() as u64 + 8) {
        return None;
    }
    let pad = (8 - (out.len() & 7)) & 7;
    out.resize(out.len() + pad, 0);
    let pa_off = u32::try_from(out.len()).ok()?;
    let pa_len = u32::try_from(pa_bytes.len()).ok()?;
    out.extend_from_slice(pa_bytes);
    out[156..160].copy_from_slice(&pa_off.to_le_bytes());
    out[160..164].copy_from_slice(&pa_len.to_le_bytes());
    Some(out)
}
