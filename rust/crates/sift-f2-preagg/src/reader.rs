//! Zero-UAF PAG2 v2..v9 reader (`src/col/f2/preagg/v2_read.{h,c}`):
//! - `Arc<PreaggCellSlab>` shared immutable cell slabs eliminate `borrow_cell_span`
//!   cross-`MemoryContext` UAFs (commit `342e540bfb`) by construction.
//! - `'static` `SharedDimCacheEntry` + `SharedPreaggScanCache` make dangling per-arm
//!   slices across query arms unrepresentable at compile time.

use core::ops::Range;
use std::sync::Arc;

use sift_host::SiftError;

use crate::compact::{rollup_fill, unpack_granule};
use crate::soa::prune::PreaggReadSpec;
use crate::soa::prune::SoaDecodeStats;
use crate::soa::prune::soa_try_skip;
use crate::soa_read::{PreaggSoaGran, soa_gran_unpack_projected};
use crate::wire::{
    DimKind, PreaggCell, PreaggCubeDesc, PreaggGranNulls, PreaggSecHdr, PreaggSketchSpec,
    SIFT_DERIVED_LEAF_BASE, SIFT_PAG_HAS_DIM_NULLS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_PER_FACT, SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PREAGG_MAGIC, SIFT_PREAGG_MAX_CUBES,
    SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS, SIFT_PREAGG_MAX_SKETCHES,
    SIFT_PREAGG_V2_MAX_DIMS, SIFT_PREAGG_V2_MAX_DIST, SIFT_PREAGG_V2_MAX_MEAS,
    SIFT_PREAGG_V2_MAX_SKETCHES, WireLayout, corrupt, detect_wire_layout, version_has_sketches,
    version_ok,
};

/// Immutable part string dictionary owned via `Arc` for safe cross-arm sharing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PartDict {
    pub entries: Vec<Vec<u8>>,
}

impl PartDict {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, code: u32) -> Option<&[u8]> {
        self.entries.get(code as usize).map(Vec::as_slice)
    }
}

/// Shared immutable slab of decoded preagg cells (and optional raw AoS bytes).
/// Replaces C's manually refcounted `SiftPreaggSpan` + `borrowed: bool`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreaggCellSlab {
    cells: Arc<[PreaggCell]>,
    raw_bytes: Arc<[u8]>,
}

impl PreaggCellSlab {
    pub(crate) fn from_cells(cells: Vec<PreaggCell>) -> Arc<Self> {
        Arc::new(Self {
            cells: Arc::from(cells),
            raw_bytes: Arc::from([]),
        })
    }

    #[inline]
    pub fn cells(&self) -> &[PreaggCell] {
        &self.cells
    }
}

/// Decoded granule cell storage carrying its own ownership/refcount.
/// Dangling pointers after context resets are impossible by construction.
#[derive(Clone, Debug)]
pub(crate) enum PreaggGranCells {
    Empty,
    Owned(Vec<PreaggCell>),
    Shared {
        slab: Arc<PreaggCellSlab>,
        range: Range<usize>,
    },
    #[allow(dead_code)]
    Soa(Box<PreaggSoaGran>),
}

impl PreaggGranCells {
    #[inline]
    pub(crate) fn as_cells(&self) -> Option<&[PreaggCell]> {
        match self {
            Self::Empty => Some(&[]),
            Self::Owned(v) => Some(v.as_slice()),
            Self::Shared { slab, range } => slab.cells().get(range.clone()),
            Self::Soa(_) => None,
        }
    }
}

/// Decoded granule handle (`SiftPreaggGran`) with zero raw pointers.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) struct PreaggGran {
    pub granule: u32,
    pub cells: PreaggGranCells,
    pub patched_dist: Vec<u8>,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub read_key: u64,
    pub stats: SoaDecodeStats,
}

impl PreaggGran {}

/// Byte source abstraction for reading a `PAG2` section (in-memory slice, buffer, or page store).
pub trait PreaggPartSource {
    fn len(&self) -> u64;
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
}

/// Owned `Arc<[u8]>` byte source implementing [`PreaggPartSource`].
#[derive(Clone, Debug)]
pub struct BytesPartSource {
    data: Arc<[u8]>,
}

impl BytesPartSource {
    pub fn new(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self { data: bytes.into() }
    }
}

impl PreaggPartSource for BytesPartSource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let start = usize::try_from(off).map_err(|_| corrupt("read offset overflow"))?;
        let end = start
            .checked_add(dst.len())
            .ok_or_else(|| corrupt("read length overflow"))?;
        let src = self
            .data
            .get(start..end)
            .ok_or_else(|| corrupt("read past PAG2 section end"))?;
        dst.copy_from_slice(src);
        Ok(())
    }
}

impl PreaggPartSource for [u8] {
    fn len(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let start = usize::try_from(off).map_err(|_| corrupt("read offset overflow"))?;
        let end = start
            .checked_add(dst.len())
            .ok_or_else(|| corrupt("read length overflow"))?;
        let src = self
            .get(start..end)
            .ok_or_else(|| corrupt("read past PAG2 section end"))?;
        dst.copy_from_slice(src);
        Ok(())
    }
}

impl PreaggPartSource for Vec<u8> {
    fn len(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.as_slice().read_at(off, dst)
    }
}

#[derive(Clone, Debug, Default)]
struct CubeReadState {
    dir: Option<Vec<u32>>,
    last_slab: Option<(u32, Arc<PreaggCellSlab>)>,
}

/// Validated `PAG2` v2..v9 section reader (`SiftPreaggPart`).
#[derive(Debug)]
#[allow(dead_code)]
pub struct PreaggPartReader<S: PreaggPartSource = BytesPartSource> {
    source: S,
    hdr: PreaggSecHdr,
    layout: WireLayout,
    cubes: Vec<PreaggCubeDesc>,
    sketches: Vec<Vec<PreaggSketchSpec>>,
    state: Vec<CubeReadState>,
}

impl PreaggPartReader<BytesPartSource> {}

impl<S: PreaggPartSource> PreaggPartReader<S> {
    /// Opens and fully validates a `PAG2` v2..v9 section (`sift_preagg_part_open_embedded`).
    pub fn open(source: S, ncols: usize, nvirtual: usize) -> Result<Self, SiftError> {
        let slen = source.len();
        if slen < PreaggSecHdr::WIRE_SIZE as u64 {
            return Err(corrupt("section shorter than PAG2 header"));
        }
        let mut raw_all = vec![0u8; slen as usize];
        source.read_at(0, &mut raw_all)?;
        let hdr = PreaggSecHdr::decode(&raw_all)?;
        let layout = detect_wire_layout(&raw_all)?;

        if hdr.magic != SIFT_PREAGG_MAGIC
            || !version_ok(hdr.version)
            || hdr.ncubes == 0
            || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
            || hdr.ngranules == 0
            || (hdr.cubes_off & 7) != 0
            || hdr.cubes_off > slen
            || hdr.dist_off > slen
        {
            return Err(corrupt("its header"));
        }

        let ncubes = usize::from(hdr.ncubes);
        let cd_size = layout.cube_desc_wire_size();
        if (ncubes as u64) * (cd_size as u64) > slen - hdr.cubes_off {
            return Err(corrupt("its cubes"));
        }

        let narrow = layout == WireLayout::LegacyV2;
        let max_dims = if narrow {
            SIFT_PREAGG_V2_MAX_DIMS
        } else {
            SIFT_PREAGG_MAX_DIMS
        };
        let max_meas = if narrow {
            SIFT_PREAGG_V2_MAX_MEAS
        } else {
            SIFT_PREAGG_MAX_MEAS
        };
        let max_dist = if narrow {
            SIFT_PREAGG_V2_MAX_DIST
        } else {
            SIFT_PREAGG_MAX_DIST
        };
        let max_sketches = if narrow {
            SIFT_PREAGG_V2_MAX_SKETCHES
        } else {
            SIFT_PREAGG_MAX_SKETCHES
        };

        let mut cubes = Vec::with_capacity(ncubes);
        let mut sketches = Vec::with_capacity(ncubes);
        for k in 0..ncubes {
            let off = hdr.cubes_off as usize + k * cd_size;
            let cd = PreaggCubeDesc::decode(layout, &raw_all[off..off + cd_size])?;
            let dir_bytes = (u64::from(hdr.ngranules) + 1) * 4;
            if usize::from(cd.ndims) > max_dims
                || usize::from(cd.nmeasures) > max_meas
                || usize::from(cd.ndistinct) > max_dist
                || cd.bin_meas > cd.nmeasures
                || usize::from(cd.nsketches) > max_sketches
                || (cd.gran_dir_off & 3) != 0
                || u64::from(cd.gran_dir_off) + dir_bytes > slen
                || cd.cells_off > slen
            {
                return Err(corrupt("a cube"));
            }
            if cd.nsketches != 0
                && (!version_has_sketches(hdr.version)
                    || cd.cells_off
                        != cd.sketches_offset(hdr.ngranules)
                            + u64::from(cd.nsketches) * (PreaggSketchSpec::WIRE_SIZE as u64))
            {
                return Err(corrupt("cube sketch offset"));
            }
            if cd.bin_meas != 0
                && (!cd.bin_cut[0].is_finite()
                    || !cd.bin_cut[1].is_finite()
                    || cd.bin_cut[0] >= cd.bin_cut[1])
            {
                return Err(corrupt("cube bucket cuts"));
            }
            for d in 0..usize::from(cd.ndims) {
                let kind = cd
                    .dim_kind_at(d)
                    .ok_or_else(|| corrupt("a dimension kind of a cube"))?;
                let leaf = usize::from(cd.dim_leaf[d]);
                if leaf >= ncols {
                    let v_end = usize::from(SIFT_DERIVED_LEAF_BASE) + nvirtual;
                    if leaf < usize::from(SIFT_DERIVED_LEAF_BASE)
                        || leaf >= v_end
                        || kind != DimKind::Dict32
                    {
                        return Err(corrupt("a dimension of a cube"));
                    }
                }
            }
            for m in 0..usize::from(cd.nmeasures) {
                if usize::from(cd.meas_leaf[m]) >= ncols || cd.meas_kind_at(m).is_none() {
                    return Err(corrupt("a measure of a cube"));
                }
            }
            for d in 0..usize::from(cd.ndistinct) {
                if usize::from(cd.dist_leaf[d]) >= ncols {
                    return Err(corrupt("a distinct column of a cube"));
                }
            }
            check_cube_enum_flags(&cd, ncols)?;

            let mut sk_list = Vec::with_capacity(usize::from(cd.nsketches));
            if cd.nsketches != 0 {
                let sk_bytes = usize::from(cd.nsketches) * PreaggSketchSpec::WIRE_SIZE;
                let sk_start = (cd.cells_off as usize)
                    .checked_sub(sk_bytes)
                    .ok_or_else(|| corrupt("sketch table underflow"))?;
                for s in 0..usize::from(cd.nsketches) {
                    let p = sk_start + s * PreaggSketchSpec::WIRE_SIZE;
                    let sk =
                        PreaggSketchSpec::decode(&raw_all[p..p + PreaggSketchSpec::WIRE_SIZE])?;
                    if !sk.is_valid(ncols) {
                        return Err(corrupt("a sketch column of a cube"));
                    }
                    sk_list.push(sk);
                }
            }
            cubes.push(cd);
            sketches.push(sk_list);
        }

        if (hdr.flags & SIFT_PAG_HAS_DIM_NULLS) != 0 {
            let nulls_off = hdr.cubes_off + (ncubes as u64) * (PreaggCubeDesc::WIRE_SIZE as u64);
            let nulls_len =
                (ncubes as u64) * u64::from(hdr.ngranules) * (PreaggGranNulls::WIRE_SIZE as u64);
            if layout == WireLayout::LegacyV2 || nulls_off + nulls_len > slen {
                return Err(corrupt("the NULL dimensions of its cubes"));
            }
        }

        Ok(Self {
            source,
            hdr,
            layout,
            cubes,
            sketches,
            state: vec![CubeReadState::default(); ncubes],
        })
    }

    #[inline]
    pub(crate) const fn hdr(&self) -> &PreaggSecHdr {
        &self.hdr
    }

    #[inline]
    pub(crate) fn cubes(&self) -> &[PreaggCubeDesc] {
        &self.cubes
    }

    fn ensure_granule_dir(&mut self, cube: usize) -> Result<&[u32], SiftError> {
        if cube >= self.cubes.len() {
            return Err(corrupt("cube index out of range"));
        }
        if self.state[cube].dir.is_none() {
            let cd = self.cubes[cube];
            let ng = self.hdr.ngranules as usize;
            let mut raw = vec![0u8; (ng + 1) * 4];
            self.source.read_at(u64::from(cd.gran_dir_off), &mut raw)?;
            let mut dir = Vec::with_capacity(ng + 1);
            for chunk in raw.chunks_exact(4) {
                dir.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            if dir[0] != 0 {
                return Err(corrupt("the start of a cube's cell directory"));
            }
            let slen = self.source.len();
            let wsize = cd.wire_cell_size(self.layout) as u64;
            for g in 0..ng {
                if dir[g] > dir[g + 1] {
                    return Err(corrupt("non-monotonic granule directory"));
                }
                let end = if self.layout.is_byte_dir() {
                    cd.cells_off.checked_add(u64::from(dir[g + 1]))
                } else {
                    cd.cells_off
                        .checked_add(u64::from(dir[g + 1]).saturating_mul(wsize))
                };
                if end.is_none_or(|e| e > slen) {
                    return Err(corrupt("the cells of a granule"));
                }
            }
            self.state[cube].dir = Some(dir);
        }
        Ok(self.state[cube].dir.as_deref().unwrap_or(&[]))
    }

    fn gran_wire_range(&mut self, cube: usize, g: u32) -> Result<(u64, u64, u32), SiftError> {
        if g >= self.hdr.ngranules {
            return Err(corrupt("a granule number"));
        }
        let cd = self.cubes[cube];
        let layout = self.layout;
        let dir = self.ensure_granule_dir(cube)?;
        let g_idx = g as usize;
        let d0 = dir[g_idx];
        let d1 = dir[g_idx + 1];
        if layout.is_byte_dir() {
            Ok((
                cd.cells_off + u64::from(d0),
                cd.cells_off + u64::from(d1),
                0,
            ))
        } else {
            let wsize = cd.wire_cell_size(layout) as u64;
            Ok((
                cd.cells_off + u64::from(d0) * wsize,
                cd.cells_off + u64::from(d1) * wsize,
                d1 - d0,
            ))
        }
    }

    #[allow(clippy::type_complexity)]
    fn read_stored_raw(
        &mut self,
        cube: usize,
        g: u32,
        spec: Option<&PreaggReadSpec>,
    ) -> Result<
        (
            Vec<PreaggCell>,
            Option<PreaggSoaGran>,
            bool,
            bool,
            SoaDecodeStats,
        ),
        SiftError,
    > {
        let cd = self.cubes[cube];
        let (from, to, legacy_ncells) = self.gran_wire_range(cube, g)?;
        let wlen = to - from;
        if wlen == 0 {
            return Ok((Vec::new(), None, false, false, SoaDecodeStats::default()));
        }

        // O(1) directory & Bloom/seek pre-decode pruning for PAG2 v8/v9 SoA slices!
        if self.layout == WireLayout::Soa
            && let Some(s) = spec
            && (s.max_stored_work > 0.0 || s.bound_mask != 0)
        {
            let plen = (wlen as usize).min(2048);
            let mut peek = vec![0u8; plen];
            self.source.read_at(from, &mut peek)?;
            let mut verdict = soa_try_skip(&cd, &peek, wlen, s)?;
            if verdict.need_bytes > 0 {
                let mut dbuf = vec![0u8; verdict.need_bytes as usize];
                self.source.read_at(from, &mut dbuf)?;
                verdict = soa_try_skip(&cd, &dbuf, wlen, s)?;
            }
            if verdict.pruned_all || verdict.budget_exceeded {
                let stats = SoaDecodeStats {
                    blocks_total: verdict.blocks_total,
                    blocks_decoded: 0,
                    blocks_pruned: verdict.blocks_pruned,
                    stream_bytes_decoded: 0,
                };
                return Ok((
                    Vec::new(),
                    None,
                    verdict.pruned_all,
                    verdict.budget_exceeded,
                    stats,
                ));
            }
        }

        let mut raw = vec![0u8; wlen as usize];
        self.source.read_at(from, &mut raw)?;

        match self.layout {
            WireLayout::LegacyV2 | WireLayout::LegacyRc8 => {
                let wsize = cd.wire_cell_size(self.layout);
                let mut cells = Vec::with_capacity(legacy_ncells as usize);
                for i in 0..legacy_ncells as usize {
                    let off = i * wsize;
                    cells.push(PreaggCell::decode_aos(
                        &cd,
                        self.layout,
                        &raw[off..off + wsize],
                    )?);
                }
                Ok((cells, None, false, false, SoaDecodeStats::default()))
            }
            WireLayout::Compact => {
                let cells = unpack_granule(&cd, &raw)?;
                Ok((cells, None, false, false, SoaDecodeStats::default()))
            }
            WireLayout::Soa => {
                let res = soa_gran_unpack_projected(&cd, &raw, spec)?;
                Ok((
                    res.cells,
                    res.soa,
                    res.pruned_all,
                    res.budget_exceeded,
                    res.stats,
                ))
            }
        }
    }

    /// Reads granule `g` of `cube` into an owned `PreaggGran` (automatically fills
    /// `SIFT_PCUBE_ROLLUP_ELIDED` rollups from cube 0).
    pub(crate) fn read_granule(&mut self, cube: usize, g: u32) -> Result<PreaggGran, SiftError> {
        self.read_granule_impl(cube, g, None, false)
    }

    fn read_granule_impl(
        &mut self,
        cube: usize,
        g: u32,
        spec: Option<&PreaggReadSpec>,
        shared_slab: bool,
    ) -> Result<PreaggGran, SiftError> {
        if cube >= self.cubes.len() {
            return Err(corrupt("cube index out of range"));
        }
        let is_elided = cube > 0 && (self.cubes[cube].flags & SIFT_PCUBE_ROLLUP_ELIDED) != 0;
        let (cells, soa, pruned_all, budget_exceeded, stats) = if is_elided {
            let (stored, _, _, _, st_stats) = self.read_stored_raw(cube, g, None)?;
            if stored.is_empty() {
                (Vec::new(), None, false, false, st_stats)
            } else {
                let (full, _, _, _, _) = self.read_stored_raw(0, g, None)?;
                let filled = if full.is_empty() {
                    stored
                } else {
                    rollup_fill(&self.cubes[cube], &full, &stored)?
                };
                (filled, None, false, false, st_stats)
            }
        } else {
            self.read_stored_raw(cube, g, spec)?
        };

        let gran_cells = if let Some(soa_gran) = soa {
            PreaggGranCells::Soa(Box::new(soa_gran))
        } else if cells.is_empty() {
            PreaggGranCells::Empty
        } else if shared_slab {
            let n = cells.len();
            let slab = PreaggCellSlab::from_cells(cells);
            self.state[cube].last_slab = Some((g, Arc::clone(&slab)));
            PreaggGranCells::Shared { slab, range: 0..n }
        } else {
            PreaggGranCells::Owned(cells)
        };

        Ok(PreaggGran {
            granule: g,
            cells: gran_cells,
            patched_dist: Vec::new(),
            pruned_all,
            budget_exceeded,
            read_key: 0,
            stats,
        })
    }

    /// Reads `[off, off + len)` from the distinct/sketch stream (`sift_preagg_dist_span_read`).
    pub(crate) fn read_dist_span(&self, off: u64, len: u64) -> Result<Vec<u8>, SiftError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        if self.hdr.dist_off == 0 {
            return Err(corrupt("distinct ref without dist stream"));
        }
        let abs_off = self
            .hdr
            .dist_off
            .checked_add(off)
            .ok_or_else(|| corrupt("dist offset overflow"))?;
        let end = abs_off
            .checked_add(len)
            .ok_or_else(|| corrupt("dist length overflow"))?;
        if end > self.source.len() {
            return Err(corrupt("a set of distinct values"));
        }
        let mut out = vec![0u8; len as usize];
        self.source.read_at(abs_off, &mut out)?;
        Ok(out)
    }
}

fn check_cube_enum_flags(cd: &PreaggCubeDesc, ncols: usize) -> Result<(), SiftError> {
    if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0
        && ((cd.flags & SIFT_PCUBE_ELEM_ENUM) == 0 || cd.bin_meas == 0)
    {
        return Err(corrupt("non-null enum counts without a bucketed enum cube"));
    }
    if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0
        && ((cd.flags & SIFT_PCUBE_PER_FACT) == 0 || usize::from(cd.enum_leaf) >= ncols)
    {
        return Err(corrupt("an enum column of a cube"));
    }
    Ok(())
}
