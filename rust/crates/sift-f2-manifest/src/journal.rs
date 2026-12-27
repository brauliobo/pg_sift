//! Connected-index `KeyJournal` (`SIFT_PT_KEYJRNL = 46`, `"KJRN"` v1 & v2)
//! header page + 16-slot ring buffer pages, append/spill/evict, dirty-key lookup,
//! trim, and structural verification.
//!
//! Mirrors `src/col/f2/journal*.{h,c}`.

use core::mem::{offset_of, size_of};

use sift_f2_wire::page::SIFT_PAGE_CRC_OFF;
use sift_host::BlockNo;

use crate::le;

// ---------------------------------------------------------------------------
// Wire constants & ABI assertions (`src/col/f2/journal.h`)
// ---------------------------------------------------------------------------

pub const SIFT_KJ_MAGIC: u32 = 0x4B4A_524E; // "KJRN"
pub const SIFT_KJ_VERSION_LEGACY: u16 = 1;
pub const SIFT_KJ_VERSION_V2: u16 = 2;
pub const SIFT_KJ_VER_MASK: u16 = 0x3FFF;
pub const SIFT_KJ_SUMMARY: u16 = 0x4000;
pub const SIFT_KJ_CLEAN: u16 = 0x8000;
pub const SIFT_KJ_SLOTS: usize = 16;
pub(crate) const SIFT_KJ_HDR_EMPTY: u32 = 1;

pub const SIFT_KJ_HEADER_SIZE: usize = 104;
pub const SIFT_KJ_PAGE_HDR_SIZE: usize = 24;
pub const SIFT_KJ_REC_SIZE: usize = 16;
pub const SIFT_KJ_SUMMARY_SIZE: usize = 16;
pub const SIFT_KJ_EDIT_SIZE: usize = 32;

// ---------------------------------------------------------------------------
// Wire structs
// ---------------------------------------------------------------------------

/// 104-byte `KJRN` header page payload (`SiftKeyJrnlHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftKeyJrnlHeader {
    pub magic: u32,
    pub version: u16,
    pub nslots: u16,
    pub crc32c: u32,
    pub flags: u32,
    pub trim: u32,
    pub witness: [u32; 2],
    pub baseline_xid: u32,
    pub lineage: u64,
    pub slot_blk: [u32; SIFT_KJ_SLOTS],
}

impl Default for SiftKeyJrnlHeader {
    fn default() -> Self {
        Self {
            magic: SIFT_KJ_MAGIC,
            version: SIFT_KJ_VERSION_V2,
            nslots: SIFT_KJ_SLOTS as u16,
            crc32c: 0,
            flags: SIFT_KJ_HDR_EMPTY,
            trim: 3,
            witness: [0; 2],
            baseline_xid: 3,
            lineage: 1,
            slot_blk: [BlockNo::INVALID.as_u32(); SIFT_KJ_SLOTS],
        }
    }
}

le::impl_wire_codec!(SiftKeyJrnlHeader, SIFT_KJ_HEADER_SIZE, {
    magic,
    version,
    nslots,
    crc32c,
    flags,
    trim,
    witness,
    baseline_xid,
    lineage,
    slot_blk,
});

/// 16-byte `KJRN` v1 record (`SiftKeyJrnlRec`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SiftKeyJrnlRec {
    pub key: i64,
    pub xid: u32,
    pub kind: u32,
}

impl SiftKeyJrnlRec {}

/// 32-byte `KJRN` v2 LookupEdit record (`SiftKeyJrnlEdit`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SiftKeyJrnlEdit {
    pub xid: u32,
    pub flags: u16,
    pub operation: u8,
    pub domain: u8,
    pub spec: u64,
    pub before_key: i64,
    pub after_key: i64,
}

impl SiftKeyJrnlEdit {}

/// 16-byte trailing slot summary (`SiftKeyJrnlSummary`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SiftKeyJrnlSummary {
    pub min_xid: u32,
    pub max_xid: u32,
    pub attrs: u64,
}

impl SiftKeyJrnlSummary {}

/// 24-byte `KJRN` record slot page header (`SiftKeyJrnlPage` prefix).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyJrnlPageHdr {
    pub magic: u32,
    pub version: u16,
    pub nrec: u16,
    pub crc32c: u32,
    pub trim: u32,
    pub lineage: u64,
}

le::impl_wire_codec!(infallible_encode SiftKeyJrnlPageHdr, SIFT_KJ_PAGE_HDR_SIZE, {
    magic,
    version,
    nrec,
    crc32c,
    trim,
    lineage,
});

const _: () = assert!(size_of::<SiftKeyJrnlHeader>() == SIFT_KJ_HEADER_SIZE);
const _: () = assert!(offset_of!(SiftKeyJrnlHeader, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(size_of::<SiftKeyJrnlPageHdr>() == SIFT_KJ_PAGE_HDR_SIZE);
const _: () = assert!(offset_of!(SiftKeyJrnlPageHdr, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(size_of::<SiftKeyJrnlRec>() == SIFT_KJ_REC_SIZE);
const _: () = assert!(size_of::<SiftKeyJrnlSummary>() == SIFT_KJ_REC_SIZE);
const _: () = assert!(size_of::<SiftKeyJrnlEdit>() == SIFT_KJ_EDIT_SIZE);

// ---------------------------------------------------------------------------
// Page codecs & operations
// ---------------------------------------------------------------------------
