//! Pure Format 2 inspection & maintenance-status computation helpers
//! (`#![forbid(unsafe_code)]`, replacing pure logic in `src/core/f2/inspect.c`).

use sift_f2_fsm::wire::{
    SIFT_FSM_NCLASSES, SIFT_TAIL_SHRINK_FREE_PCT, SIFT_TAIL_SHRINK_MIN_BLOCKS, class_blocks,
};
use sift_f2_wire::caps::SIFT_COMPAT_PACK_OWNERS;
use sift_f2_wire::page::BLCKSZ;

use crate::wire::SiftPartDesc;

/// Summarizes `FsmStats` into `(reusable_blocks, reusable_extents, largest_extent)`
/// (`inspect.c:sift_f2_inspect_free`).
pub fn summarize_free_classes(
    class_blocks_arr: &[u64; SIFT_FSM_NCLASSES],
    class_extents_arr: &[u32; SIFT_FSM_NCLASSES],
) -> (u64, u64, u32) {
    let mut reusable_blocks = 0u64;
    let mut reusable_extents = 0u64;
    let mut largest_extent = 0u32;
    for k in 0..SIFT_FSM_NCLASSES {
        reusable_blocks = reusable_blocks.saturating_add(class_blocks_arr[k]);
        reusable_extents = reusable_extents.saturating_add(u64::from(class_extents_arr[k]));
        if class_extents_arr[k] > 0 {
            largest_extent = class_blocks(k);
        }
    }
    (reusable_blocks, reusable_extents, largest_extent)
}

/// Computes `L0` backlog `(l0_count, l0_bytes, settled_bytes)` over a partition's parts
/// (`inspect.c:l0_backlog_visit`).
pub fn tally_l0_backlog(parts: &[SiftPartDesc]) -> (i32, u64, u64) {
    let mut l0_count = 0i32;
    let mut l0_bytes = 0u64;
    let mut settled = 0u64;
    for p in parts {
        if p.level == 0 {
            l0_count += 1;
            l0_bytes = l0_bytes.saturating_add(p.nbytes);
        } else {
            settled = settled.saturating_add(p.nbytes);
        }
    }
    (l0_count, l0_bytes, settled)
}

/// Computes `MaintainResult` delta counters from before/after shapes (`inspect.c:f2_result`).
/// Returns `(dead_rows, promoted, merged)`.
#[inline]
pub const fn compute_maintain_result(
    before_dead: u64,
    after_dead: u64,
    before_slabs: i64,
    after_slabs: i64,
    before_parts: i64,
    after_parts: i64,
) -> (i64, i32, i32) {
    let dead_rows = if before_dead > after_dead {
        (before_dead - after_dead) as i64
    } else {
        0
    };
    let promoted = if before_slabs > after_slabs {
        (before_slabs - after_slabs) as i32
    } else {
        0
    };
    let merged_raw = before_parts + (promoted as i64) - after_parts;
    let merged = if merged_raw > 0 { merged_raw as i32 } else { 0 };
    (dead_rows, promoted, merged)
}

#[derive(Debug)]
pub struct ComputeStatusBytesArgs {
    pub compat_flags: u64,
    pub relation_blocks: i64,
    pub high_water: i64,
    pub free_blocks: i64,
    pub reusable_blocks: i64,
    pub tail_blocks: i64,
    pub data_bytes: i64,
    pub scope_bytes: i64,
    pub skip_bytes: i64,
    pub slack_bytes: i64,
}
/// Computes `fill_f2` tail-shrink-due flag and metadata bytes (`inspect.c:fill_f2`).
pub const fn compute_status_bytes(
    ComputeStatusBytesArgs {
        compat_flags,
        relation_blocks,
        high_water,
        free_blocks,
        reusable_blocks,
        tail_blocks,
        data_bytes,
        scope_bytes,
        skip_bytes,
        slack_bytes,
    }: ComputeStatusBytesArgs,
) -> (bool, i64, i64, i64) {
    let size = relation_blocks * (BLCKSZ as i64);
    let free_bytes = free_blocks * (BLCKSZ as i64);
    let tail_due = (compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0
        && reusable_blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS as i64
        && reusable_blocks * 100 >= (SIFT_TAIL_SHRINK_FREE_PCT as i64) * high_water
        && (tail_blocks > 0 || relation_blocks > high_water);
    let raw_meta = size - data_bytes - scope_bytes - skip_bytes - free_bytes - slack_bytes;
    let meta_bytes = if raw_meta > 0 { raw_meta } else { 0 };
    let used_bytes = size - free_bytes - slack_bytes;
    (tail_due, meta_bytes, used_bytes, size)
}

/// Maps `Due` enum code to its SQL status string (`inspect.c:due_names`).
pub const fn due_name(due: u32) -> Option<&'static str> {
    match due {
        1 => Some("slab_flush"),
        2 | 6 => Some("pend_del"),
        3 => Some("col_delta_fold"),
        4 => Some("l0_compact"),
        5 => Some("dead_rewrite"),
        7 => Some("scope_refresh"),
        8 => Some("split"),
        9 => Some("merge"),
        10 => Some("tail_shrink"),
        _ => None,
    }
}

/// C-ABI section directory entry mirror (`SiftSecDirEntry`, 24 bytes).
pub use sift_abi::ffi::CSiftSecDirEntry as CSecDirEntry;

const SEC_GRANULES: u16 = 0x0003;
const SEC_PREAGG: u16 = 0x0201;
const SEC_PREAGG_SUPER: u16 = 0x0202;
const SEC_PREAGG_ROLLUP: u16 = 0x0203;
const SEC_PREAGG_EXCEPT: u16 = 0x0204;
const SEC_SKIP_INDEX: u16 = 0x020B;
const SEC_DERIVED_LIST: u16 = 0x0210;
const SEC_LOOKUP_DEPS: u16 = 0x021B;
const SEC_LOOKUP_RAW_CUBE: u16 = 0x021C;
const SEC_PREAGG_CONTRIB: u16 = 0x0220;
const SEC_PREAGG_CELL_COUNTS: u16 = 0x0221;
const SEC_LOOKUP_ROUTE: u16 = 0x0222;
const SIFT_SEC_FLAG_INLINE: u16 = 1 << 1;

/// Sums pre-aggregate / derived section bytes (`preagg_bytes` in `inspect.c`).
pub fn preagg_section_bytes(secs: &[CSecDirEntry]) -> u64 {
    let mut n = 0u64;
    for s in secs {
        if matches!(
            s.tag,
            SEC_DERIVED_LIST
                | SEC_LOOKUP_DEPS
                | SEC_LOOKUP_RAW_CUBE
                | SEC_LOOKUP_ROUTE
                | SEC_PREAGG_CONTRIB
                | SEC_PREAGG_CELL_COUNTS
                | SEC_PREAGG
                | SEC_PREAGG_SUPER
                | SEC_PREAGG_ROLLUP
                | SEC_PREAGG_EXCEPT
        ) {
            n = n.saturating_add(s.len);
        }
    }
    n
}

/// Summarizes non-inline section sizes into `(data_bytes, skip_bytes, slack_bytes)`
/// (`part_sizes` in `inspect.c`).
pub fn part_section_sizes(secs: &[CSecDirEntry], stream_bytes: u64) -> (i64, i64, i64) {
    let mut counted = 0u64;
    let mut data_bytes = 0u64;
    let mut skip_bytes = 0u64;
    for s in secs {
        if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
            continue;
        }
        counted = counted.saturating_add(s.len);
        if s.tag == SEC_GRANULES {
            data_bytes = data_bytes.saturating_add(s.len);
        } else if s.tag == SEC_SKIP_INDEX {
            skip_bytes = skip_bytes.saturating_add(s.len);
        }
    }
    let payload_per_page = sift_f2_wire::page::SIFT_PAGE_PAYLOAD as u64;
    let payload_pages = stream_bytes.div_ceil(payload_per_page);
    let slack = (payload_pages * (BLCKSZ as u64)).wrapping_sub(counted) as i64;
    (data_bytes as i64, skip_bytes as i64, slack)
}

/// Summarizes partition level/temperature counts (`tally_partition` in `inspect.c`).
/// Returns `(l0, l1, l2, hot_clamped, cold)`.
pub fn tally_part_levels(parts: &[SiftPartDesc]) -> (i32, i32, i32, i32, i32) {
    const FLAG_TIME_HOT: u16 = 1 << 5;
    const FLAG_TIME_COLD: u16 = 1 << 6;
    let (mut l0, mut l1, mut l2, mut hot, mut cold) = (0i32, 0i32, 0i32, 0u32, 0i32);
    for p in parts {
        match p.level {
            0 => l0 += 1,
            1 => l1 += 1,
            _ => l2 += 1,
        }
        if (p.flags & FLAG_TIME_HOT) != 0 {
            hot += 1;
        }
        if (p.flags & FLAG_TIME_COLD) != 0 {
            cold += 1;
        }
    }
    (l0, l1, l2, hot.min(u32::from(u16::MAX)) as i32, cold)
}

/// Maps Format 2 build subphase ID to its display name (`sift_f2_ambuildphasename` in `progress.c`).
pub const fn f2_build_phase_name(phase: i64) -> Option<&'static str> {
    match phase {
        1 => Some("initializing"),
        10 => Some("sampling schema and key order"),
        11 => Some("scanning table"),
        12 => Some("writing parts"),
        13 => Some("building scope summaries"),
        14 => Some("installing change tracking"),
        _ => None,
    }
}

/// Maps `SIFT_XLOG_*` opcode to its `rm_identify` name (`vm_identify` in `vm_xlog.c`).
pub const fn vm_xlog_identify(info: u8) -> Option<&'static str> {
    match info & 0xF0 {
        0x10 => Some("VM_SET"),
        0x20 => Some("VM_CLEAR"),
        0x30 => Some("CD_APPEND"),
        0x40 => Some("CD_APPEND_ONE"),
        0x50 => Some("L0_APPEND"),
        0x60 => Some("PD_APPEND"),
        0x70 => Some("MF_INIT"),
        0x80 => Some("STRUCT_REUSE"),
        0x90 => Some("PART_TAIL_SET"),
        0xA0 => Some("CDDIR_APPEND"),
        _ => None,
    }
}

/// Maps granule chunk encoding (`ref->enc & 0x00FF`) to `SiftF2CodecClass` (`progress.c`).
#[inline]
pub const fn f2_codec_class(enc: u16) -> u32 {
    match enc & 0x00FF {
        // SIFT_CENC_INT_CONST (4) | SIFT_CENC_ALL_NULL (9)
        4 | 9 => 0,
        // SIFT_CENC_INT_FOR (2) | SIFT_CENC_INT_DELTA (3)
        2 | 3 => 1,
        // SIFT_CENC_BOOL_BITS (10) | SIFT_CENC_RLE (15)
        10 | 15 => 2,
        // SIFT_CENC_STR_INLINE (6) | SIFT_CENC_STR_VIEW (18)
        6 | 18 => 3,
        _ => 4,
    }
}

/// Maps `SiftIoMode` to `(read_stream_flags_bits, paced, strategy_kind)` (`io_stream.c`).
/// `strategy_kind`: 0 = none, 1 = bulkread ring (if `use_ring`), 2 = vacuum.
#[inline]
pub const fn io_stream_mode_policy(mode: u32, nblocks: u64, nbuffers: i32) -> (u8, bool, u8) {
    // mode: 0 = FULL_SEQ, 1 = MAINT_SEQ, 2 = SELECTIVE, else DEFAULT
    let min_ring = {
        let q = if nbuffers > 0 {
            (nbuffers as u64) / 4
        } else {
            0
        };
        if q > 16 { q } else { 16 }
    };
    let use_ring = nblocks > 0 && nblocks >= min_ring;
    match mode {
        0 => (1, false, if use_ring { 1 } else { 0 }),
        1 => (2, true, 2),
        2 => (3, false, 0),
        _ => (0, false, 0),
    }
}

/// Counts live (non-successor) pending delete records and optionally extracts their masked TIDs
/// (`partition_dirty_rows` & `partition_pend_index` in `inspect.c`).
pub fn extract_live_pend_tids(raw_tids: &[u64]) -> Vec<u64> {
    const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;
    const SIFT_PD_TID_MASK: u64 = (1u64 << 48) - 1;
    raw_tids
        .iter()
        .filter(|&&t| (t & SIFT_PD_TID_SUCC) == 0)
        .map(|&t| t & SIFT_PD_TID_MASK)
        .collect()
}

/// Extracts quarantine error code and NUL-terminated reason bytes from Block 0 fields
/// (`sift_f2_quarantine_info` in `inspect.c`).
pub fn extract_quarantine_info(
    state_flags: u32,
    maint_errcode: u32,
    maint_errmsg: &[u8],
) -> Option<(i32, Vec<u8>)> {
    const FLAG_QUARANTINED: u32 = 1 << 0;
    const FLAG_QUARANTINE_INFO: u32 = 1 << 1;
    if (state_flags & (FLAG_QUARANTINED | FLAG_QUARANTINE_INFO))
        != (FLAG_QUARANTINED | FLAG_QUARANTINE_INFO)
    {
        return None;
    }
    let len = maint_errmsg
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(maint_errmsg.len());
    Some((maint_errcode as i32, maint_errmsg[..len].to_vec()))
}

#[derive(Debug)]
pub struct ComputeSpaceF2BlocksArgs {
    pub reusable_blocks: u64,
    pub reusable_extents: u64,
    pub quarantine_blocks: u64,
    pub quarantine_extents: u64,
    pub struct_pending_blocks: u64,
    pub eff_hw: u32,
    pub relation_blocks: u32,
    pub cow_dead_bytes: u64,
}
/// Computes `space_f2` block accounting (`inspect.c:space_f2`).
pub const fn compute_space_f2_blocks(
    ComputeSpaceF2BlocksArgs {
        reusable_blocks,
        reusable_extents,
        quarantine_blocks,
        quarantine_extents,
        struct_pending_blocks,
        eff_hw,
        relation_blocks,
        cow_dead_bytes,
    }: ComputeSpaceF2BlocksArgs,
) -> (i64, i64, i64, i64) {
    let free_extents = (reusable_extents + quarantine_extents + struct_pending_blocks) as i64;
    let pending_blocks = (quarantine_blocks + struct_pending_blocks) as i64;
    let mut free_blocks = (reusable_blocks as i64) + pending_blocks;
    let _ = relation_blocks;
    let mut used_blocks = if (eff_hw as u64) > (free_blocks as u64) {
        ((eff_hw as u64) - (free_blocks as u64)) as i64
    } else {
        0
    };
    if cow_dead_bytes > 0 {
        let dead_blocks = (cow_dead_bytes / (BLCKSZ as u64)) as i64;
        let clamped = if dead_blocks < used_blocks {
            dead_blocks
        } else {
            used_blocks
        };
        free_blocks += clamped;
        used_blocks -= clamped;
    }
    (free_extents, pending_blocks, free_blocks, used_blocks)
}

/// Stamps quarantine flags, SQL error code, and UTF-8-truncated reason directly onto Block 0
/// and reseals its CRC32C (`stamp_flag` in `inspect.c`).
pub fn stamp_quarantine_meta_page(page: &mut [u8; BLCKSZ], sqlerrcode: i32, reason: &str) {
    use crate::wire::{SIFT_COL_MAINT_ERR_LEN, SiftColMetaPageData};
    use core::mem::offset_of;
    use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;

    const STATE_FLAGS_OFF: usize = offset_of!(SiftColMetaPageData, state_flags);
    const MAINT_ERRCODE_OFF: usize = offset_of!(SiftColMetaPageData, maint_errcode);
    const MAINT_ERRMSG_OFF: usize = offset_of!(SiftColMetaPageData, maint_errmsg);
    const FLAG_QUARANTINED: u32 = 1 << 0;
    const FLAG_QUARANTINE_INFO: u32 = 1 << 1;

    let payload = &mut page[SIFT_PAGE_DATA_OFFSET..];
    let struct_size = usize::from(crate::le::u16_at(payload, 10));
    let mut flags = crate::le::u32_at(payload, STATE_FLAGS_OFF) | FLAG_QUARANTINED;
    if sqlerrcode != 0 || !reason.is_empty() {
        flags |= FLAG_QUARANTINE_INFO;
        crate::le::put_u32_at(payload, MAINT_ERRCODE_OFF, sqlerrcode as u32);
        let msg_end = (MAINT_ERRMSG_OFF + SIFT_COL_MAINT_ERR_LEN).min(struct_size);
        payload[MAINT_ERRMSG_OFF..msg_end].fill(0);
        if !reason.is_empty() && msg_end > MAINT_ERRMSG_OFF + 1 {
            let max_bytes = msg_end - MAINT_ERRMSG_OFF - 1;
            let mut cut = reason.len().min(max_bytes);
            while cut > 0 && !reason.is_char_boundary(cut) {
                cut -= 1;
            }
            payload[MAINT_ERRMSG_OFF..MAINT_ERRMSG_OFF + cut]
                .copy_from_slice(&reason.as_bytes()[..cut]);
        }
    }
    crate::le::put_u32_at(payload, STATE_FLAGS_OFF, flags);
    crate::meta::meta_seal_buf(page, struct_size);
}
