//! Key-journal bound-attribute page peek and identity resolution rules
//! (`src/col/f2/journal_identity.c`).

use crate::le::{u16_at, u32_at, u64_at};
use crate::page::{
    BLCKSZ, PgPageHeader, SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET,
    SiftPageOpaque, SiftPageType, crc32c, page_layout_ok,
};

const META_MAGIC: u32 = 0x5349_4654;
const META_FORMAT2_MAJOR: u16 = 2;
const META_STRUCT_SIZE: usize = 432;
const META_CRC_FROM: usize = 16;
const META_HIGH_WATER_OFF: usize = 76;
const META_JRNL_BLK_OFF: usize = 176;

const KJ_MAGIC: u32 = 0x4B4A_524E;
const KJ_HEADER_SIZE: usize = 104;
const KJ_HDR_FLAGS_OFF: usize = 12;
const KJ_HDR_LINEAGE_OFF: usize = 32;
const KJ_HDR_KEY_SHIFT: u32 = 16;

const INVALID_BLK: u32 = u32::MAX;
const INVALID_ATT: i16 = 0;

/// Status codes mirroring `enum SiftJournalIdentityStatus` (`src/col/api/journal.h`).
#[repr(i32)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum JournalIdStatus {
    Ok = 0,
    #[default]
    None = 1,
    NotInteger = 2,
    Ambiguous = 3,
    Conflict = 4,
}

/// Resolved journal key identity mirroring `SiftJournalIdentity`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JournalIdentityOut {
    pub status: i32,
    pub attnum: i16,
    pub pad0: u16,
    pub unique_oid: u32,
    pub bound_attnum: i16,
    pub pad1: u16,
}

/// Non-quarantining peek of `jrnl_blk` from block 0 (`peek_bound_att` step 1).
/// Returns `u32::MAX` (`InvalidBlockNumber`) if the metapage is new, damaged,
/// wrong format, or points outside `[0, min(high_water, nblocks))`.
pub fn peek_meta_jrnl_blk(page: &[u8; BLCKSZ], nblocks: u32) -> u32 {
    let hdr = PgPageHeader::decode(page);
    if hdr.pd_upper == 0 || !page_layout_ok(page) {
        return INVALID_BLK;
    }
    let opaque = SiftPageOpaque::decode(page);
    if opaque.page_type != SiftPageType::Meta as u16 {
        return INVALID_BLK;
    }
    let used = usize::from(hdr.pd_lower).saturating_sub(SIFT_PAGE_DATA_OFFSET);
    if used < META_STRUCT_SIZE {
        return INVALID_BLK;
    }
    let data = &page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + used];
    let magic = u32_at(data, 0);
    let major = u16_at(data, 4);
    let struct_size = usize::from(u16_at(data, 10));
    let stored_crc = u32_at(data, 12);
    if magic != META_MAGIC
        || major != META_FORMAT2_MAJOR
        || struct_size < META_STRUCT_SIZE
        || struct_size > used
    {
        return INVALID_BLK;
    }
    if stored_crc != crc32c(&data[META_CRC_FROM..struct_size]) {
        return INVALID_BLK;
    }
    let high_water = u32_at(data, META_HIGH_WATER_OFF);
    let jrnl_blk = u32_at(data, META_JRNL_BLK_OFF);
    if jrnl_blk == INVALID_BLK || jrnl_blk >= high_water || jrnl_blk >= nblocks {
        return INVALID_BLK;
    }
    jrnl_blk
}

/// Non-quarantining peek of the persisted bound attribute number from a
/// `SIFT_PT_KEYJRNL` header page (`peek_bound_att` step 2).
/// Returns `0` (`InvalidAttrNumber`) if the page is new, damaged, or empty.
pub fn peek_jrnl_bound_att(page: &[u8; BLCKSZ]) -> i16 {
    let hdr = PgPageHeader::decode(page);
    if hdr.pd_upper == 0 || !page_layout_ok(page) {
        return INVALID_ATT;
    }
    let opaque = SiftPageOpaque::decode(page);
    if opaque.page_type != SiftPageType::KeyJrnl as u16 {
        return INVALID_ATT;
    }
    let used = usize::from(hdr.pd_lower).saturating_sub(SIFT_PAGE_DATA_OFFSET);
    if used != KJ_HEADER_SIZE {
        return INVALID_ATT;
    }
    let data = &page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + used];
    let magic = u32_at(data, 0);
    if magic != KJ_MAGIC {
        return INVALID_ATT;
    }
    let stored_crc = u32_at(data, SIFT_PAGE_CRC_OFF);
    if stored_crc != crc32c(&data[SIFT_PAGE_CRC_FROM..used]) {
        return INVALID_ATT;
    }
    let lineage = u64_at(data, KJ_HDR_LINEAGE_OFF);
    if lineage == 0 {
        return INVALID_ATT;
    }
    let flags = u32_at(data, KJ_HDR_FLAGS_OFF);
    ((flags >> KJ_HDR_KEY_SHIFT) & 0xFFFF) as i16
}

/// Picks the named attribute that takes priority before PK/unique fallback:
/// `bound_att` (never retargeted silently), else `explicit_att`, else `referenced_key`.
#[inline]
pub const fn select_named_att(bound_att: i16, explicit_att: i16, referenced_key: i16) -> i16 {
    if bound_att != INVALID_ATT {
        bound_att
    } else if explicit_att != INVALID_ATT {
        explicit_att
    } else {
        referenced_key
    }
}

/// Checks whether `named` conflicts with an explicit `track_changes` column or
/// a consumer's `referenced_key`.
#[inline]
pub const fn named_att_conflicts(named: i16, explicit_att: i16, referenced_key: i16) -> bool {
    (explicit_att != INVALID_ATT && explicit_att != named)
        || (referenced_key != INVALID_ATT && referenced_key != named)
}

/// Resolves a candidate `(att, oid)` list from unique indexes to find the sole
/// eligible unique integer column (`sole_eligible_unique` in `journal_identity.c`).
pub fn resolve_sole_unique(candidates: &[(i16, u32)]) -> (JournalIdStatus, i16, u32) {
    let mut found_att = INVALID_ATT;
    let mut found_oid = 0u32;
    let mut status = JournalIdStatus::None;
    for &(att, oid) in candidates {
        if att == INVALID_ATT {
            continue;
        }
        if found_att == INVALID_ATT {
            found_att = att;
            found_oid = oid;
            status = JournalIdStatus::Ok;
        } else if att != found_att {
            return (JournalIdStatus::Ambiguous, INVALID_ATT, 0);
        }
    }
    (status, found_att, found_oid)
}

/// Resolves a consumer-dependency key attribute list: returns the single shared
/// attribute or `0` (`InvalidAttrNumber`) if empty or conflicting (`sift_f2_journal_consumer_key`).
pub fn resolve_sole_consumer_att(atts: &[i16]) -> i16 {
    let mut found = INVALID_ATT;
    for &att in atts {
        if att == INVALID_ATT {
            continue;
        }
        if found == INVALID_ATT {
            found = att;
        } else if found != att {
            return INVALID_ATT;
        }
    }
    found
}
