#![forbid(unsafe_code)]

//! Safe column-delta stamp validation, legacy upgrade, DV subset checks,
//! and dictionary equality helpers backing `src/col/f2/preagg/cd_stamp.c`.

pub const SIFT_PREAGG_CD_MAGIC: u32 = 0x5043_4431;
pub const SIFT_GRANULE_STATE_MAGIC: u32 = 0x4753_5431;
pub const SIFT_GRANULE_STATE_VERSION: u16 = 2;
pub const SIFT_GSTATE_HDR_APPLIED: u16 = 1 << 1;
pub const SIFT_GSTATE_HAS_DV: u16 = 1 << 0;
pub const SIFT_GSTATE_HAS_DELTA: u16 = 1 << 1;
pub(crate) const SIFT_GSTATE_DV_SETTLED: u16 = 1 << 2;
pub const SIFT_GSTATE_EXACT_DIGEST: u16 = 1 << 3;
pub const SIFT_GSTATE_NO_DV_SLICE: u32 = u32::MAX;

/// Column-delta digest (`SiftPreaggCdDigest`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CdDigest {
    pub delta_cut: u64,
    pub h0: u64,
    pub h1: u64,
}

impl CdDigest {
    #[inline]
    pub const fn is_zero(&self) -> bool {
        self.h0 == 0 && self.h1 == 0
    }
}

/// Decoded legacy entry from `SEC_PREAGG_CD_STAMPS` (`SiftPreaggCdEntry`, 24 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LegacyCdEntry {
    pub slot: u32,
    pub h0: u64,
    pub h1: u64,
}

/// Decodes `SEC_PREAGG_CD_STAMPS` legacy section (`sift_preagg_cd_read`).
pub fn decode_legacy_cd_sec(raw: &[u8]) -> Option<Vec<LegacyCdEntry>> {
    if raw.len() < 8 {
        return None;
    }
    let magic = u32::from_le_bytes(raw[0..4].try_into().ok()?);
    let count = u32::from_le_bytes(raw[4..8].try_into().ok()?) as usize;
    if magic != SIFT_PREAGG_CD_MAGIC || raw.len() != 8 + count.checked_mul(24)? {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 8 + i * 24;
        let slot = u32::from_le_bytes(raw[off..off + 4].try_into().ok()?);
        let h0 = u64::from_le_bytes(raw[off + 8..off + 16].try_into().ok()?);
        let h1 = u64::from_le_bytes(raw[off + 16..off + 24].try_into().ok()?);
        out.push(LegacyCdEntry { slot, h0, h1 });
    }
    Some(out)
}

/// One planned granule-state entry (`SiftGranuleState` fields) for `sift_preagg_cd_serialize`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PlannedGranuleState {
    pub slot: u32,
    pub flags: u16,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
}

/// Builds non-empty `PlannedGranuleState` entries for `[0, ng)` (`sift_preagg_cd_serialize`).
/// Returns `(entries, has_any_delta)`.
pub fn build_cd_state_entries(
    digests: Option<&[CdDigest]>,
    dv_ndead: Option<&[u32]>,
    dv_gen: u64,
    dv_settled: bool,
    ng: usize,
) -> (Vec<PlannedGranuleState>, bool) {
    if ng == 0 || (digests.is_none() && dv_ndead.is_none()) {
        return (Vec::new(), false);
    }
    let mut entries = Vec::new();
    let mut has_delta = false;
    for g in 0..ng {
        let ndead = dv_ndead.and_then(|d| d.get(g).copied()).unwrap_or(0);
        let has_dv = ndead > 0;
        let dig = digests.and_then(|d| d.get(g).copied()).unwrap_or_default();
        let has_cd = !dig.is_zero();
        if has_cd {
            has_delta = true;
        }
        if !has_dv && !has_cd {
            continue;
        }
        let mut flags = 0u16;
        if has_dv {
            flags |= SIFT_GSTATE_HAS_DV;
            if dv_settled {
                flags |= SIFT_GSTATE_DV_SETTLED;
            }
        }
        if has_cd {
            flags |= SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST;
        }
        entries.push(PlannedGranuleState {
            slot: g as u32,
            flags,
            dv_gen: if has_dv { dv_gen } else { 0 },
            delta_cut: if has_cd { dig.delta_cut } else { 0 },
            hash_lo: if has_cd { dig.h0 } else { 0 },
            hash_hi: if has_cd { dig.h1 } else { 0 },
            ndead: if has_dv { ndead } else { 0 },
            dv_slice: if has_dv {
                g as u32
            } else {
                SIFT_GSTATE_NO_DV_SLICE
            },
        });
    }
    (entries, has_delta)
}

/// Checks whether a stored `SiftPartDict` matches an encoded `SiftDictEnc` (`same_dictionary`).
pub fn dicts_bytes_equal(stored: &[&[u8]], base: &[&[u8]]) -> bool {
    stored.len() == base.len() && stored.iter().zip(base.iter()).all(|(a, b)| a == b)
}

/// Checks whether every dead row in sorted slice `old_rows` is present in sorted slice `cur_rows`
/// (`sift_preagg_image_deletes_preserved`).
pub fn sorted_u16_subset(old_rows: &[u16], cur_rows: &[u16]) -> bool {
    let mut row = 0usize;
    for &b in cur_rows {
        if row == old_rows.len() {
            break;
        }
        if b == old_rows[row] {
            row += 1;
        }
    }
    row == old_rows.len()
}

#[derive(Debug)]
pub struct CdFoldedHeaderCheckArgs {
    pub payload_id: u64,
    pub rec_flags: u32,
    pub rec_is_slice: bool,
    pub logical_start: u32,
    pub range_len: u32,
    pub start_g: u32,
    pub span: u32,
    pub rec_dv_gen: u64,
    pub rec_ndead: u32,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub relevant_fold: bool,
    pub dv_aligned: bool,
    pub has_folded_gs: bool,
}
/// Evaluates the header preconditions for `sift_preagg_cd_folded_matches`.
/// Returns `Some(true)` if matched immediately (no granule scan needed),
/// `Some(false)` if rejected, or `None` if caller should proceed to per-granule comparison.
pub const fn cd_folded_header_check(
    CdFoldedHeaderCheckArgs {
        payload_id,
        rec_flags,
        rec_is_slice,
        logical_start,
        range_len,
        start_g,
        span,
        rec_dv_gen,
        rec_ndead,
        src_dv_gen,
        src_ndead,
        relevant_fold,
        dv_aligned,
        has_folded_gs,
    }: CdFoldedHeaderCheckArgs,
) -> Option<bool> {
    const SRC_PATCHED: u32 = 1 << 5;
    const UNSETTLED_DV: u32 = 1 << 6;
    const BATCH_CD: u32 = 1 << 12;
    const BATCH_DV: u32 = 1 << 8;

    if payload_id == 0 || (rec_flags & (SRC_PATCHED | UNSETTLED_DV)) != 0 {
        return Some(false);
    }
    if rec_is_slice
        && (start_g < logical_start
            || (start_g as u64) + (span as u64) > (logical_start as u64) + (range_len as u64))
    {
        return Some(false);
    }
    if (rec_dv_gen != src_dv_gen || rec_ndead != src_ndead)
        && (!dv_aligned
            || (rec_flags & BATCH_DV) == 0
            || rec_dv_gen > src_dv_gen
            || rec_ndead > src_ndead)
    {
        return Some(false);
    }
    if !relevant_fold {
        return Some((rec_flags & BATCH_CD) == 0);
    }
    if !has_folded_gs {
        return Some(false);
    }
    None
}

#[derive(Debug)]
pub struct CdFoldedGranMatchesArgs {
    pub f_has: bool,
    pub f_flags: u16,
    pub f_delta_cut: u64,
    pub fh0: u64,
    pub fh1: u64,
    pub a_has: bool,
    pub a_flags: u16,
    pub a_delta_cut: u64,
    pub ah0: u64,
    pub ah1: u64,
}
/// Compares one folded granule's projected digest against the applied granule state.
pub const fn cd_folded_gran_matches(
    CdFoldedGranMatchesArgs {
        f_has,
        f_flags,
        f_delta_cut,
        fh0,
        fh1,
        a_has,
        a_flags,
        a_delta_cut,
        ah0,
        ah1,
    }: CdFoldedGranMatchesArgs,
) -> bool {
    if !f_has && !a_has {
        return true;
    }
    f_has == a_has
        && (f_flags & SIFT_GSTATE_EXACT_DIGEST) != 0
        && (a_flags & SIFT_GSTATE_EXACT_DIGEST) != 0
        && f_delta_cut != 0
        && a_delta_cut != 0
        && f_delta_cut >= a_delta_cut
        && fh0 == ah0
        && fh1 == ah1
}
