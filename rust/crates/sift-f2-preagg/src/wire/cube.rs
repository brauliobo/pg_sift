//! PAG2 cube descriptors, group headers, AoS cell layout, and wire layout detection.

use sift_host::SiftError;

use crate::soa_read::aos::{AosCellLayout, compact_aos::unpack_compact_cell_into_aos};

use super::{
    DimKind, MeasKind, PreaggBins, PreaggDistRef, PreaggElemEnum, PreaggMeasure, PreaggSecHdr,
    PreaggSketchRef, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT, SIFT_PCUBE_ROLLUP_ELIDED,
    SIFT_PREAGG_MAGIC, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST,
    SIFT_PREAGG_MAX_MEAS, SIFT_PREAGG_V2_MAX_DIMS, SIFT_PREAGG_V2_MAX_DIST,
    SIFT_PREAGG_V2_MAX_MEAS, Span, WireLayout, corrupt, maxalign_u64, version_is_legacy,
    version_is_soa, version_ok,
};

/// 152-byte cube descriptor (`SiftPreaggCubeDesc`) with v2 88-byte unpack/pack support.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PreaggCubeDesc {
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub flags: u8,
    pub gran_dir_off: u32,
    pub cells_off: u64,
    pub dim_leaf: [u16; SIFT_PREAGG_MAX_DIMS],
    pub dim_kind: [u8; SIFT_PREAGG_MAX_DIMS],
    pub meas_kind: [u8; SIFT_PREAGG_MAX_MEAS],
    pub meas_leaf: [u16; SIFT_PREAGG_MAX_MEAS],
    pub dist_leaf: [u16; SIFT_PREAGG_MAX_DIST],
    pub max_groups_per_gran: u32,
    pub bin_meas: u8,
    pub nsketches: u8,
    pub enum_leaf: u16,
    pub bin_cut: [f64; 2],
}

/// Reads little-endian `u32` at granule directory index `idx` starting at `gran_dir_off`.
#[inline]
pub(crate) fn read_gran_dir_u32(sec: &[u8], gran_dir_off: u32, idx: u32) -> u32 {
    let off = gran_dir_off as usize + (idx as usize) * 4;
    u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]])
}

/// Decodes a compact granule straight into `cd.cell_size()` AoS records inside the buffer
/// `alloc` returns for them, and returns the cell count. An empty wire never calls `alloc`.
pub fn compact_gran_unpack_into<'a>(
    cd: &PreaggCubeDesc,
    wire: &[u8],
    alloc: impl FnOnce(usize) -> Option<&'a mut [u8]>,
) -> Result<usize, SiftError> {
    if wire.is_empty() {
        return Ok(0);
    }
    let mut sp = Span::new(wire);
    let ncells = sp
        .read_varint32()
        .ok_or_else(|| corrupt("truncated compact granule count"))? as usize;
    if ncells == 0 || ncells > wire.len() {
        return Err(corrupt("invalid compact granule cell count"));
    }
    let layout = AosCellLayout::from_cube(cd);
    let total = ncells
        .checked_mul(layout.cell_size)
        .ok_or_else(|| corrupt("aos buffer size overflow"))?;
    let dst = alloc(total)
        .and_then(|buf| buf.get_mut(..total))
        .ok_or_else(|| corrupt("aos buffer allocation failed"))?;
    dst.fill(0);
    for cell in dst.chunks_exact_mut(layout.cell_size) {
        unpack_compact_cell_into_aos(cd, &layout, &mut sp, cell)
            .ok_or_else(|| corrupt("malformed compact cell record"))?;
    }
    if !sp.is_empty() {
        return Err(corrupt("trailing bytes in compact granule"));
    }
    Ok(ncells)
}

/// Counts total cells and byte span across a cube's granule directory.
pub fn cube_dir_totals(
    cd: &PreaggCubeDesc,
    layout: WireLayout,
    pag_sec: &[u8],
    ngranules: u32,
) -> (u64, u64) {
    let dir_bytes = (u64::from(ngranules) + 1) * 4;
    if u64::from(cd.gran_dir_off) + dir_bytes > pag_sec.len() as u64 {
        return (0, 0);
    }
    let last_val = read_gran_dir_u32(pag_sec, cd.gran_dir_off, ngranules);
    if !layout.is_byte_dir() {
        let cells = u64::from(last_val);
        return (cells, cells * (cd.wire_cell_size(layout) as u64));
    }
    let mut cell_count = 0u64;
    for g in 0..ngranules {
        let s0 = read_gran_dir_u32(pag_sec, cd.gran_dir_off, g);
        let s1 = read_gran_dir_u32(pag_sec, cd.gran_dir_off, g + 1);
        if let Ok(gc) = crate::assemble::gran_cell_count(cd, layout, pag_sec, [s0, s1]) {
            cell_count += u64::from(gc.ncells);
        }
    }
    (cell_count, u64::from(last_val))
}

impl PreaggCubeDesc {
    pub const V2_WIRE_SIZE: usize = 88;
    pub const WIRE_SIZE: usize = 152;

    pub fn decode(layout: WireLayout, bytes: &[u8]) -> Result<Self, SiftError> {
        match layout {
            WireLayout::LegacyV2 => Self::decode_v2(bytes),
            WireLayout::LegacyRc8 | WireLayout::Compact | WireLayout::Soa => Self::decode_v5(bytes),
        }
    }

    fn decode_desc_layout(
        bytes: &[u8],
        wire_size: usize,
        max_dims: usize,
        max_meas: usize,
        max_dist: usize,
        has_pad4: bool,
        tag: &str,
    ) -> Result<Self, SiftError> {
        if bytes.len() < wire_size {
            return Err(corrupt(if has_pad4 {
                "truncated v2 cube desc"
            } else {
                "truncated cube desc"
            }));
        }
        let mut sp = Span::new(bytes);
        let mut cd = Self {
            ndims: sp.read_u8().ok_or_else(|| corrupt(tag))?,
            nmeasures: sp.read_u8().ok_or_else(|| corrupt(tag))?,
            ndistinct: sp.read_u8().ok_or_else(|| corrupt(tag))?,
            flags: sp.read_u8().ok_or_else(|| corrupt(tag))?,
            gran_dir_off: sp.read_u32_le().ok_or_else(|| corrupt(tag))?,
            cells_off: sp.read_u64_le().ok_or_else(|| corrupt(tag))?,
            ..Self::default()
        };
        fn fill_u8(sp: &mut Span<'_>, dst: &mut [u8], tag: &str) -> Result<(), SiftError> {
            for slot in dst {
                *slot = sp.read_u8().ok_or_else(|| corrupt(tag))?;
            }
            Ok(())
        }
        fn fill_u16(sp: &mut Span<'_>, dst: &mut [u16], tag: &str) -> Result<(), SiftError> {
            for slot in dst {
                *slot = sp.read_u16_le().ok_or_else(|| corrupt(tag))?;
            }
            Ok(())
        }
        fill_u16(&mut sp, &mut cd.dim_leaf[..max_dims], tag)?;
        fill_u8(&mut sp, &mut cd.dim_kind[..max_dims], tag)?;
        fill_u8(&mut sp, &mut cd.meas_kind[..max_meas], tag)?;
        fill_u16(&mut sp, &mut cd.meas_leaf[..max_meas], tag)?;
        fill_u16(&mut sp, &mut cd.dist_leaf[..max_dist], tag)?;
        cd.max_groups_per_gran = sp.read_u32_le().ok_or_else(|| corrupt(tag))?;
        cd.bin_meas = sp.read_u8().ok_or_else(|| corrupt(tag))?;
        cd.nsketches = sp.read_u8().ok_or_else(|| corrupt(tag))?;
        cd.enum_leaf = sp.read_u16_le().ok_or_else(|| corrupt(tag))?;
        if has_pad4 {
            let _pad = sp.take(4).ok_or_else(|| corrupt(tag))?;
        }
        cd.bin_cut[0] = sp.read_f64_le().ok_or_else(|| corrupt(tag))?;
        cd.bin_cut[1] = sp.read_f64_le().ok_or_else(|| corrupt(tag))?;
        Ok(cd)
    }

    pub fn decode_v2(bytes: &[u8]) -> Result<Self, SiftError> {
        Self::decode_desc_layout(
            bytes,
            Self::V2_WIRE_SIZE,
            SIFT_PREAGG_V2_MAX_DIMS,
            SIFT_PREAGG_V2_MAX_MEAS,
            SIFT_PREAGG_V2_MAX_DIST,
            true,
            "v2 cube",
        )
    }

    pub fn decode_v5(bytes: &[u8]) -> Result<Self, SiftError> {
        Self::decode_desc_layout(
            bytes,
            Self::WIRE_SIZE,
            SIFT_PREAGG_MAX_DIMS,
            SIFT_PREAGG_MAX_MEAS,
            SIFT_PREAGG_MAX_DIST,
            false,
            "cube",
        )
    }

    pub fn encode_v2_into(&self, out: &mut Vec<u8>) {
        out.push(self.ndims);
        out.push(self.nmeasures);
        out.push(self.ndistinct);
        out.push(self.flags);
        out.extend_from_slice(&self.gran_dir_off.to_le_bytes());
        out.extend_from_slice(&self.cells_off.to_le_bytes());
        for &v in self.dim_leaf.iter().take(SIFT_PREAGG_V2_MAX_DIMS) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.dim_kind[..SIFT_PREAGG_V2_MAX_DIMS]);
        out.extend_from_slice(&self.meas_kind[..SIFT_PREAGG_V2_MAX_MEAS]);
        for &v in self.meas_leaf.iter().take(SIFT_PREAGG_V2_MAX_MEAS) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in self.dist_leaf.iter().take(SIFT_PREAGG_V2_MAX_DIST) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.max_groups_per_gran.to_le_bytes());
        out.push(self.bin_meas);
        out.push(self.nsketches);
        out.extend_from_slice(&self.enum_leaf.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&self.bin_cut[0].to_bits().to_le_bytes());
        out.extend_from_slice(&self.bin_cut[1].to_bits().to_le_bytes());
    }

    pub fn encode_v5_into(&self, out: &mut Vec<u8>) {
        out.push(self.ndims);
        out.push(self.nmeasures);
        out.push(self.ndistinct);
        out.push(self.flags);
        out.extend_from_slice(&self.gran_dir_off.to_le_bytes());
        out.extend_from_slice(&self.cells_off.to_le_bytes());
        for &v in &self.dim_leaf {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.dim_kind);
        out.extend_from_slice(&self.meas_kind);
        for &v in &self.meas_leaf {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &self.dist_leaf {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.max_groups_per_gran.to_le_bytes());
        out.push(self.bin_meas);
        out.push(self.nsketches);
        out.extend_from_slice(&self.enum_leaf.to_le_bytes());
        out.extend_from_slice(&self.bin_cut[0].to_bits().to_le_bytes());
        out.extend_from_slice(&self.bin_cut[1].to_bits().to_le_bytes());
    }

    #[inline]
    pub const fn bins_size(&self) -> usize {
        if self.bin_meas != 0 {
            PreaggBins::WIRE_SIZE
        } else {
            0
        }
    }

    #[inline]
    pub const fn enum_size(&self) -> usize {
        let base = if (self.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            PreaggElemEnum::WIRE_SIZE
        } else {
            0
        };
        let nn = if (self.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
            SIFT_PAG_ENUM_SLOTS * 4
        } else {
            0
        };
        base + nn
    }

    #[inline]
    pub const fn fact_size(&self) -> usize {
        if (self.flags & SIFT_PCUBE_PER_FACT) != 0 {
            8 + (self.nmeasures as usize) * PreaggMeasure::WIRE_SIZE
                + self.bins_size()
                + self.enum_size()
        } else {
            0
        }
    }

    #[inline]
    pub const fn cell_ndist(&self) -> usize {
        (self.ndistinct as usize)
            * if self.bin_meas != 0 {
                SIFT_PAG_NBINS + 1
            } else {
                1
            }
    }

    #[inline]
    pub const fn cell_size(&self) -> usize {
        PreaggGroupHdr::WIRE_SIZE
            + (self.nmeasures as usize) * PreaggMeasure::WIRE_SIZE
            + self.bins_size()
            + self.fact_size()
            + self.cell_ndist() * PreaggDistRef::WIRE_SIZE
            + (self.nsketches as usize) * PreaggSketchRef::WIRE_SIZE
    }

    #[inline]
    pub const fn wire_cell_size(&self, layout: WireLayout) -> usize {
        layout.group_hdr_wire_size() + (self.cell_size() - PreaggGroupHdr::WIRE_SIZE)
    }

    #[inline]
    pub const fn sketches_offset(&self, ngranules: u32) -> u64 {
        (self.gran_dir_off as u64) + maxalign_u64((ngranules as u64 + 1) * 4)
    }

    #[inline]
    pub const fn dim_kind_at(&self, d: usize) -> Option<DimKind> {
        if d < self.ndims as usize {
            DimKind::from_u8(self.dim_kind[d])
        } else {
            None
        }
    }

    #[inline]
    pub const fn meas_kind_at(&self, m: usize) -> Option<MeasKind> {
        if m < self.nmeasures as usize {
            MeasKind::from_u8(self.meas_kind[m])
        } else {
            None
        }
    }

    /// Structural cube identity ignoring `gran_dir_off`, `cells_off`,
    /// `max_groups_per_gran`, `SIFT_PCUBE_NULL_GROUPS`, and `SIFT_PCUBE_ROLLUP_ELIDED`.
    pub fn same_shape(&self, other: &Self) -> bool {
        let mask = !(SIFT_PCUBE_NULL_GROUPS | SIFT_PCUBE_ROLLUP_ELIDED);
        self.ndims == other.ndims
            && self.nmeasures == other.nmeasures
            && self.ndistinct == other.ndistinct
            && self.nsketches == other.nsketches
            && (self.flags & mask) == (other.flags & mask)
            && self.bin_meas == other.bin_meas
            && self.enum_leaf == other.enum_leaf
            && self.dim_leaf[..self.ndims as usize] == other.dim_leaf[..other.ndims as usize]
            && self.dim_kind[..self.ndims as usize] == other.dim_kind[..other.ndims as usize]
            && self.meas_leaf[..self.nmeasures as usize]
                == other.meas_leaf[..other.nmeasures as usize]
            && self.meas_kind[..self.nmeasures as usize]
                == other.meas_kind[..other.nmeasures as usize]
            && self.dist_leaf[..self.ndistinct as usize]
                == other.dist_leaf[..other.ndistinct as usize]
            && self.bin_cut[0].to_bits() == other.bin_cut[0].to_bits()
            && self.bin_cut[1].to_bits() == other.bin_cut[1].to_bits()
    }
}

/// Deterministic `PAG2` v2..v9 wire layout discriminator matching `v2_compat.h`.
pub fn detect_wire_layout(sec: &[u8]) -> Result<WireLayout, SiftError> {
    let hdr = PreaggSecHdr::decode(sec)?;
    let slen = sec.len() as u64;
    if hdr.magic != SIFT_PREAGG_MAGIC
        || !version_ok(hdr.version)
        || hdr.ncubes < 1
        || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
    {
        return Err(corrupt("invalid PAG2 header"));
    }
    if version_is_soa(hdr.version) {
        return Ok(WireLayout::Soa);
    }
    if !version_is_legacy(hdr.version) {
        let nc = u64::from(hdr.ncubes);
        if hdr.cubes_off <= slen
            && nc.saturating_mul(PreaggCubeDesc::WIRE_SIZE as u64) <= slen - hdr.cubes_off
        {
            for k in 0..usize::from(hdr.ncubes) {
                let off = hdr.cubes_off as usize + k * PreaggCubeDesc::WIRE_SIZE;
                let cd = PreaggCubeDesc::decode_v5(&sec[off..])?;
                let dir_bytes = (u64::from(hdr.ngranules) + 1) * 4;
                if u64::from(cd.gran_dir_off) > slen
                    || dir_bytes > slen - u64::from(cd.gran_dir_off)
                {
                    break;
                }
                let last_dir = read_gran_dir_u32(sec, cd.gran_dir_off, hdr.ngranules);
                if last_dir == 0 {
                    continue;
                }
                let next_off = if k + 1 < usize::from(hdr.ncubes) {
                    let ncd = PreaggCubeDesc::decode_v5(&sec[off + PreaggCubeDesc::WIRE_SIZE..])?;
                    u64::from(ncd.gran_dir_off)
                } else if hdr.dist_off != 0 {
                    hdr.dist_off
                } else {
                    slen
                };
                if cd.cells_off <= next_off && next_off <= slen {
                    return Ok(v5_layout_from_span(&cd, last_dir, next_off - cd.cells_off));
                }
                break;
            }
        }
        return Ok(WireLayout::Compact);
    }
    if hdr.cubes_off > slen || slen - hdr.cubes_off < 8 {
        return Err(corrupt("truncated legacy cube dir"));
    }
    let g_off = hdr.cubes_off as usize + 4;
    let first_gdir =
        u32::from_le_bytes([sec[g_off], sec[g_off + 1], sec[g_off + 2], sec[g_off + 3]]);
    let nc = u64::from(hdr.ncubes);
    if u64::from(first_gdir) == hdr.cubes_off + nc * (PreaggCubeDesc::V2_WIRE_SIZE as u64) {
        Ok(WireLayout::LegacyV2)
    } else if u64::from(first_gdir) == hdr.cubes_off + nc * (PreaggCubeDesc::WIRE_SIZE as u64) {
        Ok(WireLayout::LegacyRc8)
    } else {
        Err(corrupt("unrecognized legacy PAG2 cube stride"))
    }
}

#[inline]
pub fn v5_layout_from_span(cd: &PreaggCubeDesc, last_dir: u32, span: u64) -> WireLayout {
    let wsize = cd.cell_size() as u64;
    if last_dir == 0 {
        return WireLayout::Compact;
    }
    if maxalign_u64(u64::from(last_dir)) == span {
        return WireLayout::Compact;
    }
    if wsize > 0
        && u64::from(last_dir) <= span / wsize
        && maxalign_u64(u64::from(last_dir) * wsize) == span
    {
        return WireLayout::LegacyRc8;
    }
    WireLayout::Compact
}

/// 144-byte widened group header (`SiftPreaggGroupHdr`) with 48-byte v2 support.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggGroupHdr {
    pub row_count: u64,
    pub dim_null_mask: u16,
    pub flags: u8,
    pub pad: u8,
    pub pad2: u32,
    pub keys: [i64; SIFT_PREAGG_MAX_DIMS],
}

impl PreaggGroupHdr {
    pub const V2_WIRE_SIZE: usize = 48;
    pub const WIRE_SIZE: usize = 144;

    pub fn decode(layout: WireLayout, bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        let row_count = sp.read_u64_le().ok_or_else(|| corrupt("group hdr"))?;
        match layout {
            WireLayout::LegacyV2 => {
                let dim_null_mask = u16::from(sp.read_u8().ok_or_else(|| corrupt("group hdr"))?);
                let flags = sp.read_u8().ok_or_else(|| corrupt("group hdr"))?;
                let _pad = sp.read_u16_le().ok_or_else(|| corrupt("group hdr"))?;
                let pad2 = sp.read_u32_le().ok_or_else(|| corrupt("group hdr"))?;
                let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
                for slot in keys.iter_mut().take(SIFT_PREAGG_V2_MAX_DIMS) {
                    *slot = sp.read_u64_le().ok_or_else(|| corrupt("group hdr"))? as i64;
                }
                Ok(Self {
                    row_count,
                    dim_null_mask,
                    flags,
                    pad: 0,
                    pad2,
                    keys,
                })
            }
            WireLayout::LegacyRc8 | WireLayout::Compact | WireLayout::Soa => {
                let dim_null_mask = sp.read_u16_le().ok_or_else(|| corrupt("group hdr"))?;
                let flags = sp.read_u8().ok_or_else(|| corrupt("group hdr"))?;
                let pad = sp.read_u8().ok_or_else(|| corrupt("group hdr"))?;
                let pad2 = sp.read_u32_le().ok_or_else(|| corrupt("group hdr"))?;
                let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
                for slot in &mut keys {
                    *slot = sp.read_u64_le().ok_or_else(|| corrupt("group hdr"))? as i64;
                }
                Ok(Self {
                    row_count,
                    dim_null_mask,
                    flags,
                    pad,
                    pad2,
                    keys,
                })
            }
        }
    }

    pub fn encode_into(&self, layout: WireLayout, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.row_count.to_le_bytes());
        match layout {
            WireLayout::LegacyV2 => {
                out.push(self.dim_null_mask as u8);
                out.push(self.flags);
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&self.pad2.to_le_bytes());
                for &k in self.keys.iter().take(SIFT_PREAGG_V2_MAX_DIMS) {
                    out.extend_from_slice(&k.to_le_bytes());
                }
            }
            WireLayout::LegacyRc8 | WireLayout::Compact | WireLayout::Soa => {
                out.extend_from_slice(&self.dim_null_mask.to_le_bytes());
                out.push(self.flags);
                out.push(self.pad);
                out.extend_from_slice(&self.pad2.to_le_bytes());
                for &k in &self.keys {
                    out.extend_from_slice(&k.to_le_bytes());
                }
            }
        }
    }
}

/// Complete typed preaggregate cell corresponding to a single AoS record of size
/// `cd.cell_size()`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggCell {
    pub hdr: PreaggGroupHdr,
    pub measures: Vec<PreaggMeasure>,
    pub bins: Option<PreaggBins>,
    pub fact_count: u64,
    pub fact_measures: Vec<PreaggMeasure>,
    pub fact_bins: Option<PreaggBins>,
    pub fact_enum: Option<PreaggElemEnum>,
    pub fact_enum_nn: Option<[u32; SIFT_PAG_ENUM_SLOTS]>,
    pub sketches: Vec<PreaggSketchRef>,
    pub dists: Vec<PreaggDistRef>,
}

impl PreaggCell {
    pub fn empty_for_cube(cd: &PreaggCubeDesc) -> Self {
        let mut measures = Vec::with_capacity(usize::from(cd.nmeasures));
        for m in 0..usize::from(cd.nmeasures) {
            let mk = cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
            measures.push(PreaggMeasure::default_for_kind(mk));
        }
        let has_bins = cd.bin_meas != 0;
        let per_fact = (cd.flags & SIFT_PCUBE_PER_FACT) != 0;
        let has_enum = per_fact && (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0;
        let has_enum_nn = has_enum && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
        let fact_measures = if per_fact {
            vec![PreaggMeasure::default_for_kind(MeasKind::F8); usize::from(cd.nmeasures)]
        } else {
            Vec::new()
        };
        Self {
            hdr: PreaggGroupHdr::default(),
            measures,
            bins: has_bins.then(PreaggBins::default),
            fact_count: 0,
            fact_measures,
            fact_bins: (per_fact && has_bins).then(PreaggBins::default),
            fact_enum: has_enum.then(PreaggElemEnum::default),
            fact_enum_nn: has_enum_nn.then_some([0u32; SIFT_PAG_ENUM_SLOTS]),
            sketches: vec![PreaggSketchRef::default(); usize::from(cd.nsketches)],
            dists: vec![PreaggDistRef::default(); cd.cell_ndist()],
        }
    }

    /// Encodes this cell into canonical AoS wire bytes matching `cd.wire_cell_size(layout)`.
    pub fn encode_aos_into(&self, cd: &PreaggCubeDesc, layout: WireLayout, out: &mut Vec<u8>) {
        self.hdr.encode_into(layout, out);
        for m in 0..usize::from(cd.nmeasures) {
            let pm = self.measures.get(m).copied().unwrap_or_else(|| {
                PreaggMeasure::default_for_kind(cd.meas_kind_at(m).unwrap_or(MeasKind::Int64))
            });
            pm.encode_into(out);
        }
        if cd.bin_meas != 0 {
            self.bins.unwrap_or_default().encode_into(out);
        }
        if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
            out.extend_from_slice(&self.fact_count.to_le_bytes());
            for m in 0..usize::from(cd.nmeasures) {
                let fm = self
                    .fact_measures
                    .get(m)
                    .copied()
                    .unwrap_or_else(|| PreaggMeasure::default_for_kind(MeasKind::F8));
                fm.encode_into(out);
            }
            if cd.bin_meas != 0 {
                self.fact_bins.unwrap_or_default().encode_into(out);
            }
            if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
                self.fact_enum.unwrap_or_default().encode_into(out);
                if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
                    for &c in &self.fact_enum_nn.unwrap_or([0; SIFT_PAG_ENUM_SLOTS]) {
                        out.extend_from_slice(&c.to_le_bytes());
                    }
                }
            }
        }
        for s in 0..usize::from(cd.nsketches) {
            self.sketches
                .get(s)
                .copied()
                .unwrap_or_default()
                .encode_into(out);
        }
        for d in 0..cd.cell_ndist() {
            self.dists
                .get(d)
                .copied()
                .unwrap_or_default()
                .encode_into(out);
        }
    }

    /// Decodes a canonical AoS cell from wire bytes of length `cd.wire_cell_size(layout)`.
    pub fn decode_aos(
        cd: &PreaggCubeDesc,
        layout: WireLayout,
        bytes: &[u8],
    ) -> Result<Self, SiftError> {
        let wsize = cd.wire_cell_size(layout);
        if bytes.len() < wsize {
            return Err(corrupt("truncated AoS cell"));
        }
        let mut off = 0usize;
        let hsz = layout.group_hdr_wire_size();
        let hdr = PreaggGroupHdr::decode(layout, &bytes[off..off + hsz])?;
        off += hsz;

        let mut cell = Self::empty_for_cube(cd);
        cell.hdr = hdr;
        decode_measures_and_bins(cd, bytes, &mut off, &mut cell.measures, &mut cell.bins)?;
        if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
            let mut sp = Span::new(&bytes[off..off + 8]);
            cell.fact_count = sp.read_u64_le().ok_or_else(|| corrupt("fact_count"))?;
            off += 8;
            decode_measures_and_bins(
                cd,
                bytes,
                &mut off,
                &mut cell.fact_measures,
                &mut cell.fact_bins,
            )?;
            if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
                cell.fact_enum = Some(PreaggElemEnum::decode(
                    &bytes[off..off + PreaggElemEnum::WIRE_SIZE],
                )?);
                off += PreaggElemEnum::WIRE_SIZE;
                if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
                    let mut sp = Span::new(&bytes[off..off + SIFT_PAG_ENUM_SLOTS * 4]);
                    let mut nn = [0u32; SIFT_PAG_ENUM_SLOTS];
                    for slot in &mut nn {
                        *slot = sp.read_u32_le().ok_or_else(|| corrupt("fact_enum_nn"))?;
                    }
                    cell.fact_enum_nn = Some(nn);
                    off += SIFT_PAG_ENUM_SLOTS * 4;
                }
            }
        }
        for s in 0..usize::from(cd.nsketches) {
            cell.sketches[s] =
                PreaggSketchRef::decode(&bytes[off..off + PreaggSketchRef::WIRE_SIZE])?;
            off += PreaggSketchRef::WIRE_SIZE;
        }
        for d in 0..cd.cell_ndist() {
            cell.dists[d] = PreaggDistRef::decode(&bytes[off..off + PreaggDistRef::WIRE_SIZE])?;
            off += PreaggDistRef::WIRE_SIZE;
        }
        Ok(cell)
    }
}

fn decode_measures_and_bins(
    cd: &PreaggCubeDesc,
    bytes: &[u8],
    off: &mut usize,
    measures: &mut [PreaggMeasure],
    bins: &mut Option<PreaggBins>,
) -> Result<(), SiftError> {
    for slot in measures.iter_mut().take(usize::from(cd.nmeasures)) {
        *slot = PreaggMeasure::decode(&bytes[*off..*off + PreaggMeasure::WIRE_SIZE])?;
        *off += PreaggMeasure::WIRE_SIZE;
    }
    if cd.bin_meas != 0 {
        *bins = Some(PreaggBins::decode(
            &bytes[*off..*off + PreaggBins::WIRE_SIZE],
        )?);
        *off += PreaggBins::WIRE_SIZE;
    }
    Ok(())
}
