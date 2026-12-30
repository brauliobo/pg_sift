//! Pure-Rust column-delta anchor validation, bloom hashing, and XID epoch resolution (`#![forbid(unsafe_code)]`).

use crate::col_delta::{SIFT_CDPG_DIRTY_SCOPE, SIFT_CDPG_DIRTY_TIME0, SIFT_CDPG_DIRTY_TIME1};
use crate::wire::{
    SIFT_CDLA_DIRTY_SCOPE, SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_CDLA_KNOWN,
    SIFT_COL_DELTA_ANCHOR_MAGIC, SIFT_COL_DELTA_ANCHOR_VER, SiftColDeltaAnchor,
};
use sift_abi::hash::SIFT_FIB64;
use sift_abi::pg::{FIRST_NORMAL_XID, FROZEN_XID, INVALID_BLOCK_NUMBER};

#[inline]
pub const fn cd_part_bit(part_gen: u64) -> u64 {
    1u64 << (part_gen.wrapping_mul(SIFT_FIB64) >> 58)
}

#[inline]
pub const fn cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

#[inline]
pub const fn cd_chain_mask(bloom: u64) -> u32 {
    (bloom | (bloom >> 32)) as u32
}

#[inline]
pub const fn anchor_has_chain(a: &SiftColDeltaAnchor) -> bool {
    a.delta_head_blkno != INVALID_BLOCK_NUMBER
}

#[inline]
pub const fn anchor_sane(a: &SiftColDeltaAnchor) -> bool {
    a.magic == SIFT_COL_DELTA_ANCHOR_MAGIC
        && a.version == SIFT_COL_DELTA_ANCHOR_VER
        && a.pad == 0
        && (a.flags & !SIFT_CDLA_KNOWN) == 0
        && if anchor_has_chain(a) {
            a.npages >= 1
        } else {
            a.npages == 0
        }
}

#[inline]
pub const fn anchor_flags_of(page_flags: u16) -> u16 {
    (if (page_flags & SIFT_CDPG_DIRTY_TIME0) != 0 {
        SIFT_CDLA_DIRTY_TIME0
    } else {
        0
    }) | (if (page_flags & SIFT_CDPG_DIRTY_TIME1) != 0 {
        SIFT_CDLA_DIRTY_TIME1
    } else {
        0
    }) | (if (page_flags & SIFT_CDPG_DIRTY_SCOPE) != 0 {
        SIFT_CDLA_DIRTY_SCOPE
    } else {
        0
    })
}

#[inline]
pub const fn fxid_max(a: u64, b: u64) -> u64 {
    if a == 0 || b > a { b } else { a }
}

#[inline]
pub const fn fxid_min(a: u64, b: u64) -> u64 {
    if a == 0 || b < a { b } else { a }
}

#[inline]
pub const fn xid_precedes_or_equals(id1: u32, id2: u32) -> bool {
    if id1 < FIRST_NORMAL_XID || id2 < FIRST_NORMAL_XID {
        return id1 <= id2;
    }
    (id1.wrapping_sub(id2) as i32) <= 0
}

#[inline]
pub fn xid_fxid_at(next: u64, xid: u32) -> u64 {
    let next_xid = next as u32;
    let next_epoch = (next >> 32) as u32;
    if xid < FIRST_NORMAL_XID {
        return u64::from(FROZEN_XID);
    }
    if xid_precedes_or_equals(xid, next_xid) {
        let mut epoch = next_epoch;
        if xid > next_xid {
            epoch = epoch.wrapping_sub(1);
        }
        return (u64::from(epoch) << 32) | u64::from(xid);
    }
    let epoch = next_epoch.wrapping_add(u32::from(xid < next_xid));
    (u64::from(epoch) << 32) | u64::from(xid)
}
