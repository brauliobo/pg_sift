//! `SEC_PREAGG_FAMILY_META` (`"PAFM"` ver 1/2) and `SEC_PREAGG_CELL_COUNTS` (`"PACC"` v1).

use sift_host::SiftError;

use crate::assemble::gran_cell_count;
use crate::spec::{
    SIFT_CFAM_DICT_BASE_REF, SIFT_CFAM_DICT_IMAGE32, SIFT_CFAM_DICT_OWN,
    SIFT_PAG_CELL_COUNTS_MAGIC, SIFT_PAG_CELL_COUNTS_VERSION, SIFT_PAG_FAMILY_META_MAGIC,
    SIFT_PAG_FAMILY_META_VERSION, SIFT_PAG_FAMILY_META_VERSION_1, cube_cal_transforms,
    cube_dims_hash, cube_state_caps, trunc_refines, trunc_stride,
};
use crate::wire::{
    DimKind, PreaggCubeDesc, PreaggSecHdr, PreaggSketchSpec, SIFT_PREAGG_MAGIC,
    SIFT_PREAGG_MAX_CUBES, Span, corrupt, detect_wire_layout, maxalign_u64,
};

/// 32-byte `SEC_PREAGG_FAMILY_META` header (`SiftPreaggFamilyMetaHdr`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggFamilyMetaHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub grain: u8,
    pub pad0: u8,
    pub ncond_preds: u16,
    pub flags: u32,
    pub predicate_hash: u64,
    pub total_stream_bytes: u64,
}

impl PreaggFamilyMetaHdr {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        Ok(Self {
            magic: sp.read_u32_le().ok_or_else(|| corrupt("family meta hdr"))?,
            version: sp.read_u16_le().ok_or_else(|| corrupt("family meta hdr"))?,
            ncubes: sp.read_u16_le().ok_or_else(|| corrupt("family meta hdr"))?,
            grain: sp.read_u8().ok_or_else(|| corrupt("family meta hdr"))?,
            pad0: sp.read_u8().ok_or_else(|| corrupt("family meta hdr"))?,
            ncond_preds: sp.read_u16_le().ok_or_else(|| corrupt("family meta hdr"))?,
            flags: sp.read_u32_le().ok_or_else(|| corrupt("family meta hdr"))?,
            predicate_hash: sp.read_u64_le().ok_or_else(|| corrupt("family meta hdr"))?,
            total_stream_bytes: sp.read_u64_le().ok_or_else(|| corrupt("family meta hdr"))?,
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.ncubes.to_le_bytes());
        out.push(self.grain);
        out.push(self.pad0);
        out.extend_from_slice(&self.ncond_preds.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.predicate_hash.to_le_bytes());
        out.extend_from_slice(&self.total_stream_bytes.to_le_bytes());
    }
}

/// 72-byte per-cube family metadata (`SiftPreaggCubeMeta`, v1 prefix 56 B).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggCubeMeta {
    pub cube_idx: u8,
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub nsketches: u8,
    pub cube_flags: u8,
    pub cal_transforms: u16,
    pub dict_domains: u16,
    pub ncond_streams: u16,
    pub state_caps: u32,
    pub dims_hash: u64,
    pub predicate_hash: u64,
    pub cell_count: u64,
    pub stream_bytes: u64,
    pub block_count: u32,
    pub avg_cells_per_gran: u32,
    pub elem_count: u64,
    pub member_row_count: u64,
}

impl PreaggCubeMeta {
    pub const VER1_WIRE_SIZE: usize = 56;
    pub const WIRE_SIZE: usize = 72;

    pub fn decode(bytes: &[u8], version: u16) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        let mut cm = Self {
            cube_idx: sp.read_u8().ok_or_else(|| corrupt("cube meta"))?,
            ndims: sp.read_u8().ok_or_else(|| corrupt("cube meta"))?,
            nmeasures: sp.read_u8().ok_or_else(|| corrupt("cube meta"))?,
            ndistinct: sp.read_u8().ok_or_else(|| corrupt("cube meta"))?,
            nsketches: sp.read_u8().ok_or_else(|| corrupt("cube meta"))?,
            cube_flags: sp.read_u8().ok_or_else(|| corrupt("cube meta"))?,
            cal_transforms: sp.read_u16_le().ok_or_else(|| corrupt("cube meta"))?,
            dict_domains: sp.read_u16_le().ok_or_else(|| corrupt("cube meta"))?,
            ncond_streams: sp.read_u16_le().ok_or_else(|| corrupt("cube meta"))?,
            state_caps: sp.read_u32_le().ok_or_else(|| corrupt("cube meta"))?,
            dims_hash: sp.read_u64_le().ok_or_else(|| corrupt("cube meta"))?,
            predicate_hash: sp.read_u64_le().ok_or_else(|| corrupt("cube meta"))?,
            cell_count: sp.read_u64_le().ok_or_else(|| corrupt("cube meta"))?,
            stream_bytes: sp.read_u64_le().ok_or_else(|| corrupt("cube meta"))?,
            block_count: sp.read_u32_le().ok_or_else(|| corrupt("cube meta"))?,
            avg_cells_per_gran: sp.read_u32_le().ok_or_else(|| corrupt("cube meta"))?,
            elem_count: 0,
            member_row_count: 0,
        };
        if version >= SIFT_PAG_FAMILY_META_VERSION {
            cm.elem_count = sp.read_u64_le().ok_or_else(|| corrupt("cube meta"))?;
            cm.member_row_count = sp.read_u64_le().ok_or_else(|| corrupt("cube meta"))?;
        }
        Ok(cm)
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.push(self.cube_idx);
        out.push(self.ndims);
        out.push(self.nmeasures);
        out.push(self.ndistinct);
        out.push(self.nsketches);
        out.push(self.cube_flags);
        out.extend_from_slice(&self.cal_transforms.to_le_bytes());
        out.extend_from_slice(&self.dict_domains.to_le_bytes());
        out.extend_from_slice(&self.ncond_streams.to_le_bytes());
        out.extend_from_slice(&self.state_caps.to_le_bytes());
        out.extend_from_slice(&self.dims_hash.to_le_bytes());
        out.extend_from_slice(&self.predicate_hash.to_le_bytes());
        out.extend_from_slice(&self.cell_count.to_le_bytes());
        out.extend_from_slice(&self.stream_bytes.to_le_bytes());
        out.extend_from_slice(&self.block_count.to_le_bytes());
        out.extend_from_slice(&self.avg_cells_per_gran.to_le_bytes());
        out.extend_from_slice(&self.elem_count.to_le_bytes());
        out.extend_from_slice(&self.member_row_count.to_le_bytes());
    }

    #[inline]
    pub fn row_elems(&self) -> f64 {
        if self.elem_count > 0 && self.member_row_count > 0 {
            self.elem_count as f64 / self.member_row_count as f64
        } else {
            0.0
        }
    }
}

/// Decoded `SEC_PREAGG_FAMILY_META` payload (`SiftPreaggFamilyMeta`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggFamilyMeta {
    pub hdr: PreaggFamilyMetaHdr,
    pub cubes: Vec<PreaggCubeMeta>,
}

impl PreaggFamilyMeta {
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let hdr = PreaggFamilyMetaHdr::decode(bytes)?;
        if hdr.magic != SIFT_PAG_FAMILY_META_MAGIC
            || (hdr.version != SIFT_PAG_FAMILY_META_VERSION_1
                && hdr.version != SIFT_PAG_FAMILY_META_VERSION)
            || hdr.ncubes == 0
            || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
        {
            return Err(corrupt("invalid family meta header"));
        }
        let csize = if hdr.version == SIFT_PAG_FAMILY_META_VERSION_1 {
            PreaggCubeMeta::VER1_WIRE_SIZE
        } else {
            PreaggCubeMeta::WIRE_SIZE
        };
        let expected = PreaggFamilyMetaHdr::WIRE_SIZE + usize::from(hdr.ncubes) * csize;
        if bytes.len() != expected {
            return Err(corrupt("family meta length mismatch"));
        }
        let mut cubes = Vec::with_capacity(usize::from(hdr.ncubes));
        for k in 0..usize::from(hdr.ncubes) {
            let off = PreaggFamilyMetaHdr::WIRE_SIZE + k * csize;
            cubes.push(PreaggCubeMeta::decode(
                &bytes[off..off + csize],
                hdr.version,
            )?);
        }
        Ok(Self { hdr, cubes })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            PreaggFamilyMetaHdr::WIRE_SIZE + self.cubes.len() * PreaggCubeMeta::WIRE_SIZE,
        );
        self.hdr.encode_into(&mut out);
        for c in &self.cubes {
            c.encode_into(&mut out);
        }
        out
    }

    /// Picks the lowest-cost cube in the family whose dimensions cover `required_dims`
    /// and whose `state_caps` satisfy `required_caps`.
    pub fn match_best_cube(
        &self,
        cube_descs: &[PreaggCubeDesc],
        required_dims: &[(u16, DimKind)],
        required_caps: u32,
        route: &PreaggRouteInput,
    ) -> Option<usize> {
        let mut best: Option<(usize, f64)> = None;
        for (k, cm) in self.cubes.iter().enumerate() {
            if (cm.state_caps & required_caps) != required_caps {
                continue;
            }
            let Some(cd) = cube_descs.get(k) else {
                continue;
            };
            let dims_ok = required_dims.iter().all(|&(leaf, kind)| {
                (0..usize::from(cd.ndims)).any(|d| {
                    cd.dim_leaf[d] == leaf
                        && (cd.dim_kind[d] == kind as u8
                            || cd.dim_kind_at(d).is_some_and(|src_k| {
                                let s = trunc_stride(src_k);
                                let t = trunc_stride(kind);
                                s != 0 && t != 0 && trunc_refines(s, t)
                            }))
                })
            });
            if !dims_ok {
                continue;
            }
            let cost = cube_route_cost(cm, route);
            if best.is_none_or(|(_, bc)| cost < bc) {
                best = Some((k, cost));
            }
        }
        best.map(|(k, _)| k)
    }
}

/// Cost model inputs (`SiftPreaggRouteInput`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PreaggRouteInput {
    pub selectivity: f64,
    pub groups: f64,
    pub uncovered_rows: f64,
    pub granule_grain: bool,
    pub has_scope: bool,
    pub has_lookup: bool,
    pub uncovered_preds: usize,
}

/// Unified cube routing cost estimator (`sift_preagg_cube_route_cost`).
pub fn cube_route_cost(cm: &PreaggCubeMeta, input: &PreaggRouteInput) -> f64 {
    let sel = input.selectivity.clamp(0.0, 1.0);
    let cells = (cm.cell_count as f64) * sel;
    let blocks = (cm.block_count as f64) * sel;
    let io_cost = blocks * 1.0;
    let cpu_cost = cells * (0.01 + 0.002 * f64::from(cm.ndims) + 0.003 * f64::from(cm.nmeasures));
    let group_cost = input.groups * 0.005;
    let uncovered_cost = input.uncovered_rows * 0.05;
    let penalty = (input.uncovered_preds as f64) * cells * 0.002
        + if input.has_scope { cells * 0.001 } else { 0.0 }
        + if input.has_lookup { cells * 0.001 } else { 0.0 };
    io_cost + cpu_cost + group_cost + uncovered_cost + penalty
}

/// 16-byte `SEC_PREAGG_CELL_COUNTS` header (`SiftPreaggCellCountsHdr`, `"PACC"` v1).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggCellCountsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
}

impl PreaggCellCountsHdr {
    pub const WIRE_SIZE: usize = 16;
}

/// 8-byte per-(cube, granule) exact cell count entry (`SiftPreaggGranCount`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggGranCount {
    pub ncells: u32,
    pub min_block_cells: u16,
    pub prunable_dim_mask: u16,
}

impl PreaggGranCount {
    pub const WIRE_SIZE: usize = 8;
}

/// Decoded `SEC_PREAGG_CELL_COUNTS` section (`SiftPreaggCellCounts`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggCellCounts {
    pub hdr: PreaggCellCountsHdr,
    pub entries: Vec<PreaggGranCount>,
}

impl PreaggCellCounts {
    pub fn get(&self, cube: usize, granule: u32) -> Option<PreaggGranCount> {
        if cube >= usize::from(self.hdr.ncubes) || granule >= self.hdr.ngranules {
            return None;
        }
        let idx = cube * (self.hdr.ngranules as usize) + (granule as usize);
        self.entries.get(idx).copied()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            PreaggCellCountsHdr::WIRE_SIZE + self.entries.len() * PreaggGranCount::WIRE_SIZE,
        );
        out.extend_from_slice(&self.hdr.magic.to_le_bytes());
        out.extend_from_slice(&self.hdr.version.to_le_bytes());
        out.extend_from_slice(&self.hdr.ncubes.to_le_bytes());
        out.extend_from_slice(&self.hdr.ngranules.to_le_bytes());
        out.extend_from_slice(&self.hdr.flags.to_le_bytes());
        for e in &self.entries {
            out.extend_from_slice(&e.ncells.to_le_bytes());
            out.extend_from_slice(&e.min_block_cells.to_le_bytes());
            out.extend_from_slice(&e.prunable_dim_mask.to_le_bytes());
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < PreaggCellCountsHdr::WIRE_SIZE {
            return Err(corrupt("truncated cell counts header"));
        }
        let mut sp = Span::new(bytes);
        let hdr = PreaggCellCountsHdr {
            magic: sp.read_u32_le().ok_or_else(|| corrupt("cell counts"))?,
            version: sp.read_u16_le().ok_or_else(|| corrupt("cell counts"))?,
            ncubes: sp.read_u16_le().ok_or_else(|| corrupt("cell counts"))?,
            ngranules: sp.read_u32_le().ok_or_else(|| corrupt("cell counts"))?,
            flags: sp.read_u32_le().ok_or_else(|| corrupt("cell counts"))?,
        };
        if hdr.magic != SIFT_PAG_CELL_COUNTS_MAGIC
            || hdr.version != SIFT_PAG_CELL_COUNTS_VERSION
            || hdr.ncubes == 0
            || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
            || hdr.ngranules == 0
        {
            return Err(corrupt("invalid cell counts header"));
        }
        let nentries = usize::from(hdr.ncubes)
            .checked_mul(hdr.ngranules as usize)
            .ok_or_else(|| corrupt("cell counts overflow"))?;
        let expected = PreaggCellCountsHdr::WIRE_SIZE + nentries * PreaggGranCount::WIRE_SIZE;
        if bytes.len() != expected {
            return Err(corrupt("cell counts size mismatch"));
        }
        let mut entries = Vec::with_capacity(nentries);
        for _ in 0..nentries {
            entries.push(PreaggGranCount {
                ncells: sp.read_u32_le().ok_or_else(|| corrupt("cell counts"))?,
                min_block_cells: sp.read_u16_le().ok_or_else(|| corrupt("cell counts"))?,
                prunable_dim_mask: sp.read_u16_le().ok_or_else(|| corrupt("cell counts"))?,
            });
        }
        Ok(Self { hdr, entries })
    }

    /// Validates `self` against a `PAG2` section buffer (`sift_preagg_cell_counts_validate`).
    pub fn validate_against_pag(&self, pag_sec: &[u8]) -> Result<(), SiftError> {
        let phdr = PreaggSecHdr::decode(pag_sec)?;
        if phdr.magic != SIFT_PREAGG_MAGIC
            || phdr.ncubes != self.hdr.ncubes
            || phdr.ngranules != self.hdr.ngranules
        {
            return Err(corrupt("cell counts header does not match PAG2"));
        }
        Ok(())
    }
}

/// Computes `SEC_PREAGG_FAMILY_META` bytes from an assembled `PAG2` section (`sift_preagg_family_meta_serialize`).
pub fn serialize_family_meta(
    pag_sec: &[u8],
    grain: u8,
    dict_domains: u16,
    predicate_hash: u64,
    ncond_preds: u16,
    cube_elems: Option<&[u64]>,
    member_rows: u64,
) -> Result<PreaggFamilyMeta, SiftError> {
    let hdr = PreaggSecHdr::decode(pag_sec)?;
    let layout = detect_wire_layout(pag_sec)?;
    let ncubes = usize::from(hdr.ncubes);
    let cd_size = layout.cube_desc_wire_size();
    let slen = pag_sec.len() as u64;
    let dist_bytes = if hdr.dist_off > 0 && hdr.dist_off < slen {
        slen - hdr.dist_off
    } else {
        0
    };
    let mut descs = Vec::with_capacity(ncubes);
    let mut total_dist_cubes = 0u64;
    for k in 0..ncubes {
        let off = hdr.cubes_off as usize + k * cd_size;
        if off + cd_size > pag_sec.len() {
            return Err(corrupt("truncated cube desc in family meta"));
        }
        let cd = PreaggCubeDesc::decode(layout, &pag_sec[off..off + cd_size])?;
        if cd.ndistinct > 0 || cd.nsketches > 0 {
            total_dist_cubes += 1;
        }
        descs.push(cd);
    }

    let mut cubes = Vec::with_capacity(ncubes);
    let mut total_stream_bytes = 0u64;
    for (k, cd) in descs.iter().enumerate() {
        let dir_bytes = (u64::from(hdr.ngranules) + 1) * 4;
        let (cell_count, cells_bytes) =
            crate::wire::cube::cube_dir_totals(cd, layout, pag_sec, hdr.ngranules);
        let dist_share = if (cd.ndistinct > 0 || cd.nsketches > 0) && total_dist_cubes > 0 {
            dist_bytes / total_dist_cubes
        } else {
            0
        };
        let stream_bytes = maxalign_u64(dir_bytes)
            + u64::from(cd.nsketches) * (PreaggSketchSpec::WIRE_SIZE as u64)
            + cells_bytes
            + dist_share;
        total_stream_bytes += stream_bytes;

        let mut c_dom = 0u16;
        for d in 0..usize::from(cd.ndims) {
            match cd.dim_kind_at(d) {
                Some(DimKind::Dict32) => {
                    c_dom |= dict_domains & (SIFT_CFAM_DICT_BASE_REF | SIFT_CFAM_DICT_OWN);
                }
                Some(DimKind::Image32) => {
                    c_dom |= SIFT_CFAM_DICT_IMAGE32 | SIFT_CFAM_DICT_OWN;
                }
                _ => {}
            }
        }
        let elem_count = cube_elems.and_then(|e| e.get(k).copied()).unwrap_or(0);
        cubes.push(PreaggCubeMeta {
            cube_idx: k as u8,
            ndims: cd.ndims,
            nmeasures: cd.nmeasures,
            ndistinct: cd.ndistinct,
            nsketches: cd.nsketches,
            cube_flags: cd.flags,
            cal_transforms: cube_cal_transforms(cd),
            dict_domains: c_dom,
            ncond_streams: ncond_preds,
            state_caps: cube_state_caps(cd, hdr.flags, ncond_preds),
            dims_hash: cube_dims_hash(cd),
            predicate_hash,
            cell_count,
            stream_bytes,
            block_count: stream_bytes.div_ceil(8192) as u32,
            avg_cells_per_gran: if hdr.ngranules > 0 {
                cell_count.div_ceil(u64::from(hdr.ngranules)) as u32
            } else {
                0
            },
            elem_count,
            member_row_count: if elem_count > 0 { member_rows } else { 0 },
        });
    }

    Ok(PreaggFamilyMeta {
        hdr: PreaggFamilyMetaHdr {
            magic: SIFT_PAG_FAMILY_META_MAGIC,
            version: SIFT_PAG_FAMILY_META_VERSION,
            ncubes: hdr.ncubes,
            grain,
            pad0: 0,
            ncond_preds,
            flags: 0,
            predicate_hash,
            total_stream_bytes,
        },
        cubes,
    })
}

/// Serializes `SEC_PREAGG_CELL_COUNTS` from an assembled `PAG2` section (`sift_preagg_cell_counts_serialize`).
pub fn serialize_cell_counts(pag_sec: &[u8]) -> Result<PreaggCellCounts, SiftError> {
    let hdr = PreaggSecHdr::decode(pag_sec)?;
    let layout = detect_wire_layout(pag_sec)?;
    if hdr.ngranules == 0 {
        return Err(corrupt("zero granules in PAG2"));
    }
    let ncubes = usize::from(hdr.ncubes);
    let ng = hdr.ngranules as usize;
    let cd_size = layout.cube_desc_wire_size();
    let mut entries = Vec::with_capacity(ncubes * ng);
    for k in 0..ncubes {
        let off = hdr.cubes_off as usize + k * cd_size;
        let cd = PreaggCubeDesc::decode(layout, &pag_sec[off..off + cd_size])?;
        let dir_off = cd.gran_dir_off as usize;
        let dir_bytes = (ng + 1) * 4;
        if dir_off + dir_bytes > pag_sec.len() {
            return Err(corrupt("truncated granule dir in cell counts"));
        }
        for g in 0..ng {
            let p = dir_off + g * 4;
            let s0 =
                u32::from_le_bytes([pag_sec[p], pag_sec[p + 1], pag_sec[p + 2], pag_sec[p + 3]]);
            let s1 = u32::from_le_bytes([
                pag_sec[p + 4],
                pag_sec[p + 5],
                pag_sec[p + 6],
                pag_sec[p + 7],
            ]);
            entries.push(gran_cell_count(&cd, layout, pag_sec, [s0, s1])?);
        }
    }
    Ok(PreaggCellCounts {
        hdr: PreaggCellCountsHdr {
            magic: SIFT_PAG_CELL_COUNTS_MAGIC,
            version: SIFT_PAG_CELL_COUNTS_VERSION,
            ncubes: hdr.ncubes,
            ngranules: hdr.ngranules,
            flags: 0,
        },
        entries,
    })
}
