//! Safe derived ledger record comparison, lower-bound search, epoch merging,
//! EpochTree layout/LZ4 codec, and metapage compat-flag transition logic
//! (`src/col/f2/derived/{ledger,ledger_epochs}.c`).

use core::cmp::Ordering;

use sift_f2_wire::caps::{
    SIFT_DERIVED_CONTRIB_NODE, SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_PAYLOAD_SLICE,
    SiftDerivedLinkMode, SiftDerivedState,
};
use sift_f2_wire::epoch_wire::{SiftDerivedEpoch, SiftDerivedResumeCursor};
use sift_f2_wire::tags::SIFT_PART_FLAG_DV_SETTLED;
use sift_host::SiftError;

use crate::record::INVALID_BLOCK_NUMBER;
use crate::v4::Lz4Codec;

pub(crate) const EPOCH_TREE_LEAF_CAP: usize = 254;
pub(crate) const EPOCH_TREE_LZ4_CAP: usize = 1024;
pub(crate) const EPOCH_TREE_PAYLOAD: usize = 8192 - 24 - 16 - 16; // 8136 bytes
pub(crate) const EPOCH_TREE_FLAG_LZ4: u16 = 1 << 0;

pub(crate) const SIFT_F21_PREAGG_GRANULE_DIR: u64 = 1 << 17;
pub(crate) const SIFT_F21_PREAGG_GRANULE_RANGES: u64 = 1 << 20;
pub(crate) const SIFT_F21_LOOKUP_REFS: u64 = 1 << 22;
pub const SIFT_F23_DERIVED_DIR_V3: u64 = 1 << 30;
pub(crate) const SIFT_F24_LOGICAL_LINEAGE: u64 = 1 << 44;
pub(crate) const SIFT_F24_DERIVED_PAYLOAD_SLICES: u64 = 1 << 37;
pub(crate) const SIFT_F24_DERIVED_DIAGNOSTICS: u64 = 1 << 48;
pub(crate) const SIFT_F24_CONTRIB_TREE: u64 = 1 << 45;
pub(crate) const SIFT_F24_SCOPE_ABSORBED: u64 = 1 << 54;
pub const SIFT_F25_DERIVED_EPOCH_TREE: u64 = 1 << 59;
pub const SIFT_ROCOMPAT_PREAGG_EXTREMA: u64 = 1 << 9;
pub(crate) const SIFT_ROCOMPAT_SCOPE_BASE_ROWS: u64 = 1 << 10;

use sift_abi::pg::BLCKSZ;
const SIFT_PAGE_PAYLOAD_U64: u64 = 8192 - 24 - 16;

/// Compares two derived records by `(src_gen, granule|derived_gen)` (`sift_derived_record_cmp`).
#[inline]
pub const fn compare_ledger_records(
    link_mode: u8,
    a_src_gen: u64,
    a_derived_gen: u64,
    a_granule: u32,
    b_src_gen: u64,
    b_derived_gen: u64,
    b_granule: u32,
) -> i32 {
    if a_src_gen != b_src_gen {
        return if a_src_gen < b_src_gen { -1 } else { 1 };
    }
    if link_mode == SiftDerivedLinkMode::GranuleLinks as u8 {
        if a_granule < b_granule {
            -1
        } else if a_granule > b_granule {
            1
        } else {
            0
        }
    } else if a_derived_gen < b_derived_gen {
        -1
    } else if a_derived_gen > b_derived_gen {
        1
    } else {
        0
    }
}

/// Validates a legacy `SiftDerivedLinkPage` header (`check_header` in `ledger.c`).
#[inline]
pub const fn check_legacy_link_page_header(
    page_used: usize,
    link_header_size: usize,
    legacy_record_bytes: usize,
    link_cap: usize,
    n: u16,
    derived_state: u8,
    link_mode: u8,
) -> bool {
    let nu = n as usize;
    page_used >= link_header_size
        && nu <= link_cap
        && page_used == link_header_size + nu * legacy_record_bytes
        && derived_state >= SiftDerivedState::Building as u8
        && derived_state <= SiftDerivedState::Stale as u8
        && link_mode >= SiftDerivedLinkMode::Part1To1 as u8
        && link_mode <= SiftDerivedLinkMode::MultiGen as u8
}

/// Computes slack bytes for a derived payload (`record_slack` in `ledger.c`).
#[inline]
pub const fn payload_slack_bytes(derived_gen: u64, nbytes: u64) -> u64 {
    if derived_gen == 0 || nbytes == 0 {
        return 0;
    }
    let pages = nbytes.div_ceil(SIFT_PAGE_PAYLOAD_U64);
    pages.saturating_mul(BLCKSZ as u64).saturating_sub(nbytes)
}

/// Returns true iff `src_gen` falls strictly before `cursor` (`sift_derived_cursor_before`).
#[inline]
pub const fn cursor_is_before(cursor: &SiftDerivedResumeCursor, src_gen: u64) -> bool {
    cursor.src_gen != 0
        && (src_gen < cursor.src_gen || (src_gen == cursor.src_gen && cursor.granule == 0))
}

/// Canonical `(part_id, src_gen)` epoch ordering (`sift_derived_epoch_cmp`).
#[inline]
pub fn cmp_epoch(a: &SiftDerivedEpoch, b: &SiftDerivedEpoch) -> Ordering {
    a.part_id
        .cmp(&b.part_id)
        .then_with(|| a.src_gen.cmp(&b.src_gen))
}

/// Builds a `SiftDerivedEpoch` from a base part descriptor (`sift_derived_epoch_of`).
#[inline]
pub const fn epoch_of_part(
    part_id: u32,
    part_gen: u64,
    dv_blk: u32,
    dv_gen: u64,
    ndead: u64,
    flags: u16,
) -> SiftDerivedEpoch {
    SiftDerivedEpoch {
        src_gen: part_gen,
        dv_gen: if dv_blk != INVALID_BLOCK_NUMBER {
            dv_gen
        } else {
            0
        },
        ndead,
        part_id,
        settled: if ((flags as u32) & SIFT_PART_FLAG_DV_SETTLED) != 0 {
            1
        } else {
            0
        },
    }
}

/// Merges `previous` sorted epochs with `settled` (sorting `settled` in place),
/// returning `(merged, any_has_dv)` (`merge_settled_epochs` in `ledger.c`).
pub fn merge_settled_epochs(
    previous: &[SiftDerivedEpoch],
    settled: &[SiftDerivedEpoch],
) -> (Vec<SiftDerivedEpoch>, bool) {
    let mut s_sorted = settled.to_vec();
    sift_host::sort::sort_by(&mut s_sorted[..], &mut |a, b| cmp_epoch(a, b));
    let mut out = Vec::with_capacity(previous.len() + s_sorted.len());
    let mut i = 0usize;
    let mut j = 0usize;
    let mut has_dv = false;
    while i < previous.len() || j < s_sorted.len() {
        let ord = if i == previous.len() {
            Ordering::Greater
        } else if j == s_sorted.len() {
            Ordering::Less
        } else {
            cmp_epoch(&previous[i], &s_sorted[j])
        };
        let pick = match ord {
            Ordering::Less => {
                let v = previous[i];
                i += 1;
                v
            }
            Ordering::Equal => {
                i += 1;
                let v = s_sorted[j];
                j += 1;
                v
            }
            Ordering::Greater => {
                let v = s_sorted[j];
                j += 1;
                v
            }
        };
        has_dv |= pick.dv_gen != 0;
        out.push(pick);
    }
    (out, has_dv)
}

/// Output of [`compute_ledger_publish_meta`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LedgerPublishMeta {
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub format_minor: u16,
}

#[derive(Debug)]
pub struct ComputeLedgerPublishMetaArgs {
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub format_minor: u16,
    pub directory: bool,
    pub v3: bool,
    pub v4: bool,
    pub has_diag: bool,
    pub has_lookup_refs: bool,
    pub has_slices: bool,
    pub has_contrib_node: bool,
    pub link_mode: u8,
    pub corr_ack_seq: u64,
    pub next_slice_id: u32,
    pub links_base_rows: bool,
    pub scope_absorbed: bool,
    pub f25_write_allowed: bool,
    pub f24_write_allowed: bool,
}
/// Computes updated metapage compat_flags, ro_compat_flags, and format_minor
/// on derived ledger publication (`sift_derived_ledger_write_below` in `ledger.c`).
pub const fn compute_ledger_publish_meta(
    ComputeLedgerPublishMetaArgs {
        mut compat_flags,
        mut ro_compat_flags,
        mut format_minor,
        directory,
        v3,
        v4,
        has_diag,
        has_lookup_refs,
        has_slices,
        has_contrib_node,
        link_mode,
        corr_ack_seq,
        next_slice_id,
        links_base_rows,
        scope_absorbed,
        f25_write_allowed,
        f24_write_allowed,
    }: ComputeLedgerPublishMetaArgs,
) -> LedgerPublishMeta {
    let was_f24 = format_minor >= 4;
    let clear_mask = SIFT_F21_PREAGG_GRANULE_DIR
        | SIFT_F23_DERIVED_DIR_V3
        | SIFT_F25_DERIVED_EPOCH_TREE
        | SIFT_F21_PREAGG_GRANULE_RANGES
        | SIFT_F21_LOOKUP_REFS
        | SIFT_F24_DERIVED_PAYLOAD_SLICES
        | SIFT_F24_CONTRIB_TREE
        | SIFT_F24_DERIVED_DIAGNOSTICS
        | SIFT_F24_SCOPE_ABSORBED;
    compat_flags &= !clear_mask;
    if v3 {
        compat_flags |= SIFT_F23_DERIVED_DIR_V3;
        if format_minor < 3 {
            format_minor = 3;
        }
        if v4 {
            compat_flags |= SIFT_F25_DERIVED_EPOCH_TREE;
            let target = if f25_write_allowed { 5 } else { 4 };
            if format_minor < target {
                format_minor = target;
            }
        }
        if corr_ack_seq != 0 || next_slice_id != 0 {
            compat_flags |= SIFT_F24_LOGICAL_LINEAGE;
            if format_minor < 4 {
                format_minor = 4;
            }
        }
        if has_diag {
            compat_flags |= SIFT_F24_DERIVED_DIAGNOSTICS;
            if format_minor < 4 {
                format_minor = 4;
            }
        }
    } else if directory {
        compat_flags |= SIFT_F21_PREAGG_GRANULE_DIR;
    }
    if link_mode == SiftDerivedLinkMode::GranuleLinks as u8 {
        compat_flags |= SIFT_F21_PREAGG_GRANULE_RANGES;
    }
    if has_lookup_refs {
        compat_flags |= SIFT_F21_LOOKUP_REFS;
    }
    if has_slices {
        compat_flags |= SIFT_F24_DERIVED_PAYLOAD_SLICES;
        if format_minor < 4 {
            format_minor = 4;
        }
    }
    if f25_write_allowed && was_f24 {
        if format_minor < 5 {
            format_minor = 5;
        }
    } else if f24_write_allowed && format_minor >= 1 && format_minor < 4 {
        format_minor = 4;
    }
    if has_contrib_node {
        compat_flags |= SIFT_F24_CONTRIB_TREE;
        if format_minor < 4 {
            format_minor = 4;
        }
    }
    ro_compat_flags |= SIFT_ROCOMPAT_PREAGG_EXTREMA
        | if links_base_rows {
            SIFT_ROCOMPAT_SCOPE_BASE_ROWS
        } else {
            0
        };
    if scope_absorbed {
        compat_flags |= SIFT_F24_SCOPE_ABSORBED;
        if format_minor < 4 {
            format_minor = 4;
        }
    }
    let _ = (
        SIFT_DERIVED_LOOKUP_REFS,
        SIFT_DERIVED_PAYLOAD_SLICE,
        SIFT_DERIVED_CONTRIB_NODE,
    );
    LedgerPublishMeta {
        compat_flags,
        ro_compat_flags,
        format_minor,
    }
}

/// Computes the count of reusable leading pages in `sift_derived_write_epochs`.
pub fn count_reusable_epoch_pages(
    new_epochs: &[SiftDerivedEpoch],
    old_epochs: &[SiftDerivedEpoch],
    old_blocks: &[u32],
    epoch_cap: usize,
    below: u32,
) -> usize {
    if epoch_cap == 0 {
        return 0;
    }
    let count = new_epochs.len().div_ceil(epoch_cap);
    let old_count = old_epochs.len().div_ceil(epoch_cap);
    if old_blocks.len() < old_count {
        return 0;
    }
    let base_blk_idx = old_blocks.len() - old_count;
    let limit = count.min(old_count);
    let mut reuse = 0usize;
    while reuse < limit {
        let start = reuse * epoch_cap;
        let n = epoch_cap.min(new_epochs.len() - start);
        let old_n = epoch_cap.min(old_epochs.len() - start);
        let blk = old_blocks[base_blk_idx + reuse];
        if n != old_n
            || (below != INVALID_BLOCK_NUMBER && blk >= below)
            || new_epochs[start..start + n] != old_epochs[start..start + n]
        {
            break;
        }
        reuse += 1;
    }
    reuse
}

fn epoch_slice_fits<C: Lz4Codec + ?Sized>(
    codec: &C,
    raw_bytes: &[u8],
    count: usize,
    allow_lz4: bool,
    scratch: &mut Vec<u8>,
) -> bool {
    if count <= EPOCH_TREE_LEAF_CAP {
        return true;
    }
    if !allow_lz4 || count > EPOCH_TREE_LZ4_CAP {
        return false;
    }
    scratch.resize(EPOCH_TREE_PAYLOAD, 0);
    matches!(codec.lz4_compress(raw_bytes, scratch), Ok(clen) if clen > 0 && clen <= EPOCH_TREE_PAYLOAD)
}

/// Plans fence-preserving CoW leaf boundaries for an EpochTree (`epoch_tree_layout` in `ledger_epochs.c`).
/// Returns `(leaf_end, leaf_prior)`.
pub fn plan_epoch_tree_layout<C: Lz4Codec + ?Sized>(
    codec: &C,
    epochs: &[SiftDerivedEpoch],
    epochs_raw: &[u8],
    old_epochs: Option<&[SiftDerivedEpoch]>,
    old_leaf_end: &[usize],
    old_levels: i32,
    allow_lz4: bool,
) -> (Vec<usize>, Vec<i32>) {
    let nitems = epochs.len();
    if nitems == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut scratch = Vec::new();
    if epoch_slice_fits(codec, epochs_raw, nitems, allow_lz4, &mut scratch) {
        let p0 = if old_levels == 1 && old_leaf_end.len() == 1 {
            0
        } else {
            -1
        };
        return (vec![nitems], vec![p0]);
    }
    let old_ep = old_epochs.unwrap_or(&[]);
    let have_old = old_levels > 0 && !old_ep.is_empty() && !old_leaf_end.is_empty();
    let old_leaf_start = |at: usize| -> usize { if at == 0 { 0 } else { old_leaf_end[at - 1] } };
    let mut end: Vec<usize> = Vec::new();
    let mut prior: Vec<i32> = Vec::new();
    let mut start = 0usize;
    let mut next = 0usize;
    let mut match_idx = -1i32;
    let mut fence = if have_old {
        old_ep[0]
    } else {
        SiftDerivedEpoch::default()
    };

    let commit = |bound: usize,
                  m: i32,
                  end: &mut Vec<usize>,
                  prior: &mut Vec<i32>,
                  scratch: &mut Vec<u8>| {
        let leaves = end.len();
        let prev_start = if leaves <= 1 { 0 } else { end[leaves - 2] };
        if leaves > 0
            && epoch_slice_fits(
                codec,
                &epochs_raw[prev_start * 32..bound * 32],
                bound - prev_start,
                allow_lz4,
                scratch,
            )
        {
            end[leaves - 1] = bound;
            prior[leaves - 1] = -1;
        } else {
            prior.push(m);
            end.push(bound);
        }
    };

    for i in 0..nitems {
        let mut equal = -1i32;
        if have_old {
            while next < old_leaf_end.len() {
                let cmp = cmp_epoch(&epochs[i], &fence);
                if cmp == Ordering::Less {
                    break;
                }
                if cmp == Ordering::Equal {
                    equal = next as i32;
                }
                next += 1;
                if next < old_leaf_end.len() {
                    let s = old_leaf_start(next);
                    if s < old_ep.len() {
                        fence = old_ep[s];
                    }
                }
            }
        }
        if i > start
            && (equal >= 0
                || !epoch_slice_fits(
                    codec,
                    &epochs_raw[start * 32..(i + 1) * 32],
                    i - start + 1,
                    allow_lz4,
                    &mut scratch,
                ))
        {
            commit(i, match_idx, &mut end, &mut prior, &mut scratch);
            start = i;
        }
        if start == i {
            match_idx = equal;
        }
    }
    commit(nitems, match_idx, &mut end, &mut prior, &mut scratch);
    (end, prior)
}

/// Encodes an EpochTree leaf payload (raw or LZ4-compressed) into `dst`.
/// Returns `(bytes_written, flags)`.
pub fn encode_epoch_leaf_payload<C: Lz4Codec + ?Sized>(
    codec: &C,
    raw_epochs: &[u8],
    count: usize,
    allow_lz4: bool,
    dst: &mut [u8],
) -> Result<(usize, u16), SiftError> {
    if count <= EPOCH_TREE_LEAF_CAP {
        if dst.len() < raw_epochs.len() {
            return Err(SiftError::invalid("epoch leaf dst too small"));
        }
        dst[..raw_epochs.len()].copy_from_slice(raw_epochs);
        return Ok((raw_epochs.len(), 0));
    }
    if !allow_lz4 || count > EPOCH_TREE_LZ4_CAP {
        return Err(SiftError::invariant(
            "EpochTree leaf exceeds uncompressed capacity without LZ4",
        ));
    }
    let clen = codec.lz4_compress(raw_epochs, dst)?;
    if clen == 0 || clen > EPOCH_TREE_PAYLOAD {
        return Err(SiftError::corrupt_index(
            "planned LZ4 EpochTree leaf did not fit",
        ));
    }
    Ok((clen, EPOCH_TREE_FLAG_LZ4))
}

/// Decodes and validates an EpochTree leaf payload (raw or LZ4) and verifies
/// strict ascending `(part_id, src_gen)` order against optional `prev_epoch`.
pub fn decode_epoch_leaf_payload<C: Lz4Codec + ?Sized>(
    codec: &C,
    src: &[u8],
    count: usize,
    is_lz4: bool,
    prev_epoch: Option<SiftDerivedEpoch>,
) -> Result<(Vec<u8>, SiftDerivedEpoch), SiftError> {
    let raw_bytes = count * 32;
    let out = if is_lz4 {
        let mut buf = vec![0u8; raw_bytes];
        codec.lz4_decompress(src, &mut buf)?;
        buf
    } else {
        if src.len() != raw_bytes {
            return Err(SiftError::corrupt_index(
                "EpochTree leaf byte length mismatch",
            ));
        }
        src.to_vec()
    };
    let mut prev = prev_epoch;
    for i in 0..count {
        let b = &out[i * 32..(i + 1) * 32];
        let ep = SiftDerivedEpoch {
            src_gen: u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            dv_gen: u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
            ndead: u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]),
            part_id: u32::from_le_bytes([b[24], b[25], b[26], b[27]]),
            settled: u32::from_le_bytes([b[28], b[29], b[30], b[31]]),
        };
        if let Some(p) = prev
            && cmp_epoch(&p, &ep) != Ordering::Less
        {
            return Err(SiftError::corrupt_index(
                "unordered Format 2.5 EpochTree entries",
            ));
        }
        prev = Some(ep);
    }
    Ok((out, prev.unwrap_or_default()))
}
