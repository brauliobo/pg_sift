//! Pre-commit in-RAM page invariant validators and Sift page header helpers.

use sift_abi::SIFT_RS_BLCKSZ;

use crate::SiftError;

use super::{BlockNo, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET, SIFT_PT_FSM_META};

/// Pre-commit in-RAM page invariant validator invoked by [`super::XlogGuard::commit`]
/// before any dirty page is staged or flushed via `xlog_finish`.
///
/// Inspects only the 1–4 pages already resident in RAM (0 extra disk reads,
/// 0 extra WAL bytes). Returning `Err(_)` immediately aborts the transaction
/// via `xlog_abort` so zero corrupt bytes ever reach disk.
pub trait PageValidator {
    /// Validates a full or modified 8 KiB page image in RAM.
    fn validate_page(&self, blkno: BlockNo, page: &[u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError>;

    /// Validates a delta modification from `before` to `after` in RAM.
    ///
    /// Defaults to calling [`Self::validate_page`] on `after`.
    fn validate_delta(
        &self,
        blkno: BlockNo,
        _before: &[u8; SIFT_RS_BLCKSZ],
        after: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        self.validate_page(blkno, after)
    }
}

impl<F> PageValidator for F
where
    F: Fn(BlockNo, &[u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError>,
{
    #[inline]
    fn validate_page(&self, blkno: BlockNo, page: &[u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        self(blkno, page)
    }
}

/// Pass-through validator for tests writing raw non-Sift page payloads.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoopPageValidator;

impl PageValidator for NoopPageValidator {
    #[inline]
    fn validate_page(
        &self,
        _blkno: BlockNo,
        _page: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        Ok(())
    }
}

/// Enforces the exact PostgreSQL + Sift GenericXLog page invariants from
/// `src/core/page.h` (`sift_page_layout_ok`) and `src/core/xlog.h`
/// (`sift_page_write_violation`).
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPageValidator;

impl PageValidator for SiftPageValidator {
    #[inline]
    fn validate_page(&self, blkno: BlockNo, page: &[u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        check_sift_page_layout(blkno, page)
    }

    #[inline]
    fn validate_delta(
        &self,
        blkno: BlockNo,
        before: &[u8; SIFT_RS_BLCKSZ],
        after: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        check_sift_page_write(blkno, before, after)
    }
}

#[inline]
fn read_u16_le(page: &[u8; SIFT_RS_BLCKSZ], off: usize) -> u16 {
    u16::from_le_bytes([page[off], page[off + 1]])
}

#[inline]
fn write_u16_le(page: &mut [u8; SIFT_RS_BLCKSZ], off: usize, val: u16) {
    let bytes = val.to_le_bytes();
    page[off] = bytes[0];
    page[off + 1] = bytes[1];
}

#[inline]
pub(crate) fn page_pd_lower(page: &[u8; SIFT_RS_BLCKSZ]) -> u16 {
    read_u16_le(page, 12)
}

#[inline]
pub(crate) fn page_pd_upper(page: &[u8; SIFT_RS_BLCKSZ]) -> u16 {
    read_u16_le(page, 14)
}

#[inline]
pub(crate) fn page_pd_special(page: &[u8; SIFT_RS_BLCKSZ]) -> u16 {
    read_u16_le(page, 16)
}

#[inline]
fn page_opaque_type(page: &[u8; SIFT_RS_BLCKSZ]) -> u16 {
    read_u16_le(page, SIFT_PAGE_SPECIAL_OFFSET as usize)
}

/// Initializes a fresh Sift 8 KiB page header and `SiftPageOpaqueData` special space.
pub fn init_sift_page(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    page_type: u16,
    flags: u16,
    part_id: u32,
    generation: u64,
) {
    page.fill(0);
    write_u16_le(page, 12, SIFT_PAGE_DATA_OFFSET);
    write_u16_le(page, 14, SIFT_PAGE_SPECIAL_OFFSET);
    write_u16_le(page, 16, SIFT_PAGE_SPECIAL_OFFSET);
    let sp = SIFT_PAGE_SPECIAL_OFFSET as usize;
    page[sp..sp + 2].copy_from_slice(&page_type.to_le_bytes());
    page[sp + 2..sp + 4].copy_from_slice(&flags.to_le_bytes());
    page[sp + 4..sp + 8].copy_from_slice(&part_id.to_le_bytes());
    page[sp + 8..sp + 16].copy_from_slice(&generation.to_le_bytes());
}

/// Updates `pd_lower` to `SIFT_PAGE_DATA_OFFSET + used`, checking bounds against `pd_upper`.
pub fn set_page_used(page: &mut [u8; SIFT_RS_BLCKSZ], used: u16) -> Result<(), SiftError> {
    let upper = page_pd_upper(page);
    let lower = SIFT_PAGE_DATA_OFFSET
        .checked_add(used)
        .ok_or_else(|| SiftError::Range {
            msg: format!("page used length {used} overflows u16"),
        })?;
    if lower > upper {
        return Err(SiftError::Invariant {
            msg: format!("pd_lower ({lower}) exceeds pd_upper ({upper})"),
        });
    }
    write_u16_le(page, 12, lower);
    Ok(())
}

/// Verifies `sift_page_layout_ok` (`src/core/page.h`) on a full page image.
pub fn check_sift_page_layout(
    blkno: BlockNo,
    page: &[u8; SIFT_RS_BLCKSZ],
) -> Result<(), SiftError> {
    let lower = page_pd_lower(page);
    let upper = page_pd_upper(page);
    let special = page_pd_special(page);
    let ty = page_opaque_type(page);

    if special != SIFT_PAGE_SPECIAL_OFFSET
        || lower < SIFT_PAGE_DATA_OFFSET
        || lower > upper
        || upper > special
        || (upper != special && ty != SIFT_PT_FSM_META)
    {
        return Err(SiftError::Invariant {
            msg: format!(
                "block {}: invalid Sift page layout (pd_lower={lower}, pd_upper={upper}, pd_special={special}, type={ty})",
                blkno.as_u32()
            ),
        });
    }
    Ok(())
}

/// Verifies `sift_page_write_violation` (`src/core/xlog.h`) on a delta write.
pub fn check_sift_page_write(
    blkno: BlockNo,
    before: &[u8; SIFT_RS_BLCKSZ],
    after: &[u8; SIFT_RS_BLCKSZ],
) -> Result<(), SiftError> {
    let b_upper = page_pd_upper(before);
    let b_special = page_pd_special(before);
    let a_lower = page_pd_lower(after);
    let a_upper = page_pd_upper(after);
    let a_special = page_pd_special(after);
    let a_type = page_opaque_type(after);

    if a_special != b_special
        || a_special != SIFT_PAGE_SPECIAL_OFFSET
        || a_upper > a_special
        || (a_upper != b_upper && a_type != SIFT_PT_FSM_META)
    {
        return Err(SiftError::Invariant {
            msg: format!(
                "block {}: the page header's pd_special or pd_upper changed",
                blkno.as_u32()
            ),
        });
    }
    if a_lower < SIFT_PAGE_DATA_OFFSET || a_lower > a_upper {
        return Err(SiftError::Invariant {
            msg: format!(
                "block {}: pd_lower ({a_lower}) lies outside the payload of the page",
                blkno.as_u32()
            ),
        });
    }
    let sp = a_special as usize;
    if before[sp..] != after[sp..] {
        return Err(SiftError::Invariant {
            msg: format!(
                "block {}: a byte of the special space changed",
                blkno.as_u32()
            ),
        });
    }
    let lo = a_lower as usize;
    let hi = a_upper as usize;
    if before[lo..hi] != after[lo..hi] {
        for (&b, &a) in before[lo..hi].iter().zip(after[lo..hi].iter()) {
            if a != b && a != 0 {
                return Err(SiftError::Invariant {
                    msg: format!(
                        "block {}: a byte past pd_lower was written, which generic WAL does not carry",
                        blkno.as_u32()
                    ),
                });
            }
        }
    }
    Ok(())
}
