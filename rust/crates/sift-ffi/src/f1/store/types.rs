//! Canonical C-ABI structs for Format 1 core storage, directory chain, and freelist.

use core::mem::{offset_of, size_of};
use sift_f1_store::dir_substrate::wire::SIFT_BOUND_BYTES;

use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::ffi::CSiftExtent;

const _: () = assert!(size_of::<CSiftExtent>() == 8);
const _: () = assert!(size_of::<CRelFileLocator>() == 12);

pub use crate::f1::dml::store_ks::CSiftFreeExtent;

const _: () = assert!(size_of::<CSiftFreeExtent>() == 16);

/// C-ABI `SiftSegEntry` matching `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftSegEntry {
    pub generation: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

const _: () = assert!(size_of::<CSiftSegEntry>() == 56);
const _: () = assert!(offset_of!(CSiftSegEntry, generation) == 0);
const _: () = assert!(offset_of!(CSiftSegEntry, kind) == 8);
const _: () = assert!(offset_of!(CSiftSegEntry, header_blk) == 12);
const _: () = assert!(offset_of!(CSiftSegEntry, ndocs) == 32);
const _: () = assert!(offset_of!(CSiftSegEntry, bytes) == 48);

/// C-ABI `SiftChainRef` matching `src/core/f1/page.h` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CSiftChainRef {
    pub blk: u32,
    pub n: u16,
    pub at: u16,
    pub generation: u64,
    pub lineage: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

const _: () = assert!(size_of::<CSiftChainRef>() == 64);

/// C-ABI `SiftDirInner` matching `src/core/f1/dirchain/dirchain.h` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirInner {
    pub r: CSiftChainRef,
    pub leaf0: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CSiftDirInner>() == 72);

/// C-ABI `SiftDirChain` matching `src/core/f1/dirchain/dirchain.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirChain {
    pub root: u32,
    pub nall: u32,
    pub ninner: u32,
    pub _pad0: u32,
    pub inner: *mut CSiftDirInner,
    pub nleaves: u32,
    pub _pad1: u32,
    pub leaf: *mut CSiftChainRef,
    pub blocks: *mut u32,
    pub nblocks: i32,
    pub maxblocks: i32,
}

pub use crate::f1::dml::store_ks::CSiftDirPart;

const _: () = assert!(size_of::<CSiftDirPart>() == 56);
