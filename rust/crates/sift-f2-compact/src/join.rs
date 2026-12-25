//! Zero-decode granule join splice (`src/col/f2/compact/join.c`): copies raw
//! `GRN2` granules byte-for-byte from ascending non-overlapping inputs, splices
//! `SEC_GRANULE_DIR` / `SEC_ZONES` / `SEC_KEY_MARKS`, and carries shifted `DV20`
//! deletion vectors without decoding row data.

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_l0::{
    DelVec, DvExtentRef, DvMark, INVALID_XID, PartSpec, SIFT_DV_FLAG_ALL_SETTLED, XidOracle,
    read_delvec, write_dv_stream,
};
use sift_f2_manifest::{
    ManifestEngine, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1,
    SiftPartDesc,
};
use sift_f2_part::{
    DvGran, DvJoinIn, Part, PartHost, SecInput, SiftZone, decode_zones, dv_concat_shifted,
    dv_join_sparse, encode_zones, open_part,
};
use sift_f2_wire::key_marks::concat_key_marks;
use sift_f2_wire::tags::{
    SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_UNFROZEN, SIFT_PART_FLAG_UNKEYED, SiftSectionTag,
};
use sift_granule::GRANULE_DESC_SIZE;
use sift_host::{BlockNo, Host, SiftError};

use crate::alloc::{CompactPartMeta, read_part_granules, write_compacted_part};
use crate::dead::CompactResult;
use crate::epoch::{cut_splits, epoch_of_part, part_flag};
use crate::merge::CompactExecOpts;
use crate::plan::part_follows;
use crate::tiered::SIFT_MAX_PART_LEVEL;

const SIFT_JOIN_MICRO_GRAN_DIV: u64 = 8;

/// Checks whether a set of parts can be joined zero-decode without merging micro-granules
/// (`sift_compact_parts_joinable`).
pub fn parts_joinable(
    parts: &[&Part],
    descs: &[&SiftPartDesc],
    granule_rows: u64,
    allow_micro: bool,
) -> bool {
    if parts.len() != descs.len() || parts.is_empty() {
        return false;
    }
    let mut total_rows = 0u64;
    let mut total_granules = 0u64;
    let ncols0 = parts[0].hdr.ncols;
    for (p, d) in parts.iter().zip(descs.iter()) {
        if p.section_tag(SiftSectionTag::SecDerivedList).is_some()
            || p.section_tag(SiftSectionTag::SecGranules).is_none()
            || p.section_tag(SiftSectionTag::SecGranuleDir).is_none()
            || p.is_wide()
            || p.hdr.ncols != ncols0
        {
            return false;
        }
        total_rows = total_rows.saturating_add(d.nrows);
        total_granules = total_granules.saturating_add(u64::from(p.hdr.ngranules));
    }
    if !allow_micro && parts.len() > 1 && total_granules > 0 && granule_rows > 0 {
        let packed = total_rows.div_ceil(granule_rows);
        if total_granules > packed + 1
            && total_rows
                < total_granules.saturating_mul((granule_rows / SIFT_JOIN_MICRO_GRAN_DIV).max(1))
        {
            return false;
        }
    }
    true
}

/// Zero-decode granule splice (`sift_compact_join_parts`): copies raw `GRN2` granules verbatim
/// from ascending non-overlapping `inputs`, shifts `SEC_GRANULE_DIR` / `SEC_ZONES` / `SEC_KEY_MARKS`,
/// and carries shifted `DV20` marks. Returns `Ok(None)` when inputs are not join-eligible.
#[allow(clippy::too_many_arguments)]
pub fn join_parts_zero_decode<
    H: Host + PartHost,
    L: BlockLifecycleHooks + Copy,
    O: XidOracle + ?Sized,
>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u32,
    inputs: &[SiftPartDesc],
    spec: &PartSpec,
    opts: &CompactExecOpts,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<Option<(SiftPartDesc, CompactResult)>, SiftError> {
    if inputs.is_empty() {
        return Ok(None);
    }
    let host = engine.host();
    let rel = engine.rel();
    let mut sorted = inputs.to_vec();
    sorted.sort_by_key(|a| a.key_lo);

    let split = cut_splits(&opts.cut, spec);
    let ep0 = if split {
        match epoch_of_part(&sorted[0], &opts.cut, true) {
            Some(e) => e,
            None => return Ok(None),
        }
    } else {
        0
    };
    let tier_flag = if split { part_flag(&opts.cut, ep0) } else { 0 };

    for i in 0..sorted.len() {
        if i > 0 && !part_follows(&sorted[i - 1], &sorted[i]) {
            return Ok(None);
        }
        if split && epoch_of_part(&sorted[i], &opts.cut, true) != Some(ep0) {
            return Ok(None);
        }
    }
    let nrows_vec: Vec<u64> = sorted.iter().map(|d| d.nrows).collect();
    let ndead_vec: Vec<u64> = sorted.iter().map(|d| d.ndead).collect();
    if !dv_join_sparse(&nrows_vec, &ndead_vec, opts.dead_rewrite_pct) {
        return Ok(None);
    }

    let mut opened = Vec::with_capacity(sorted.len());
    for d in &sorted {
        opened.push(open_part(host, rel, d.header_blk, d.part_gen, part_id)?);
    }
    let part_refs: Vec<&Part> = opened.iter().collect();
    let desc_refs: Vec<&SiftPartDesc> = sorted.iter().collect();
    let allow_micro =
        opts.allow_micro_join || (sorted[0].flags & (SIFT_PART_FLAG_UNKEYED as u16)) != 0;
    if !parts_joinable(
        &part_refs,
        &desc_refs,
        opts.granule_rows as u64,
        allow_micro,
    ) {
        return Ok(None);
    }

    let mut res = CompactResult {
        nparts_in: sorted.len(),
        nparts_out: 1,
        ..CompactResult::default()
    };
    let new_gen = engine.new_gen(1)?;
    res.new_gen = new_gen;

    let mut data_out = Vec::new();
    let mut gdescs_out = Vec::new();
    let ncols = usize::from(opened[0].hdr.ncols);
    let mut zones_by_col: Vec<Vec<SiftZone>> = vec![Vec::new(); ncols];
    let mut km_blobs: Vec<Vec<u8>> = Vec::new();
    let mut all_have_km = true;
    let mut row_base = 0u64;
    let mut max_level = 0u8;
    let mut min_xid = u64::MAX;
    let mut max_xid = 0u64;
    let mut all_frozen = true;
    let mut tid_min = u64::MAX;
    let mut tid_max = 0u64;
    let mut time_min = [i64::MAX; 2];
    let mut time_max = [i64::MIN; 2];
    let mut has_time = [false; 2];
    let mut dv_inputs: Vec<(Option<DelVec>, u32)> = Vec::with_capacity(sorted.len());
    let mut all_grows: Vec<u16> = Vec::new();

    for (p, d) in opened.iter().zip(sorted.iter()) {
        max_level = max_level.max(d.level);
        if (d.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) != 0 {
            all_frozen = false;
        }
        if d.min_xid != 0 {
            min_xid = min_xid.min(d.min_xid);
        }
        max_xid = max_xid.max(d.max_xid);
        if d.tid_min != 0 {
            tid_min = tid_min.min(d.tid_min);
        }
        tid_max = tid_max.max(d.tid_max);
        for slot in 0..2 {
            if sift_f2_manifest::part_has_time(d, slot) {
                has_time[slot] = true;
                time_min[slot] = time_min[slot].min(d.time_min[slot]);
                time_max[slot] = time_max[slot].max(d.time_max[slot]);
            }
        }

        let pg = read_part_granules(host, rel, p, "join input")?;
        let (gdescs_in, grows, sdata) = (pg.gdescs, pg.grows, pg.data);
        let ng = gdescs_in.len();
        for mut gd in gdescs_in {
            let start = gd.data_off as usize;
            let end = start + gd.data_len as usize;
            let new_off = data_out.len() as u64;
            data_out.extend_from_slice(&sdata[start..end]);
            while (data_out.len() & 7) != 0 {
                data_out.push(0);
            }
            gd.data_off = new_off;
            gd.row_base = row_base;
            row_base += u64::from(gd.nrows);
            all_grows.push(gd.nrows);
            gdescs_out.push(gd);
        }

        if let Some(zb) = p.read_section(host, rel, SiftSectionTag::SecZones as u16)? {
            let zs = decode_zones(&zb, (ncols * ng) as u32)?;
            for (c, col_vec) in zones_by_col.iter_mut().enumerate() {
                col_vec.extend_from_slice(&zs[c * ng..(c + 1) * ng]);
            }
        }
        if let Some(kmb) = p.read_section(host, rel, SiftSectionTag::SecKeyMarks as u16)? {
            km_blobs.push(kmb);
        } else {
            all_have_km = false;
        }
        let dv = if BlockNo::new(d.dv_blk).is_valid() && d.dv_nblocks > 0 {
            let dv_ref = DvExtentRef {
                blk: BlockNo::new(d.dv_blk),
                nblocks: d.dv_nblocks,
                dv_gen: d.dv_gen,
                stream_len: 0,
            };
            Some(read_delvec(host, rel, dv_ref, d.part_gen, &grows, oracle)?)
        } else {
            None
        };
        dv_inputs.push((dv, p.hdr.ngranules));
        res.rows_in += d.nrows;
    }

    let ng_out = gdescs_out.len();
    let mut gdir_out = Vec::with_capacity(ng_out * GRANULE_DESC_SIZE);
    for gd in &gdescs_out {
        gdir_out.extend_from_slice(&gd.to_bytes());
    }
    let mut secs = vec![
        SecInput::new(SiftSectionTag::SecGranules, data_out),
        SecInput::new(SiftSectionTag::SecGranuleDir, gdir_out),
    ];
    if zones_by_col.iter().all(|v| v.len() == ng_out) && ng_out > 0 {
        let zrefs: Vec<&[SiftZone]> = zones_by_col.iter().map(Vec::as_slice).collect();
        secs.push(SecInput::new(
            SiftSectionTag::SecZones,
            encode_zones(&zrefs),
        ));
    }
    let mut ext_flags = 0u8;
    if all_have_km && !km_blobs.is_empty() {
        let refs: Vec<&[u8]> = km_blobs.iter().map(Vec::as_slice).collect();
        if let Ok(joined_km) = concat_key_marks(&refs) {
            secs.push(SecInput::new(SiftSectionTag::SecKeyMarks, joined_km));
            ext_flags |= sift_f2_manifest::wire::SIFT_PART_EXT_KEY_MARKS;
        }
    }

    let out_level = if opts.keep_level {
        max_level
    } else {
        (max_level + 1).min(SIFT_MAX_PART_LEVEL)
    };
    let mut flags = tier_flag;
    if all_frozen {
        flags |= SIFT_PART_FLAG_ALL_VISIBLE as u16;
    } else {
        flags |= SIFT_PART_FLAG_UNFROZEN as u16;
    }
    if (sorted[0].flags & (SIFT_PART_FLAG_UNKEYED as u16)) != 0 {
        flags |= SIFT_PART_FLAG_UNKEYED as u16;
    }
    for (slot, &ht) in has_time.iter().enumerate() {
        if ht {
            flags |= if slot == 0 {
                SIFT_PART_FLAG_HAS_TIME0 as u16
            } else {
                SIFT_PART_FLAG_HAS_TIME1 as u16
            };
        } else {
            time_min[slot] = 0;
            time_max[slot] = 0;
        }
    }

    let pm = CompactPartMeta {
        part_id,
        part_gen: new_gen,
        level: out_level,
        ncols: ncols as u16,
        flags,
        ext_flags,
        nrows: res.rows_in,
        ngranules: ng_out as u32,
        granule_rows: opts.granule_rows as u32,
        all_frozen,
        min_xid,
        max_xid,
        key_lo: sorted[0].key_lo,
        key_hi: sorted[sorted.len() - 1].key_hi,
        tid_min,
        tid_max,
        time_min,
        time_max,
    };
    let (mut out_desc, _) = write_compacted_part(engine, &pm, secs, horizons)?;

    // Carry shifted deletion vectors across joined inputs using `dv_concat_shifted`.
    if dv_inputs.iter().any(|(d, _)| d.is_some()) {
        let converted: Vec<Option<sift_f2_part::DvSet>> = dv_inputs
            .iter()
            .map(|(opt_dv, _)| {
                opt_dv.as_ref().map(|dv| {
                    let mut granules = Vec::new();
                    for g in 0..dv.ngranules {
                        if let Some(dg) = dv.granule(g) {
                            let dead_rows: Vec<(u16, u64)> = dg
                                .rows
                                .iter()
                                .zip(dg.xmax.iter())
                                .map(|(&row, &xm)| {
                                    let x = if xm.xmax == INVALID_XID {
                                        0
                                    } else {
                                        u64::from(xm.xmax)
                                    };
                                    (row, x)
                                })
                                .collect();
                            granules.push(DvGran {
                                granule_id: g,
                                dead_rows,
                            });
                        }
                    }
                    sift_f2_part::DvSet {
                        part_gen: dv.part_gen,
                        dv_gen: dv.dv_gen,
                        ngranules: dv.ngranules,
                        granules,
                    }
                })
            })
            .collect();
        let join_ins: Vec<DvJoinIn<'_>> = converted
            .iter()
            .zip(dv_inputs.iter())
            .map(|(opt_s, (_, ng))| DvJoinIn {
                dv: opt_s.as_ref(),
                ngranules: *ng,
            })
            .collect();
        let dv_gen = engine.new_gen(1)?;
        let (joined_dv_opt, stripped) = dv_concat_shifted(&join_ins, new_gen, dv_gen, opts.horizon);
        res.stripped_xid = res.stripped_xid.max(stripped);
        if let Some(joined_set) = joined_dv_opt {
            let base_dv = DelVec::new(new_gen, dv_gen, ng_out as u32);
            let mut marks = Vec::new();
            for g in &joined_set.granules {
                for &(row, xm) in &g.dead_rows {
                    marks.push(DvMark {
                        granule: g.granule_id,
                        row,
                        xmax: xm as u32,
                        cmax: 0,
                    });
                }
            }
            let l0_dv = base_dv.merge_marks(&marks, dv_gen, &all_grows, oracle)?;
            let bytes = l0_dv.encode_v2(oracle)?;
            let dv_ref = write_dv_stream(
                engine.fsm(),
                host,
                rel,
                part_id,
                dv_gen,
                &bytes,
                horizons,
                &engine.lifecycle(),
            )?;
            out_desc.dv_blk = dv_ref.blk.as_u32();
            out_desc.dv_nblocks = dv_ref.nblocks;
            out_desc.dv_gen = dv_ref.dv_gen;
            out_desc.ndead = l0_dv.ndead_total();
            out_desc.dv_max_xid = l0_dv.stream_xid_max;
            if (l0_dv.stream_flags & SIFT_DV_FLAG_ALL_SETTLED) != 0 {
                out_desc.flags |= SIFT_PART_FLAG_DV_SETTLED as u16;
            }
        }
    }

    res.rows_out = res.rows_in;
    res.granules_copied = ng_out as u64;
    res.granules_written = ng_out as u64;
    res.bytes_out = out_desc.nbytes;
    res.promoted = out_level > max_level;
    Ok(Some((out_desc, res)))
}
