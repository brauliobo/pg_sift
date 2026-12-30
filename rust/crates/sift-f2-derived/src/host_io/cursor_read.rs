#![forbid(unsafe_code)]

//! Safe single-page cursor directory node reader (`read_cursor_node` + `probe_leaf`
//! in `src/col/f2/derived/ledger_dir.c`).

use sift_f2_wire::caps::SiftDerivedLinkMode;
use sift_f2_wire::epoch_wire::{
    DIR_HEADER, DerivedBranchEntry, GRANULE_DIR_LEVELS, LEAF_CAP, V4_BRANCH_CAP_V2,
    V4_BRANCH_ENTRY_V2_BYTES, V4_LEAF_LZ4_CAP,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;

use crate::dir_codec::{check_dir_record, check_v3_branch};
use crate::epoch_tree::inline_epoch_bytes;
use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER};
use crate::v4::Lz4Codec;
use crate::v4::V4LeafReadMode;
use crate::v4::decode_v4_leaf;

use super::dir_read::{
    DecodedDirRoot, check_non_root_magic, decode_branch_entries_stride, decode_root_header,
    parse_dir_page_prefix,
};
use super::epochs::{read_epoch_chain_io, read_epoch_tree_io};
use super::{DerivedPageHost, corrupt_blk};

/// Decoded single cursor node (`read_cursor_node` + `probe_leaf` in `ledger_dir.c`).
#[derive(Clone, Debug)]
pub struct CursorNodeOut {
    pub root: Option<DecodedDirRoot>,
    pub level: usize,
    pub v3_branches: Vec<DerivedBranchEntry>,
    pub v2_branches: Vec<u32>,
    pub leaf_records: Vec<[u8; 384]>,
    pub fence_first_gen: u64,
    pub fence_first_gran: u32,
    pub fence_last_gen: u64,
    pub fence_last_end: u64,
    pub store_leaf: bool,
    pub epoch_pages_read: u64,
}

/// Reads and validates a single directory page for `SiftDerivedCursor`
/// (`read_cursor_node` + `probe_leaf` in `src/col/f2/derived/ledger_dir.c`).
pub fn read_cursor_node_io<H: DerivedPageHost, C: Lz4Codec>(
    host: &mut H,
    lz4: &C,
    blk: u32,
    root_gen: u64,
    nrecords: usize,
    shape_levels: usize,
    shape_fan: usize,
    shape_count: &[i32; GRANULE_DIR_LEVELS],
    shape_keyed: bool,
    shape_v3: bool,
    shape_v4: bool,
    link_mode: u8,
    packed: bool,
    slices: bool,
    level_opt: Option<usize>,
    at: usize,
    wanted_gen: u64,
    wanted_granule: u32,
) -> Result<CursorNodeOut, SiftError> {
    let mut raw = [0u8; BLCKSZ];
    host.read_page(blk, &mut raw)?;
    let is_root = level_opt.is_none();
    let (payload, magic, pg_level, n, ordinal) =
        parse_dir_page_prefix(&raw, blk, if is_root { root_gen } else { 0 })?;

    let (root_out, level, extra, eff_keyed, eff_v3, eff_v4, eff_levels, eff_fan, eff_count, eff_lm) =
        if is_root {
            let (dr, ex) = decode_root_header(blk, payload, nrecords, shape_v3, shape_v4)?;
            let top = dr.levels - 1;
            let k = dr.keyed;
            let v3 = dr.v3;
            let v4 = dr.v4;
            let lv = dr.levels;
            let fan = dr.fan;
            let cnt = dr.count;
            let lm = dr.link_mode;
            (Some(dr), top, ex, k, v3, v4, lv, fan, cnt, lm)
        } else {
            check_non_root_magic(blk, magic, shape_v4, shape_v3, shape_keyed)?;
            (
                None,
                level_opt.unwrap_or(0),
                0usize,
                shape_keyed,
                shape_v3,
                shape_v4,
                shape_levels,
                shape_fan,
                *shape_count,
                link_mode,
            )
        };

    let stamps = if let Some(ref dr) = root_out
        && extra > 0
    {
        inline_epoch_bytes(&dr.fields.validated)
    } else {
        0
    };
    let v4_leaf_hash = eff_v4
        && (root_out
            .as_ref()
            .is_some_and(DecodedDirRoot::v4_has_leaf_hash)
            || eff_fan == V4_BRANCH_CAP_V2);
    let leaf_cap = if eff_v4 { V4_LEAF_LZ4_CAP } else { LEAF_CAP };
    let mut v4_recs: Vec<DerivedRecord> = Vec::new();
    let bytes = if eff_v4 && level == 0 {
        if payload.len() < DIR_HEADER + extra + stamps || payload.len() > SIFT_PAGE_PAYLOAD {
            return Err(corrupt_blk(blk, "Format 2.5 derived directory page"));
        }
        let leaf_avail = &payload[DIR_HEADER + extra..payload.len() - stamps];
        let res = decode_v4_leaf(
            lz4,
            blk,
            leaf_avail,
            n,
            V4LeafReadMode::DecodeAll(&mut v4_recs),
        )?;
        res.used_bytes
    } else {
        let esz = if level == 0 {
            384
        } else if v4_leaf_hash {
            V4_BRANCH_ENTRY_V2_BYTES
        } else if eff_v3 {
            24
        } else {
            4
        };
        n * esz
    };

    let expected_cnt = if level == 0 {
        LEAF_CAP.min(nrecords.saturating_sub(at * LEAF_CAP))
    } else {
        eff_fan.min((eff_count[level - 1] as usize).saturating_sub(at * eff_fan))
    };
    if pg_level != level
        || payload.len() != DIR_HEADER + extra + bytes + stamps
        || DIR_HEADER + extra + bytes + stamps > SIFT_PAGE_PAYLOAD
        || ((!eff_keyed || (!is_root && level > 0)) && ordinal != at as u32)
        || (!eff_keyed && n != expected_cnt)
        || if level == 0 {
            n > leaf_cap || (n == 0 && (!is_root || nrecords > 0)) || n > nrecords
        } else {
            n != expected_cnt
        }
    {
        return Err(corrupt_blk(blk, "derived directory page"));
    }

    let entries = &payload[DIR_HEADER + extra..DIR_HEADER + extra + bytes];
    let mut epoch_pages_read = 0u64;
    if let Some(ref dr) = root_out
        && eff_v3
        && dr.fields.resume.src_gen == 0
        && dr.fields.validated.count as usize > nrecords
        && dr.fields.validated.head != INVALID_BLOCK_NUMBER
    {
        if eff_v4 {
            let er = read_epoch_tree_io(
                host,
                lz4,
                &dr.fields.validated,
                dr.epoch_levels,
                dr.epoch_pages,
                None,
                false,
            )?;
            epoch_pages_read = er.pages_read;
        } else {
            let er = read_epoch_chain_io(host, &dr.fields.validated, None, false)?;
            epoch_pages_read = er.pages_read;
        }
    }

    if level > 0 {
        let (v3_branches, v2_branches) = if eff_v3 {
            let (bents, _) = decode_branch_entries_stride(entries, n, v4_leaf_hash);
            host.note_v3_check_branch();
            check_v3_branch(&bents, is_root, nrecords as i32)
                .map_err(|msg| SiftError::corrupt_index(format!("Block {blk}: {msg}")))?;
            (bents, Vec::new())
        } else {
            let mut b2 = Vec::with_capacity(n);
            for i in 0..n {
                b2.push(u32::from_le_bytes(
                    entries[i * 4..i * 4 + 4].try_into().unwrap_or([0; 4]),
                ));
            }
            (Vec::new(), b2)
        };
        return Ok(CursorNodeOut {
            root: root_out,
            level,
            v3_branches,
            v2_branches,
            leaf_records: Vec::new(),
            fence_first_gen: 0,
            fence_first_gran: 0,
            fence_last_gen: 0,
            fence_last_end: 0,
            store_leaf: false,
            epoch_pages_read,
        });
    }

    let mut leaf_raw: Vec<[u8; 384]> = Vec::with_capacity(n);
    let mut parsed: Vec<DerivedRecord> = Vec::with_capacity(n);
    if eff_v4 {
        for r in &v4_recs {
            let mut rb = [0u8; 384];
            r.encode(&mut rb)?;
            leaf_raw.push(rb);
            parsed.push(*r);
        }
    } else {
        for i in 0..n {
            let mut rb = [0u8; 384];
            rb.copy_from_slice(&entries[i * 384..(i + 1) * 384]);
            parsed.push(DerivedRecord::decode(&rb)?);
            leaf_raw.push(rb);
        }
    }
    if eff_keyed && !is_root && n > 0 && ordinal != parsed[0].link.src_gen as u32 {
        return Err(corrupt_blk(blk, "derived directory generation"));
    }
    for (i, rec) in parsed.iter().enumerate() {
        let prev = if i > 0 { Some(&parsed[i - 1]) } else { None };
        if !check_dir_record(eff_lm, rec, prev, packed, slices, i == 0 && at > 0) {
            return Err(SiftError::corrupt_index(
                "An invalid record is in the derived directory.",
            ));
        }
    }
    let (f_first_gen, f_first_gran, f_last_gen, f_last_end, store_leaf) = if n > 0 {
        let first = &parsed[0];
        let last = &parsed[n - 1];
        let last_end = if eff_lm == SiftDerivedLinkMode::GranuleLinks as u8 {
            u64::from(last.granule) + u64::from(last.granule_span())
        } else {
            1
        };
        let keep = eff_v3
            || eff_levels <= 1
            || crate::dir_codec::fence_compare(
                first.link.src_gen,
                first.granule,
                last.link.src_gen,
                last_end,
                wanted_gen,
                wanted_granule,
            ) == 0;
        (
            first.link.src_gen,
            first.granule,
            last.link.src_gen,
            last_end,
            keep,
        )
    } else {
        (0, 0, 0, 0, false)
    };
    Ok(CursorNodeOut {
        root: root_out,
        level: 0,
        v3_branches: Vec::new(),
        v2_branches: Vec::new(),
        leaf_records: if store_leaf { leaf_raw } else { Vec::new() },
        fence_first_gen: f_first_gen,
        fence_first_gran: f_first_gran,
        fence_last_gen: f_last_gen,
        fence_last_end: f_last_end,
        store_leaf,
        epoch_pages_read,
    })
}
