#![forbid(unsafe_code)]

//! Safe column-delta stamp validation, legacy upgrade, DV subset checks,
//! and dictionary equality helpers backing `src/col/f2/preagg/cd_stamp.c`.

use crate::contrib_cd_abi_types::SiftGranuleStateC;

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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CdDigest {
    pub delta_cut: u64,
    pub h0: u64,
    pub h1: u64,
}

const _: () = assert!(size_of::<CdDigest>() == 24);

impl CdDigest {
    #[inline]
    pub const fn is_zero(&self) -> bool {
        self.h0 == 0 && self.h1 == 0
    }
}

/// Granule states of a `SEC_PREAGG_CD_STAMPS` section, which stores a slot and an exact digest per entry.
pub fn legacy_cd_states(raw: &[u8]) -> Option<impl ExactSizeIterator<Item = SiftGranuleStateC>> {
    const ENTRY: usize = 24;
    let (header, entries) = raw.split_at_checked(8)?;
    let magic = u32::from_le_bytes(header[0..4].try_into().ok()?);
    let count = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
    if magic != SIFT_PREAGG_CD_MAGIC || entries.len() != count.checked_mul(ENTRY)? {
        return None;
    }
    let word = |e: &[u8], at: usize| u64::from_le_bytes(core::array::from_fn(|i| e[at + i]));
    Some(entries.chunks_exact(ENTRY).map(move |e| SiftGranuleStateC {
        slot: word(e, 0) as u32,
        flags: u32::from(SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST),
        hash_lo: word(e, 8),
        hash_hi: word(e, 16),
        dv_slice: SIFT_GSTATE_NO_DV_SLICE,
        ..SiftGranuleStateC::default()
    }))
}

/// Writes the states of the granules of `out` that have deletes or a column delta to the front of `out`.
/// Returns their number and whether any has a column delta.
pub fn build_cd_states(
    digests: Option<&[CdDigest]>,
    dv_ndead: Option<&[u32]>,
    dv_gen: u64,
    dv_settled: bool,
    out: &mut [SiftGranuleStateC],
) -> (usize, bool) {
    let (mut count, mut has_delta) = (0, false);
    for g in 0..out.len() {
        let ndead = dv_ndead.and_then(|d| d.get(g).copied()).unwrap_or(0);
        let digest = digests.and_then(|d| d.get(g).copied()).filter(|d| !d.is_zero());
        if ndead == 0 && digest.is_none() {
            continue;
        }
        let mut state = SiftGranuleStateC { slot: g as u32, dv_slice: SIFT_GSTATE_NO_DV_SLICE, ..Default::default() };
        if ndead > 0 {
            state.flags |= u32::from(SIFT_GSTATE_HAS_DV | if dv_settled { SIFT_GSTATE_DV_SETTLED } else { 0 });
            (state.dv_gen, state.ndead, state.dv_slice) = (dv_gen, ndead, g as u32);
        }
        if let Some(digest) = digest {
            state.flags |= u32::from(SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST);
            (state.delta_cut, state.hash_lo, state.hash_hi) = (digest.delta_cut, digest.h0, digest.h1);
            has_delta = true;
        }
        out[count] = state;
        count += 1;
    }
    (count, has_delta)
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
        && (start_g < logical_start || (start_g as u64) + (span as u64) > (logical_start as u64) + (range_len as u64))
    {
        return Some(false);
    }
    if (rec_dv_gen != src_dv_gen || rec_ndead != src_ndead)
        && (!dv_aligned || (rec_flags & BATCH_DV) == 0 || rec_dv_gen > src_dv_gen || rec_ndead > src_ndead)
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

/// Column delta that a granule state records.
#[derive(Copy, Clone, Debug)]
pub struct CdGranuleDelta {
    pub flags: u32,
    pub digest: CdDigest,
}

impl CdGranuleDelta {
    const fn is_exact(&self) -> bool {
        (self.flags & SIFT_GSTATE_EXACT_DIGEST as u32) != 0 && self.digest.delta_cut != 0
    }
}

/// Checks that a summary already applied the column delta that was folded into a granule.
pub fn cd_folded_gran_matches(folded: Option<CdGranuleDelta>, applied: Option<CdGranuleDelta>) -> bool {
    match (folded, applied) {
        (None, None) => true,
        (Some(f), Some(a)) => {
            f.is_exact()
                && a.is_exact()
                && f.digest.delta_cut >= a.digest.delta_cut
                && (f.digest.h0, f.digest.h1) == (a.digest.h0, a.digest.h1)
        }
        _ => false,
    }
}
