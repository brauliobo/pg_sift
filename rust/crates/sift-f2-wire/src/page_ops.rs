//! Pure-Rust Format 2 page header, CRC32C sealing, and validation helpers (`#![forbid(unsafe_code)]`).

use crate::page::{
    BLCKSZ, Crc32cHasher, SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET,
    SIFT_PAGE_SPECIAL_OFFSET, SiftPageType,
};
use sift_abi::hash::SIFT_FIB64;

#[inline]
pub const fn sift_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^ (x >> 33)
}

#[inline]
pub const fn sift_tid_block_bit(tid: u64) -> u64 {
    1u64 << (((tid >> 16).wrapping_mul(SIFT_FIB64)) >> 58)
}

#[inline]
pub fn page_get_used(page: &[u8; BLCKSZ]) -> u32 {
    let lower = u16::from_ne_bytes([page[12], page[13]]);
    u32::from(lower).saturating_sub(SIFT_PAGE_DATA_OFFSET as u32)
}

#[inline]
pub fn page_set_used(page: &mut [u8; BLCKSZ], n: u32) {
    let lower = (SIFT_PAGE_DATA_OFFSET as u32 + n) as u16;
    page[12..14].copy_from_slice(&lower.to_ne_bytes());
}

#[inline]
pub fn page_opaque_type(page: &[u8; BLCKSZ]) -> u16 {
    u16::from_ne_bytes([
        page[SIFT_PAGE_SPECIAL_OFFSET],
        page[SIFT_PAGE_SPECIAL_OFFSET + 1],
    ])
}

#[inline]
pub fn page_opaque_flags(page: &[u8; BLCKSZ]) -> u16 {
    u16::from_ne_bytes([
        page[SIFT_PAGE_SPECIAL_OFFSET + 2],
        page[SIFT_PAGE_SPECIAL_OFFSET + 3],
    ])
}

#[inline]
pub fn page_opaque_gen(page: &[u8; BLCKSZ]) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&page[SIFT_PAGE_SPECIAL_OFFSET + 8..SIFT_PAGE_SPECIAL_OFFSET + 16]);
    u64::from_ne_bytes(b)
}

#[inline]
pub fn page_layout_ok(page: &[u8; BLCKSZ]) -> bool {
    let lower = u16::from_ne_bytes([page[12], page[13]]) as usize;
    let upper = u16::from_ne_bytes([page[14], page[15]]) as usize;
    let special = u16::from_ne_bytes([page[16], page[17]]) as usize;
    special == SIFT_PAGE_SPECIAL_OFFSET
        && lower >= SIFT_PAGE_DATA_OFFSET
        && lower <= upper
        && upper <= special
        && (upper == special || page_opaque_type(page) == SiftPageType::FsmMeta as u16)
}

#[inline]
pub fn page_payload_crc(page: &[u8; BLCKSZ]) -> u32 {
    let used = page_get_used(page) as usize;
    let upper = u16::from_ne_bytes([page[14], page[15]]) as usize;
    let special = u16::from_ne_bytes([page[16], page[17]]) as usize;
    let mut h = Crc32cHasher::new();
    h.update(&page[SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_FROM..SIFT_PAGE_DATA_OFFSET + used]);
    h.update(&page[upper..special]);
    h.finalize()
}

#[inline]
pub fn page_seal(page: &mut [u8; BLCKSZ]) {
    let crc = page_payload_crc(page);
    let off = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF;
    page[off..off + 4].copy_from_slice(&crc.to_ne_bytes());
}

#[inline]
pub fn page_sum_ok(page: &[u8; BLCKSZ]) -> bool {
    let used = page_get_used(page) as usize;
    if used < SIFT_PAGE_CRC_FROM {
        return false;
    }
    let off = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF;
    let stored = u32::from_ne_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]]);
    stored == page_payload_crc(page)
}

#[inline]
pub fn page_init_part(page: &mut [u8; BLCKSZ], ptype: u16, pgen: u64, part_id: u32) {
    page.fill(0);
    let (lower, special) = (
        SIFT_PAGE_DATA_OFFSET as u16,
        SIFT_PAGE_SPECIAL_OFFSET as u16,
    );
    let pv: u16 = ((BLCKSZ as u16) & 0xFF00) | 4;
    page[12..14].copy_from_slice(&lower.to_ne_bytes());
    page[14..16].copy_from_slice(&special.to_ne_bytes());
    page[16..18].copy_from_slice(&special.to_ne_bytes());
    page[18..20].copy_from_slice(&pv.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET..SIFT_PAGE_SPECIAL_OFFSET + 2]
        .copy_from_slice(&ptype.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET + 2..SIFT_PAGE_SPECIAL_OFFSET + 4]
        .copy_from_slice(&0u16.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET + 4..SIFT_PAGE_SPECIAL_OFFSET + 8]
        .copy_from_slice(&part_id.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET + 8..SIFT_PAGE_SPECIAL_OFFSET + 16]
        .copy_from_slice(&pgen.to_ne_bytes());
}
