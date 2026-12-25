//! Full `PAG2` v2..v9 section assemblers and granule cell-count inspector.

use sift_host::SiftError;

use crate::compact::{pack_granule, rollup_elidable, rollup_elide};
use crate::family_meta::PreaggGranCount;
use crate::soa_pack::{
    SIFT_SOA_SLICE_ROW, SIFT_SOA_SLICE_SEEK_BLOCKS, SoaPackOptions, soa_gran_pack, soa_should_use,
};
use crate::soa_prune::parse_block_dir;
use crate::wire::{
    PreaggCell, PreaggCubeDesc, PreaggGranNulls, PreaggSecHdr, PreaggSketchSpec,
    SIFT_PAG_HAS_DIM_NULLS, SIFT_PAG_HAS_DIM_NULLS_ANY, SIFT_PAG_HAS_DIM_NULLS_ZERO,
    SIFT_PAG_HAS_PACKED_DIST, SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PREAGG_MAGIC, SIFT_PREAGG_MAX_CUBES,
    SIFT_PREAGG_PACKED_VERSION, SIFT_PREAGG_SEEK_VERSION, SIFT_PREAGG_SKETCH_VERSION,
    SIFT_PREAGG_SOA_VERSION, SIFT_PREAGG_V2_PACKED_VERSION, SIFT_PREAGG_V2_SKETCH_VERSION,
    SIFT_PREAGG_V2_VERSION, SIFT_PREAGG_VERSION, Span, WireLayout, corrupt, maxalign_u64, pad8,
};

pub fn gran_cell_count(
    cd: &PreaggCubeDesc,
    layout: WireLayout,
    pag_sec: &[u8],
    span: [u32; 2],
) -> Result<PreaggGranCount, SiftError> {
    if span[0] > span[1] || cd.cells_off as usize > pag_sec.len() {
        return Err(corrupt("invalid granule directory span"));
    }
    if !layout.is_byte_dir() {
        let ncells = span[1] - span[0];
        let end = cd
            .cells_off
            .checked_add(u64::from(span[1]) * (cd.wire_cell_size(layout) as u64))
            .ok_or_else(|| corrupt("legacy granule span overflow"))?;
        if end > pag_sec.len() as u64 {
            return Err(corrupt("legacy granule span past section end"));
        }
        return Ok(PreaggGranCount {
            ncells,
            min_block_cells: ncells.min(u32::from(u16::MAX)) as u16,
            prunable_dim_mask: 0,
        });
    }
    let from = cd.cells_off as usize + span[0] as usize;
    let to = cd.cells_off as usize + span[1] as usize;
    if to > pag_sec.len() {
        return Err(corrupt("byte-dir granule span past section end"));
    }
    let wire = &pag_sec[from..to];
    if wire.is_empty() {
        return Ok(PreaggGranCount::default());
    }
    if layout == WireLayout::Compact {
        let mut sp = Span::new(wire);
        let ncells = sp.read_varint32().ok_or_else(|| corrupt("compact count"))?;
        return Ok(PreaggGranCount {
            ncells,
            min_block_cells: ncells.min(u32::from(u16::MAX)) as u16,
            prunable_dim_mask: 0,
        });
    }
    let mut sp = Span::new(wire);
    let slice_kind = sp.read_u8().ok_or_else(|| corrupt("soa slice kind"))?;
    if slice_kind == SIFT_SOA_SLICE_ROW {
        let ncells = sp.read_varint32().ok_or_else(|| corrupt("soa row count"))?;
        return Ok(PreaggGranCount {
            ncells,
            min_block_cells: ncells.min(u32::from(u16::MAX)) as u16,
            prunable_dim_mask: 0,
        });
    }
    let (nblocks, total_cells, dir_len) =
        crate::soa_prune::parse_soa_block_hdr(slice_kind, &mut sp, "soa")?;
    if (dir_len as usize) > sp.remaining() {
        return Err(corrupt("invalid soa block header"));
    }
    if nblocks == 1 {
        return Ok(PreaggGranCount {
            ncells: total_cells,
            min_block_cells: total_cells.min(u32::from(u16::MAX)) as u16,
            prunable_dim_mask: 0,
        });
    }
    let dir_buf = sp
        .take(dir_len as usize)
        .ok_or_else(|| corrupt("soa dir"))?;
    let payload_len = sp.remaining() as u32;
    let metas = parse_block_dir(cd, dir_buf, slice_kind, nblocks, payload_len)?;
    let mut min_cells = u32::MAX;
    let mut pmask = 0u16;
    for (b, bm) in metas.iter().enumerate() {
        min_cells = min_cells.min(bm.ncells);
        if b > 0 {
            for d in 0..usize::from(cd.ndims) {
                let bit = 1u16 << d;
                if (pmask & bit) != 0 {
                    continue;
                }
                if bm.min_key[d] != metas[0].min_key[d]
                    || bm.max_key[d] != metas[0].max_key[d]
                    || ((bm.has_null_mask ^ metas[0].has_null_mask) & bit) != 0
                    || ((bm.all_null_mask ^ metas[0].all_null_mask) & bit) != 0
                {
                    pmask |= bit;
                }
            }
        }
    }
    Ok(PreaggGranCount {
        ncells: total_cells,
        min_block_cells: min_cells.min(u32::from(u16::MAX)) as u16,
        prunable_dim_mask: pmask,
    })
}

/// Assembles a complete `PAG2` v5..v9 section (`sift_preagg_v2_assemble`).
pub fn assemble_section(
    cubes: &[PreaggCubeDesc],
    sketches: &[Vec<PreaggSketchSpec>],
    granules: &[Vec<Vec<PreaggCell>>],
    flags: u32,
    dist: &[u8],
    opts: SoaPackOptions,
) -> Result<Vec<u8>, SiftError> {
    let ncubes = cubes.len();
    if ncubes == 0 || ncubes > SIFT_PREAGG_MAX_CUBES || granules.len() != ncubes {
        return Err(corrupt("invalid cube count for PAG2 assembly"));
    }
    let ng = granules[0].len();
    if ng == 0 || granules.iter().any(|g| g.len() != ng) {
        return Err(corrupt("granule count mismatch across cubes"));
    }

    let use_soa = opts.allow_soa && soa_should_use(granules);
    let mut cd_out = Vec::with_capacity(ncubes);
    let mut packed = Vec::with_capacity(ncubes);
    let mut wdirs = Vec::with_capacity(ncubes);
    let mut nulls = Vec::with_capacity(ncubes * ng);
    let mut has_seek = false;

    for k in 0..ncubes {
        let mut cd = cubes[k];
        // Compute per-granule dim-null patterns from full (unelided) cells.
        for g_cells in &granules[k] {
            let mut gn = PreaggGranNulls::default();
            for c in g_cells {
                if c.hdr.row_count != 0 {
                    gn.add_mask(c.hdr.dim_null_mask);
                }
            }
            nulls.push(gn);
        }

        let sk0 = sketches.first().map(Vec::as_slice).unwrap_or(&[]);
        let skk = sketches.get(k).map(Vec::as_slice).unwrap_or(&[]);
        let elided_grans = if opts.allow_rollup_elide
            && k > 0
            && rollup_elidable(&cubes[0], &cd)
            && (cd.nsketches == 0 || sk0 == skk)
        {
            rollup_elide(&granules[0], &cd, &granules[k], dist)
        } else {
            None
        };
        if elided_grans.is_some() {
            cd.flags |= SIFT_PCUBE_ROLLUP_ELIDED;
        } else {
            cd.flags &= !SIFT_PCUBE_ROLLUP_ELIDED;
        }
        let kgrans = elided_grans.as_deref().unwrap_or(&granules[k]);

        let mut pbuf = Vec::new();
        let mut wdir = Vec::with_capacity(ng + 1);
        wdir.push(0u32);
        for g_cells in kgrans {
            if !g_cells.is_empty() {
                let start = pbuf.len();
                if use_soa {
                    soa_gran_pack(&cd, g_cells, opts.allow_v9_seek, &mut pbuf);
                    if pbuf.get(start).copied() == Some(SIFT_SOA_SLICE_SEEK_BLOCKS) {
                        has_seek = true;
                    }
                } else {
                    pack_granule(&cd, g_cells, &mut pbuf);
                }
            }
            let off = u32::try_from(pbuf.len())
                .map_err(|_| corrupt("packed cube exceeds 32-bit offset"))?;
            wdir.push(off);
        }
        cd_out.push(cd);
        packed.push(pbuf);
        wdirs.push(wdir);
    }

    let mut version = SIFT_PREAGG_VERSION;
    let mut at = (PreaggSecHdr::WIRE_SIZE as u64)
        + (ncubes as u64)
            * ((PreaggCubeDesc::WIRE_SIZE as u64)
                + (ng as u64) * (PreaggGranNulls::WIRE_SIZE as u64));
    for k in 0..ncubes {
        cd_out[k].gran_dir_off =
            u32::try_from(at).map_err(|_| corrupt("gran_dir_off exceeds 32 bits"))?;
        at += maxalign_u64((ng as u64 + 1) * 4);
        if cd_out[k].nsketches != 0 {
            version = SIFT_PREAGG_SKETCH_VERSION;
        }
        at += u64::from(cd_out[k].nsketches) * (PreaggSketchSpec::WIRE_SIZE as u64);
        cd_out[k].cells_off = at;
        at += maxalign_u64(packed[k].len() as u64);
    }
    if (flags & SIFT_PAG_HAS_PACKED_DIST) != 0 {
        version = SIFT_PREAGG_PACKED_VERSION;
    }
    if use_soa {
        version = if has_seek {
            SIFT_PREAGG_SEEK_VERSION
        } else {
            SIFT_PREAGG_SOA_VERSION
        };
    }

    let hdr = PreaggSecHdr {
        magic: SIFT_PREAGG_MAGIC,
        version,
        ncubes: ncubes as u16,
        ngranules: ng as u32,
        flags: flags
            | SIFT_PAG_HAS_DIM_NULLS
            | SIFT_PAG_HAS_DIM_NULLS_ZERO
            | SIFT_PAG_HAS_DIM_NULLS_ANY,
        cubes_off: PreaggSecHdr::WIRE_SIZE as u64,
        dist_off: if dist.is_empty() { 0 } else { at },
    };

    let mut out = Vec::with_capacity((at as usize) + dist.len());
    hdr.encode_into(&mut out);
    for cd in &cd_out {
        cd.encode_v5_into(&mut out);
    }
    for gn in &nulls {
        gn.encode_into(&mut out);
    }
    for k in 0..ncubes {
        for &d in &wdirs[k] {
            out.extend_from_slice(&d.to_le_bytes());
        }
        pad8(&mut out);
        if cd_out[k].nsketches != 0 {
            let sks = sketches.get(k).map(Vec::as_slice).unwrap_or(&[]);
            if sks.len() != usize::from(cd_out[k].nsketches) {
                return Err(corrupt("sketch spec count mismatch"));
            }
            for s in sks {
                s.encode_into(&mut out);
            }
        }
        out.extend_from_slice(&packed[k]);
        pad8(&mut out);
    }
    out.extend_from_slice(dist);
    Ok(out)
}

/// Assembles a legacy `PAG2` v2..v4 section (either `WireLayout::LegacyV2` RC1..RC7
/// 88 B cube desc + 48 B group hdr, or `WireLayout::LegacyRc8` 152 B + 144 B) for
/// complete backward-compatibility testing and legacy downgrade support.
pub fn assemble_section_legacy(
    layout: WireLayout,
    cubes: &[PreaggCubeDesc],
    sketches: &[Vec<PreaggSketchSpec>],
    granules: &[Vec<Vec<PreaggCell>>],
    flags: u32,
    dist: &[u8],
) -> Result<Vec<u8>, SiftError> {
    if !matches!(layout, WireLayout::LegacyV2 | WireLayout::LegacyRc8) {
        return Err(corrupt(
            "assemble_section_legacy requires LegacyV2 or LegacyRc8",
        ));
    }
    let ncubes = cubes.len();
    if ncubes == 0 || ncubes > SIFT_PREAGG_MAX_CUBES || granules.len() != ncubes {
        return Err(corrupt("invalid cube count for legacy PAG2"));
    }
    let ng = granules[0].len();
    let cd_size = layout.cube_desc_wire_size() as u64;
    let mut cd_out = cubes.to_vec();
    let mut version = SIFT_PREAGG_V2_VERSION;
    let mut dirs = Vec::with_capacity(ncubes);
    let mut cell_blobs = Vec::with_capacity(ncubes);

    let mut at = (PreaggSecHdr::WIRE_SIZE as u64) + (ncubes as u64) * cd_size;
    for k in 0..ncubes {
        cd_out[k].gran_dir_off =
            u32::try_from(at).map_err(|_| corrupt("legacy gran_dir_off overflow"))?;
        at += maxalign_u64((ng as u64 + 1) * 4);
        if cd_out[k].nsketches != 0 {
            version = SIFT_PREAGG_V2_SKETCH_VERSION;
        }
        at += u64::from(cd_out[k].nsketches) * (PreaggSketchSpec::WIRE_SIZE as u64);
        cd_out[k].cells_off = at;

        let mut dir = Vec::with_capacity(ng + 1);
        let mut blob = Vec::new();
        let mut total_cells = 0u32;
        dir.push(0);
        for g_cells in &granules[k] {
            for c in g_cells {
                c.encode_aos_into(&cd_out[k], layout, &mut blob);
            }
            total_cells += g_cells.len() as u32;
            dir.push(total_cells);
        }
        at += maxalign_u64(blob.len() as u64);
        dirs.push(dir);
        cell_blobs.push(blob);
    }
    if (flags & SIFT_PAG_HAS_PACKED_DIST) != 0 {
        version = SIFT_PREAGG_V2_PACKED_VERSION;
    }

    let hdr = PreaggSecHdr {
        magic: SIFT_PREAGG_MAGIC,
        version,
        ncubes: ncubes as u16,
        ngranules: ng as u32,
        flags: flags
            & !(SIFT_PAG_HAS_DIM_NULLS | SIFT_PAG_HAS_DIM_NULLS_ZERO | SIFT_PAG_HAS_DIM_NULLS_ANY),
        cubes_off: PreaggSecHdr::WIRE_SIZE as u64,
        dist_off: if dist.is_empty() { 0 } else { at },
    };

    let mut out = Vec::with_capacity((at as usize) + dist.len());
    hdr.encode_into(&mut out);
    for cd in &cd_out {
        if layout == WireLayout::LegacyV2 {
            cd.encode_v2_into(&mut out);
        } else {
            cd.encode_v5_into(&mut out);
        }
    }
    for k in 0..ncubes {
        for &idx in &dirs[k] {
            out.extend_from_slice(&idx.to_le_bytes());
        }
        pad8(&mut out);
        if cd_out[k].nsketches != 0 {
            let sks = sketches.get(k).map(Vec::as_slice).unwrap_or(&[]);
            for s in sks {
                s.encode_into(&mut out);
            }
        }
        out.extend_from_slice(&cell_blobs[k]);
        pad8(&mut out);
    }
    out.extend_from_slice(dist);
    Ok(out)
}
