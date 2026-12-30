//! Pure-Rust Format 2 row-lock escalation local state descriptors and block-key
//! mapping helpers (`#![forbid(unsafe_code)]`).

use crate::lock::esc::{
    SIFT_ESC_PART_ALL, SIFT_LOCK_PART_KEY_BASE, SIFT_LOCK_REL_KEY_BLKNO, SIFT_ROWLOCK_PART_TO_REL_AT,
    SIFT_ROWLOCK_REL_ROW_CAP, SIFT_ROWLOCK_RETRY_ROWS,
};
use core::ffi::c_int;
use sift_shm::RelFileLocator;

pub const SIFT_ROWLOCK_PART_TO_REL_AT_U32: u32 = SIFT_ROWLOCK_PART_TO_REL_AT as u32;
pub const SIFT_ROWLOCK_RETRY_ROWS_U32: u32 = SIFT_ROWLOCK_RETRY_ROWS as u32;
pub const SIFT_ROWLOCK_REL_ROW_CAP_U32: u32 = SIFT_ROWLOCK_REL_ROW_CAP as u32;

pub const SIFT_LOCK_PART_ESC_SLOTS: u64 = 4095;
pub const SIFT_LOCK_REL_BULK_BLKNO: u32 = 0xFFFF_E000;
pub const SIFT_LOCK_PART_ESC_BASE: u32 = 0xFFFF_E001;
pub const SIFT_TOUCHED_ROW_BYTES: u64 = 24;
pub const SIFT_TOUCHED_CHUNK_ROWS: u64 = 512;

#[derive(Copy, Clone, Debug)]
pub struct LocalLock {
    pub loc: RelFileLocator,
    pub part_id: u64,
    pub dbid: u32,
    pub relid: u32,
    pub tier1_rows: u32,
    pub retry_at: u32,
    pub n_esc_parts: u32,
    pub intent_mode: i8,
    pub esc_mode: i8,
    pub held_max: i8,
    pub fast_slot: i8,
    pub fast_mode: i8,
    pub coarse_counted: bool,
    pub split_pinned: bool,
    pub published: bool,
    pub prepared_marked: bool,
    pub prepared_probe: u8,
    pub probe_epoch: u32,
    pub esc_sub: u32,
}

impl LocalLock {
    pub fn new_empty(loc: RelFileLocator, dbid: u32, relid: u32, part_id: u64) -> Self {
        Self {
            loc,
            part_id,
            dbid,
            relid,
            tier1_rows: 0,
            retry_at: 0,
            n_esc_parts: 0,
            intent_mode: -1,
            esc_mode: -1,
            held_max: -1,
            fast_slot: -1,
            fast_mode: -1,
            coarse_counted: false,
            split_pinned: false,
            published: false,
            prepared_marked: false,
            prepared_probe: 0,
            probe_epoch: 0,
            esc_sub: 0,
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct EscSubRecord {
    pub loc: RelFileLocator,
    pub part_id: u64,
    pub subxid: u32,
    pub prev_intent: i8,
    pub prev_esc: i8,
    pub prev_held_max: i8,
    pub prev_fast: i8,
    pub prev_esc_sub: u32,
    pub took_split_pin: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum DirOp {
    Publish,
    Remove,
    Mode,
    Retag,
    Prepared,
}

#[derive(Debug)]
pub struct DirArg {
    pub loc: RelFileLocator,
    pub part_id: u64,
    pub top: u32,
    pub cur: u32,
    pub subxid: u32,
    pub mode: c_int,
}

#[inline]
pub const fn esc_block_of(part_id: u64) -> u32 {
    if part_id == SIFT_ESC_PART_ALL {
        SIFT_LOCK_REL_BULK_BLKNO
    } else {
        SIFT_LOCK_PART_ESC_BASE + ((part_id % SIFT_LOCK_PART_ESC_SLOTS) as u32)
    }
}

#[inline]
pub const fn esc_key_block_of(part_id: u64) -> u32 {
    if part_id == SIFT_ESC_PART_ALL {
        SIFT_LOCK_REL_KEY_BLKNO
    } else {
        SIFT_LOCK_PART_KEY_BASE + ((part_id % SIFT_LOCK_PART_ESC_SLOTS) as u32)
    }
}
