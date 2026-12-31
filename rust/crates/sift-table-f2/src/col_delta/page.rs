//! Safe `#![forbid(unsafe_code)]` column-delta page header decoding, head-mask
//! extraction, page-stamp extraction, and admission-plan helpers drained from
//! `src/table/f2/col_delta/{exec_pg,dir_pg}.c`.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET};

use crate::col_delta::dir_cov::DirHdr;
use crate::col_delta::watch_page_used;

const PAGE_DATA_OFF: usize = SIFT_PAGE_DATA_OFFSET as usize;
const OPAQUE_GEN_OFF: usize = SIFT_PAGE_SPECIAL_OFFSET as usize + 8;
const SIFT_PAGE_CRC_OFF: usize = 8;

/// Decoded page header fields for `sift_r3_cdi_head_mask_read_try` (`exec_pg.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HeadMaskPageFields {
    pub used: u32,
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub chain_mask: u32,
}

/// Decodes `SiftColDeltaDirHdr` (when `is_dir`) or `SiftColDeltaPageData` (when `!is_dir`)
/// from an 8192-byte page slice.
pub fn decode_head_mask_page(page: &[u8], is_dir: bool) -> Option<HeadMaskPageFields> {
    if page.len() < SIFT_RS_BLCKSZ {
        return None;
    }
    let used = watch_page_used(page);
    let d = &page[PAGE_DATA_OFF..];
    if is_dir {
        let h = DirHdr::decode_le(d);
        Some(HeadMaskPageFields {
            used,
            magic: h.magic,
            version: h.version,
            flags: h.flags,
            count: h.total_delta_pages,
            chain_mask: h.chain_mask,
        })
    } else {
        Some(HeadMaskPageFields {
            used,
            magic: u32_at(d, 0),
            version: u16_at(d, 16),
            flags: u16_at(d, 4),
            count: u16_at(d, 18) as u32,
            chain_mask: u32_at(d, 20),
        })
    }
}

/// Decoded recovery head-page stamp (`sift_r3_cds_map_key_now_try` in `exec_pg.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HeadPageStamp {
    pub gen_id: u64,
    pub lsn: u64,
    pub used: u32,
    pub crc: u32,
}

/// Extracts `(opaque.gen, PageGetLSN, SiftPageGetUsed, crc32c)` from an 8192-byte page.
pub fn decode_head_page_stamp(page: &[u8]) -> Option<HeadPageStamp> {
    if page.len() < SIFT_RS_BLCKSZ {
        return None;
    }
    let lsn_hi = u64::from(u32_at(page, 0));
    let lsn_lo = u64::from(u32_at(page, 4));
    Some(HeadPageStamp {
        gen_id: u64_at(page, OPAQUE_GEN_OFF),
        lsn: (lsn_hi << 32) | lsn_lo,
        used: watch_page_used(page),
        crc: u32_at(page, PAGE_DATA_OFF + SIFT_PAGE_CRC_OFF),
    })
}

/// The place of a column delta page in its chain: `chain_pages` counts the page and those before it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CdPageLink {
    pub gen_id: u64,
    pub prev_blk: u32,
    pub chain_pages: u16,
}

pub fn decode_cd_page_link(page: &[u8; SIFT_RS_BLCKSZ]) -> CdPageLink {
    let d = &page[PAGE_DATA_OFF..];
    CdPageLink { gen_id: u64_at(page, OPAQUE_GEN_OFF), prev_blk: u32_at(d, 12), chain_pages: u16_at(d, 18) }
}

/// Decoded `(prev_blk, min_xid, max_xid)` from a `SiftColDeltaPageData` page (`dir_pg.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CdPagePrevXids {
    pub prev_blk: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

pub fn decode_cd_page_prev_xids(page: &[u8]) -> Option<CdPagePrevXids> {
    if page.len() < PAGE_DATA_OFF + 40 {
        return None;
    }
    let d = &page[PAGE_DATA_OFF..];
    Some(CdPagePrevXids { prev_blk: u32_at(d, 12), min_xid: u64_at(d, 24), max_xid: u64_at(d, 32) })
}

/// Computes `SIFT_CDENT_FLAG_HAS_TIME0 | SIFT_CDENT_FLAG_HAS_TIME1` for a changed attribute `attno`.
#[inline]
pub const fn time_col_flags_for_att(attno: i32, time_col0_attno: i32, time_col1_attno: i32) -> u8 {
    let mut flags = 0u8;
    if time_col0_attno > 0 && time_col0_attno == attno {
        flags |= 1 << 2;
    }
    if time_col1_attno > 0 && time_col1_attno == attno {
        flags |= 1 << 3;
    }
    flags
}

/// Checks whether a staged page + existing chain length exceeds `max_pages` (`SIFT_CD_CHAIN_FULL`).
#[inline]
pub const fn staged_pages_from_bytes(staged_bytes: u64, page_room: u64) -> u32 {
    if staged_bytes == 0 || page_room == 0 {
        return 0;
    }
    staged_bytes.div_ceil(page_room) as u32
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PointTailKey {
    pub ver: u64,
    pub gen_id: u64,
    pub part_id: u64,
    pub appends: u64,
    pub tail_blk: u32,
}
/// Decides whether `sift_r3_cds_point_read_try` can reuse its cached `CPointTailHolder`.
#[inline]
pub const fn point_tail_cache_hit(cacheable: bool, cached: PointTailKey, current: PointTailKey) -> bool {
    cacheable
        && cached.ver == current.ver
        && cached.gen_id == current.gen_id
        && cached.part_id == current.part_id
        && cached.appends == current.appends
        && cached.tail_blk == current.tail_blk
}
