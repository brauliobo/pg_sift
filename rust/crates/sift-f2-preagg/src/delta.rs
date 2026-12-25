//! Preagg delta subtraction (`src/col/f2/preagg/{merge_subtract.c,delta.c}`):
//! - Exact cell-level subtraction (`subtract_cell`) with integer extrema-count checks
//! - Section-level subtraction (`subtract_sections`) dropping empty cells and
//!   rejecting saturated distinct retractions (`SIFT_PDIST_SAT_TOUCHED`)
//! - Granule-level deleted-row retraction (`apply_row_deletes`) for int, float,
//!   bins, and distinct sets.

use std::collections::HashMap;

use sift_host::SiftError;

use crate::assemble::assemble_section;
use crate::distinct::{decode_int_distinct, retract_int_distinct};
use crate::reader::{BytesPartSource, PreaggGran, PreaggPartReader};
use crate::soa_pack::SoaPackOptions;
use crate::wire::{
    MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggMeasure, SIFT_PAG_NBINS,
    SIFT_PCUBE_NULL_GROUPS, SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK, SIFT_PDIST_OVERFLOW,
    SIFT_PDIST_PATCHED, SIFT_PDIST_SAT_TOUCHED, SIFT_PGRP_DIST_OVERFLOW, SIFT_PREAGG_MAX_DIMS,
    corrupt,
};

fn subtract_bins(dst: &mut PreaggBins, src: &PreaggBins) -> bool {
    for b in 0..SIFT_PAG_NBINS {
        if dst.n[b] < src.n[b] {
            return false;
        }
        dst.n[b] -= src.n[b];
    }
    true
}

fn subtract_enum(cd: &PreaggCubeDesc, dst: &mut PreaggCell, src: &PreaggCell) -> bool {
    crate::merge::combine_enum_slots(cd, dst, src, false)
}

/// Subtracts `delta` cell from `target` cell (`sift_preagg_cell_subtract`).
/// Returns `false` if any count underflows, float measure cannot be subtracted
/// cell-to-cell, or an integer extremum count would become ambiguous.
pub fn subtract_cell(cd: &PreaggCubeDesc, target: &mut PreaggCell, delta: &PreaggCell) -> bool {
    let sub_u64 = |a: &mut u64, b: u64| {
        let Some(v) = a.checked_sub(b) else {
            return false;
        };
        *a = v;
        true
    };
    crate::merge::combine_cell_parts(
        cd,
        target,
        delta,
        sub_u64,
        PreaggMeasure::subtract_i64,
        subtract_bins,
        subtract_enum,
    )
}

/// One deleted row value tuple applied by [`apply_row_deletes`].
#[derive(Clone, Debug, Default)]
pub struct DeletedRow {
    pub dim_null_mask: u16,
    pub dim_keys: [i64; SIFT_PREAGG_MAX_DIMS],
    pub meas_i64: Vec<Option<i64>>,
    pub meas_f64: Vec<Option<f64>>,
    pub dist_i64: Vec<Option<i64>>,
}

/// Applies individual deleted rows to an in-memory granule (`sift_preagg_v2_subtract`).
/// Retracts integer measures, finite float measures (`sub_f8`), bins, and integer
/// distinct sets (marking `SIFT_PDIST_PATCHED` and `SIFT_PDIST_SAT_TOUCHED` when a
/// saturated multiplicity entry was touched).
pub fn apply_row_deletes(
    cd: &PreaggCubeDesc,
    reader: &PreaggPartReader<BytesPartSource>,
    gran: &mut PreaggGran,
    deletes: &[DeletedRow],
) -> Result<bool, SiftError> {
    if deletes.is_empty() {
        return Ok(true);
    }
    let Some(existing_cells) = gran.cells.as_cells() else {
        return Ok(false);
    };
    let mut cells = existing_cells.to_vec();
    let ndims = usize::from(cd.ndims);
    let mut key_map: HashMap<(u16, [i64; SIFT_PREAGG_MAX_DIMS]), usize> =
        HashMap::with_capacity(cells.len());
    for (idx, c) in cells.iter().enumerate() {
        let mut k = [0i64; SIFT_PREAGG_MAX_DIMS];
        k[..ndims].copy_from_slice(&c.hdr.keys[..ndims]);
        key_map.insert((c.hdr.dim_null_mask, k), idx);
    }

    // Collect per-(cell, dist_slot) integer values to retract in sorted batches.
    let mut dist_retracts: HashMap<(usize, usize), Vec<i64>> = HashMap::new();

    for del in deletes {
        let mut k = [0i64; SIFT_PREAGG_MAX_DIMS];
        for (d, k_slot) in k.iter_mut().enumerate().take(ndims) {
            if (del.dim_null_mask & (1u16 << d)) == 0 {
                *k_slot = del.dim_keys[d];
            }
        }
        let Some(&cid) = key_map.get(&(del.dim_null_mask, k)) else {
            return Ok(false);
        };
        let cell = &mut cells[cid];
        if cell.hdr.row_count == 0 {
            return Ok(false);
        }
        cell.hdr.row_count -= 1;

        let mut bin_idx = SIFT_PAG_NBINS;
        for m in 0..usize::from(cd.nmeasures) {
            let mk = cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
            let new_bin = if mk.is_float() {
                if let Some(fv) = del.meas_f64.get(m).copied().flatten() {
                    if !cell.measures[m].sub_f8(fv, true) {
                        return Ok(false);
                    }
                    (usize::from(cd.bin_meas) == m + 1).then(|| PreaggBins::bin_f8(cd.bin_cut, fv))
                } else {
                    None
                }
            } else if let Some(iv) = del.meas_i64.get(m).copied().flatten() {
                let mut one = crate::wire::PreaggMeasure::default_for_kind(mk);
                one.scale_or_special = cell.measures[m].scale_or_special;
                one.add_i64(iv);
                if !cell.measures[m].subtract_i64(&one) {
                    return Ok(false);
                }
                (usize::from(cd.bin_meas) == m + 1).then(|| PreaggBins::bin_i64(cd.bin_cut, iv))
            } else {
                None
            };
            if let Some(b) = new_bin {
                bin_idx = b;
                let bs = cell.bins.get_or_insert_with(PreaggBins::default);
                if bs.n[bin_idx] == 0 {
                    return Ok(false);
                }
                bs.n[bin_idx] -= 1;
            }
        }

        for d in 0..usize::from(cd.ndistinct) {
            if let Some(dv) = del.dist_i64.get(d).copied().flatten() {
                let slot = if cd.bin_meas != 0 {
                    d * (SIFT_PAG_NBINS + 1) + bin_idx
                } else {
                    d
                };
                dist_retracts.entry((cid, slot)).or_default().push(dv);
            }
        }
    }

    for ((cid, slot), mut vals) in dist_retracts {
        vals.sort_unstable();
        let dr = cells[cid].dists[slot];
        let base_mode = dr.base_mode();
        if base_mode == SIFT_PDIST_OVERFLOW || base_mode == SIFT_PDIST_EMPTY {
            return Ok(false);
        }
        if !PreaggDistRef::is_integer_mode(base_mode) {
            return Ok(false);
        }
        let bytes = if dr.len > 0 {
            reader.read_gran_dist(gran, &dr)?
        } else {
            Vec::new()
        };
        let Ok((mut kept, sat_touched)) =
            retract_int_distinct(&mut gran.patched_dist, &dr, &bytes, &vals)
        else {
            return Ok(false);
        };
        if kept.len > 0 {
            kept.mode |= SIFT_PDIST_PATCHED;
        }
        if sat_touched {
            kept.mode |= SIFT_PDIST_SAT_TOUCHED;
        }
        cells[cid].dists[slot] = kept;
    }

    gran.cells = crate::reader::PreaggGranCells::Owned(cells);
    Ok(true)
}

/// Subtracts one or more single-granule delta `PAG2` sections from `base_sec`
/// (`merge_subtract` / `contrib_patch` equivalent).
///
/// Drops zero-row-count cells, verifies exact integer distinct-set retraction
/// without `SIFT_PDIST_SAT_TOUCHED`, and reassembles a clean `PAG2` section.
pub fn subtract_sections(
    base_sec: &[u8],
    deltas: &[&[u8]],
    ncols: usize,
    pack_opts: SoaPackOptions,
) -> Result<Vec<u8>, SiftError> {
    let mut base_reader = PreaggPartReader::open_bytes(base_sec, ncols, 0)?;
    if base_reader.hdr().ngranules != 1 {
        return Err(corrupt(
            "subtract_sections requires single-granule base section",
        ));
    }
    let ncubes = base_reader.cubes().len();
    let mut delta_readers = Vec::with_capacity(deltas.len());
    for &dbytes in deltas {
        let dr = PreaggPartReader::open_bytes(dbytes, ncols, 0)?;
        if dr.cubes().len() != ncubes || dr.hdr().ngranules != 1 {
            return Err(corrupt("delta section shape mismatch"));
        }
        delta_readers.push(dr);
    }

    let mut cubes_out = Vec::with_capacity(ncubes);
    let mut sketches_out = Vec::with_capacity(ncubes);
    let mut granules_out = Vec::with_capacity(ncubes);
    let mut out_dist = Vec::new();

    for k in 0..ncubes {
        let mut cd = base_reader.cubes()[k];
        if cd.nsketches != 0 {
            return Err(SiftError::InvalidParam {
                msg: "cannot subtract preagg cube containing non-retractable sketches".to_owned(),
            });
        }
        let base_gran = base_reader.read_granule(k, 0)?;
        let mut cells = base_gran.slice().to_vec();
        let mut patched_dist = Vec::new();
        let ndims = usize::from(cd.ndims);
        let nd = cd.cell_ndist();

        let mut index: HashMap<(u16, [i64; SIFT_PREAGG_MAX_DIMS]), usize> =
            HashMap::with_capacity(cells.len());
        for (i, c) in cells.iter().enumerate() {
            let mut key = [0i64; SIFT_PREAGG_MAX_DIMS];
            key[..ndims].copy_from_slice(&c.hdr.keys[..ndims]);
            index.insert((c.hdr.dim_null_mask, key), i);
        }

        for dr in &mut delta_readers {
            if !cd.same_shape(&dr.cubes()[k]) {
                return Err(corrupt("delta cube shape differs from base"));
            }
            let dgran = dr.read_granule(k, 0)?;
            for dcell in dgran.slice() {
                let mut key = [0i64; SIFT_PREAGG_MAX_DIMS];
                key[..ndims].copy_from_slice(&dcell.hdr.keys[..ndims]);
                let Some(&cid) = index.get(&(dcell.hdr.dim_null_mask, key)) else {
                    return Err(SiftError::InvalidParam {
                        msg: "delta cell key not present in base section".to_owned(),
                    });
                };
                if !subtract_cell(&cd, &mut cells[cid], dcell) {
                    return Err(SiftError::InvalidParam {
                        msg: "exact cell subtraction failed (extrema or underflow)".to_owned(),
                    });
                }
                for slot in 0..nd {
                    let d_ref = dcell.dists[slot];
                    let d_mode = d_ref.base_mode();
                    if d_mode == SIFT_PDIST_EMPTY {
                        continue;
                    }
                    if !PreaggDistRef::is_integer_mode(d_mode) {
                        return Err(SiftError::InvalidParam {
                            msg: "non-integer distinct set cannot be retracted".to_owned(),
                        });
                    }
                    let d_bytes = if d_ref.len > 0 {
                        dr.read_gran_dist(&dgran, &d_ref)?
                    } else {
                        Vec::new()
                    };
                    let pairs = decode_int_distinct(&d_ref, &d_bytes)?;
                    let mut taken = Vec::new();
                    for (v, m) in pairs {
                        if m == crate::wire::SIFT_PDIST_MULT_SAT {
                            return Err(SiftError::InvalidParam {
                                msg: "saturated delta distinct multiplicity cannot be subtracted"
                                    .to_owned(),
                            });
                        }
                        for _ in 0..m {
                            taken.push(v);
                        }
                    }
                    let b_ref = cells[cid].dists[slot];
                    let b_bytes = if b_ref.len == 0 {
                        Vec::new()
                    } else if (b_ref.mode & SIFT_PDIST_PATCHED) != 0 {
                        let s0 = b_ref.off as usize;
                        patched_dist[s0..s0 + usize::from(b_ref.len)].to_vec()
                    } else {
                        base_reader.read_gran_dist(&base_gran, &b_ref)?
                    };
                    let (mut kept, sat_touched) =
                        retract_int_distinct(&mut patched_dist, &b_ref, &b_bytes, &taken)?;
                    if sat_touched {
                        return Err(SiftError::InvalidParam {
                            msg: "distinct retraction touched saturated multiplicity".to_owned(),
                        });
                    }
                    if kept.len > 0 {
                        kept.mode |= SIFT_PDIST_PATCHED;
                    }
                    cells[cid].dists[slot] = kept;
                }
            }
        }

        // Compact live cells (row_count > 0) and rewrite dist refs into `out_dist`.
        cd.flags &= !SIFT_PCUBE_NULL_GROUPS;
        let mut live = Vec::with_capacity(cells.len());
        for mut c in cells {
            if c.hdr.row_count == 0 {
                continue;
            }
            if c.hdr.dim_null_mask != 0 {
                cd.flags |= SIFT_PCUBE_NULL_GROUPS;
            }
            c.hdr.flags &= !SIFT_PGRP_DIST_OVERFLOW;
            for slot in 0..nd {
                let dr = &mut c.dists[slot];
                if (dr.mode & SIFT_PDIST_SAT_TOUCHED) != 0 {
                    return Err(SiftError::InvalidParam {
                        msg: "distinct ref marked SAT_TOUCHED".to_owned(),
                    });
                }
                let mode = dr.mode & SIFT_PDIST_MODE_MASK;
                if PreaggDistRef::is_inline_mode(mode) {
                    dr.mode = mode;
                } else if mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || dr.len == 0 {
                    dr.off = out_dist.len() as u32;
                    dr.len = 0;
                    dr.mode = mode;
                    if mode == SIFT_PDIST_OVERFLOW {
                        c.hdr.flags |= SIFT_PGRP_DIST_OVERFLOW;
                    }
                } else {
                    let bytes = if (dr.mode & SIFT_PDIST_PATCHED) != 0 {
                        let s0 = dr.off as usize;
                        patched_dist[s0..s0 + usize::from(dr.len)].to_vec()
                    } else {
                        base_reader.read_gran_dist(&base_gran, dr)?
                    };
                    let off = out_dist.len() as u32;
                    out_dist.extend_from_slice(&bytes);
                    dr.off = off;
                    dr.mode = mode;
                }
            }
            live.push(c);
        }
        cd.max_groups_per_gran = live.len() as u32;
        cubes_out.push(cd);
        sketches_out.push(Vec::new());
        granules_out.push(vec![live]);
    }

    assemble_section(
        &cubes_out,
        &sketches_out,
        &granules_out,
        base_reader.hdr().flags,
        &out_dist,
        pack_opts,
    )
}
