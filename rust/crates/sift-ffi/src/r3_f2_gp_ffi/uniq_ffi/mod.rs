//! Live C-ABI cutover replacing `src/col/f2/uniq/{persist,shm,slab,parts,unique}.c`.

pub use sift_abi::hash::{SIFT_FIB64, SIFT_FMIX64_A, SIFT_FMIX64_B, SIFT_FOLD64};
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod api;
pub mod parts;
pub mod persist;
pub mod pg_leaf;
pub mod pg_ops;
pub mod shm;
pub mod slab;
pub mod slab_io;
pub mod unique;

pub use pg_leaf::{
    sift_r3_uniq_build_add_try, sift_r3_uniq_build_begin_try, sift_r3_uniq_build_end_try,
    sift_r3_uniq_check_live_self_try, sift_r3_uniq_find_conflict_try, sift_r3_uniq_fold_tids_try,
    sift_r3_uniq_index_nkeyatts, sift_r3_uniq_index_nulls_not_distinct,
    sift_r3_uniq_insert_prep_try, sift_r3_uniq_insert_state_try, sift_r3_uniq_key_violation_try,
    sift_r3_uniq_lookup_try, sift_r3_uniq_lru_enter_try, sift_r3_uniq_lru_find,
    sift_r3_uniq_lru_forget, sift_r3_uniq_order_matches_try, sift_r3_uniq_order_violation_try,
    sift_r3_uniq_parts_lru_set_filter, sift_r3_uniq_plan_hydrated_get_try,
    sift_r3_uniq_read_part_sec_try, sift_r3_uniq_read_part_tags_try,
    sift_r3_uniq_register_shm_cbs_try, sift_r3_uniq_rel_spec_snap_try, sift_r3_uniq_reset_probe_cx,
    sift_r3_uniq_stage_row_try, sift_r3_uniq_wait_conflict_try, sift_r3_uniq_warm_probe_try,
};

pub(crate) use self::slab_io::{
    sift_r3_uniq_chain_stamp_try, sift_r3_uniq_read_href_page_try, sift_r3_uniq_refresh_batches_try,
};

#[allow(unused_imports)]
pub use parts::*;
#[allow(unused_imports)]
pub use persist::*;
#[allow(unused_imports)]
pub use shm::*;
#[allow(unused_imports)]
pub use slab::*;
#[allow(unused_imports)]
pub use unique::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::CPartDesc;

pub const SIFT_UNIQ_FILTER_MAGIC: u32 = 0x5546_4C54;
pub const SIFT_UNIQ_FILTER_VERSION: u16 = 1;
pub const SIFT_UNIQ_BLOOM_BLOCK_WORDS: usize = 8;
pub const SIFT_UNIQ_BLOOM_BLOCK_BITS: u64 = 512;
pub const SIFT_UNIQ_BLOOM_BLOCK_BYTES: usize = 64;
pub const SIFT_UNIQ_BLOOM_PROBES: usize = 5;
pub const SIFT_UNIQ_BLOOM_MAX_BYTES: usize = 1024 * 1024;

pub const SIFT_UNIQ_SHM_STRIPES: usize = 256;
pub const SIFT_UNIQ_SHM_BUCKETS: usize = 65536;
pub const SIFT_UNIQ_SHM_SLOTS: usize = 131_072;
pub const SIFT_UNIQ_SHM_SPARE: usize = 131_072;
pub const SIFT_UNIQ_INLINE_MAX: usize = 16;
pub const SIFT_UNIQ_LEN_EXTERNAL: u16 = 0xFFFF;
pub const SIFT_UNIQ_HITS: c_int = 8;

pub const SIFT_L0_SHARD_ABS_MAX: usize = 8;
pub const SIFT_L0_HEAPREF_CAP: usize = 676;
pub const SIFT_UNIQUE_LOCK_BASE: u32 = 0xFFFF_8000;
pub const SIFT_UNIQUE_LOCK_SLOTS: u32 = 16384;

pub const UNIQUE_CHECK_NO: c_int = 0;
pub const UNIQUE_CHECK_YES: c_int = 1;
pub const UNIQUE_CHECK_PARTIAL: c_int = 2;
pub const UNIQUE_CHECK_EXISTING: c_int = 3;

#[inline]
pub fn sift_fold64(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(SIFT_FOLD64)
}

#[inline]
pub fn sift_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(SIFT_FMIX64_A);
    x ^= x >> 33;
    x = x.wrapping_mul(SIFT_FMIX64_B);
    x ^ (x >> 33)
}

#[inline]
pub fn uniq_bloom_tag(fp64: u64) -> u32 {
    let t = (fp64 >> 32) as u32;
    if t != 0 { t } else { 1 }
}

#[inline]
pub fn uniq_bloom_nblocks(nkeys: u32, bpk: u32) -> u32 {
    if nkeys == 0 {
        return 1;
    }
    let bits = (nkeys as u64) * (bpk as u64);
    let mut nb = bits.div_ceil(SIFT_UNIQ_BLOOM_BLOCK_BITS).max(1);
    let max_nb = (SIFT_UNIQ_BLOOM_MAX_BYTES / SIFT_UNIQ_BLOOM_BLOCK_BYTES) as u64;
    if nb > max_nb {
        nb = max_nb;
    }
    nb as u32
}

#[inline]
pub fn uniq_bloom_bytes(nblocks: u32) -> usize {
    (nblocks as usize) * SIFT_UNIQ_BLOOM_BLOCK_BYTES
}

#[inline]
pub fn uniq_bloom_hashes(tag: u32, nblocks: u32) -> (u32, u64) {
    let h1 = sift_fmix64((tag as u64).wrapping_mul(SIFT_FIB64));
    let h2 = sift_fmix64(h1 ^ SIFT_FOLD64);
    let blk = ((((h1 as u32) as u64) * (nblocks as u64)) >> 32) as u32;
    (blk, h2)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn uniq_bloom_put(words: *mut u64, nblocks: u32, tag: u32) {
    let (blk, h2) = uniq_bloom_hashes(tag, nblocks);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let block = unsafe { words.add((blk as usize) * SIFT_UNIQ_BLOOM_BLOCK_WORDS) };
    for j in 0..SIFT_UNIQ_BLOOM_PROBES {
        let b = ((h2 >> (9 * j)) & 511) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *block.add(b >> 6) |= 1u64 << (b & 63) };
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn uniq_bloom_has(words: *const u64, nblocks: u32, tag: u32) -> bool {
    if nblocks == 0 || words.is_null() {
        return false;
    }
    let (blk, h2) = uniq_bloom_hashes(tag, nblocks);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let block = unsafe { words.add((blk as usize) * SIFT_UNIQ_BLOOM_BLOCK_WORDS) };
    for j in 0..SIFT_UNIQ_BLOOM_PROBES {
        let b = ((h2 >> (9 * j)) & 511) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if (unsafe { *block.add(b >> 6) } & (1u64 << (b & 63))) == 0 {
            return false;
        }
    }
    true
}

pub use sift_abi::ffi::{CItemPointerData, CRelFileLocator};

/// C-ABI mirror of `SiftUniqPartId` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CUniqPartId {
    pub part_gen: u64,
    pub xmin: u64,
    pub blk: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftUniqKey` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUniqKey {
    pub locator: CRelFileLocator,
    pub hash: u32,
    pub fp64: u64,
    pub len: u16,
    pub bytes: [u8; SIFT_UNIQ_INLINE_MAX],
    pub _pad0: u16,
    pub ncols: c_int,
    pub added: c_int,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftUniqHit` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUniqHit {
    pub xid: u32,
    pub tid: CItemPointerData,
    pub external: bool,
    pub _pad: u8,
}

/// C-ABI mirror of `SiftUniqHits` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUniqHits {
    pub n: c_int,
    pub _pad: u32,
    pub hit: *mut CUniqHit,
}

/// C-ABI mirror of `SiftShmUniqEntry` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CShmUniqEntry {
    pub locator: CRelFileLocator,
    pub key_hash: u32,
    pub key_fp64: u64,
    pub xid: u32,
    pub prev_slot: u32,
    pub heap_tid: u64,
    pub inline_key: [u8; SIFT_UNIQ_INLINE_MAX],
    pub inline_len: u16,
    pub state: u16,
    pub next_slot: u32,
}

/// C-ABI mirror of `SiftUniqLookup` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUniqLookup {
    pub plan: *const c_void,
    pub hits: CUniqHits,
}

/// C-ABI mirror of `SiftUniqFilterHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUniqFilterHdr {
    pub magic: u32,
    pub version: u16,
    pub nprobes: u8,
    pub flags: u8,
    pub nblocks: u32,
    pub nkeys: u32,
}

/// C-ABI mirror of `SiftL0HeapRef` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CL0HeapRef {
    pub ctid: CItemPointerData,
    pub _pad: u16,
    pub xmin: u32,
}

/// C-ABI mirror of `SiftChainStamp` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CChainStamp {
    pub lsn: u64,
    pub count: u64,
    pub pages: u32,
    pub _pad: [u32; 3],
}

/// C-ABI mirror of `SiftL0ShardDirData` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CL0ShardDirData {
    pub dir_magic: u32,
    pub nshards: u16,
    pub _pad0: u16,
    pub dir_gen: u64,
    pub draining_slab_blk: u32,
    pub _pad1: u32,
    pub slab_tail: [u32; SIFT_L0_SHARD_ABS_MAX],
    pub _mid: [u8; 16],
    pub slab_rows: [u64; SIFT_L0_SHARD_ABS_MAX],
    pub _tail: [u8; 16],
}

/// C-ABI mirror of `SiftPlanPartList` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanPartList {
    pub _head: [u64; 2],
    pub nparts: c_int,
    pub _pad: u32,
    pub parts: *mut CPartDesc,
}

/// C-ABI mirror of `SiftF2KeyRange` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2KeyRange {
    pub lo: [u8; 40],
    pub hi: [u8; 40],
    pub has_lo: bool,
    pub has_hi: bool,
    pub null_only: bool,
    pub _pad: [u8; 5],
    pub ilo: i64,
    pub ihi: i64,
}

/// C-ABI mirror of `SiftF2KeySet` (1816 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2KeySet {
    pub n: c_int,
    pub _pad: u32,
    pub range: [CF2KeyRange; 16],
    pub _tail: [u8; 1816 - 8 - 16 * 104],
}

/// C-ABI mirror of `Conflict` returned from C `find_staged`/`scan_published`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUniqConflict {
    pub found: c_int,
    pub in_stage: bool,
    pub _pad0: [u8; 3],
    pub xwait: u32,
    pub token: u32,
    pub at: CItemPointerData,
    pub _pad1: u16,
}

pub type CUniqSlabKeyFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u64;
pub type CUniqFpPutFn = unsafe extern "C" fn(*mut c_void, u64) -> bool;

const _: () = assert!(core::mem::size_of::<CRelFileLocator>() == 12);
const _: () = assert!(core::mem::size_of::<CItemPointerData>() == 6);
const _: () = assert!(core::mem::size_of::<CUniqPartId>() == 24);
const _: () = assert!(core::mem::size_of::<CUniqKey>() == 56);
const _: () = assert!(core::mem::size_of::<CUniqHit>() == 12);
const _: () = assert!(core::mem::size_of::<CUniqHits>() == 16);
const _: () = assert!(core::mem::size_of::<CShmUniqEntry>() == 64);
const _: () = assert!(core::mem::size_of::<CUniqLookup>() == 24);
const _: () = assert!(core::mem::size_of::<CUniqFilterHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CL0HeapRef>() == 12);
const _: () = assert!(core::mem::size_of::<CChainStamp>() == 32);
const _: () = assert!(core::mem::size_of::<CL0ShardDirData>() == 152);
const _: () = assert!(core::mem::size_of::<CPlanPartList>() == 32);
const _: () = assert!(core::mem::size_of::<CF2KeyRange>() == 104);
const _: () = assert!(core::mem::size_of::<CF2KeySet>() == 1816);

// Verified SiftPlanSnapshot accessors (sizeof == 608).
pub const SIZEOF_PLAN_SNAPSHOT: usize = 608;
pub const SIZEOF_PARTITION_ENTRY: usize = 192;
pub const SIZEOF_PART_TAIL_VIEW: usize = 264;
#[inline]
pub fn plan_manifest_ver(p: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(16).cast() }
}
#[inline]
pub(crate) fn plan_npartitions(p: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(84).cast() }
}
#[inline]
pub(crate) fn plan_npartitions_mut(p: *mut c_void) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(84).cast() }
}
#[inline]
pub(crate) fn plan_partitions(p: *const c_void) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(88).cast() }
}
#[inline]
pub(crate) fn plan_partitions_mut(p: *mut c_void) -> *mut *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(88).cast() }
}
#[inline]
pub(crate) fn plan_partlists(p: *const c_void) -> *mut CPlanPartList {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(96).cast() }
}
#[inline]
pub(crate) fn plan_partlists_mut(p: *mut c_void) -> *mut *mut CPlanPartList {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(96).cast() }
}
#[inline]
pub(crate) fn plan_tails(p: *const c_void) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(104).cast() }
}
#[inline]
pub(crate) fn plan_tails_mut(p: *mut c_void) -> *mut *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(104).cast() }
}
#[inline]
pub(crate) fn plan_parts_fp(p: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(592).cast() }
}
#[inline]
pub(crate) fn plan_vis_fp(p: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(600).cast() }
}
#[inline]
pub(crate) fn pe_part_id(pe: *const u8) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *pe.cast() }
}
#[inline]
pub(crate) fn pe_key_lo(pe: *const u8) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { pe.add(8) }
}
#[inline]
pub(crate) fn pe_key_hi(pe: *const u8) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { pe.add(48) }
}
#[inline]
pub(crate) fn pe_l0_slab_blk_mut(pe: *mut u8) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { pe.add(104).cast() }
}
#[inline]
pub(crate) fn tv_l0_head(tv: *const u8) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *tv.add(28).cast() }
}
#[inline]
pub(crate) fn tv_l0_head_mut(tv: *mut u8) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { tv.add(28).cast() }
}

/// Returns last DSM failure reason directly from Rust `r3_csys_ffi::shm_dsmreg`.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_uniq_dsm_why() -> *const c_char {
    crate::r3_csys_ffi::shm_dsmreg::sift_dsm_why()
}

/// Checks backend cache room via canonical `sift_cache_room`.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_uniq_cache_room(bytes: usize) -> bool {
    unsafe { crate::r3_f2_gp_ffi::gbuf_ffi::sift_cache_room(bytes) }
}

/// Commits backend cache accounting via canonical `sift_cache_commit`.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_uniq_cache_commit() -> bool {
    unsafe { crate::r3_f2_gp_ffi::gbuf_ffi::sift_cache_commit() }
}

/// Returns cache limit bytes directly from Rust.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_uniq_cache_limit_bytes() -> usize {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes()
}

/// Checks whether a cache tick was used in the current transaction directly in Rust.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_uniq_cache_used_in_xact(used: u64) -> bool {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_used_in_xact(used)
}

/// Creates a cache context (child of `parent`, or under cache root when null).
///
/// # Safety
/// `name`, `out`, and `err` must be valid pointers.
#[inline]
pub unsafe fn sift_r3_uniq_cache_create_cx_try(
    name: *const c_char,
    parent: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !parent.is_null() {
            sift_r3_host_cache_create_child(parent, name, out, err)
        } else {
            let mut h = core::ptr::null_mut();
            let st = crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_create_context(
                name, &mut h, err,
            );
            *out = h.cast();
            st
        }
    }
}

/// Deletes a cache context directly via Rust `sift_cache_delete_context`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe fn sift_r3_uniq_cache_delete_cx(cx: *mut c_void) {
    unsafe { crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(cx) };
}

/// Inspects a PostgreSQL varlena datum for uncompressed inline storage directly in Rust.
///
/// # Safety
/// `datum` must be a valid PG varlena pointer datum; `out_ptr` and `out_len` writable.
#[inline]
pub unsafe fn sift_r3_uniq_varlena_inline(
    datum: usize,
    out_ptr: *mut *const u8,
    out_len: *mut c_int,
) -> bool {
    let p = datum as *const u8;
    // SAFETY: little-endian PostgreSQL varlena header layout (`varatt.h`).
    unsafe {
        let b0 = *p;
        if (b0 & 1) != 0 {
            if b0 == 1 {
                return false;
            }
            *out_len = i32::from(b0 >> 1) - 1;
            *out_ptr = p.add(1);
            return true;
        }
        if (b0 & 2) != 0 {
            return false;
        }
        let h = u32::from_ne_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]);
        *out_len = ((h >> 2) & 0x3FFF_FFFF) as c_int - 4;
        *out_ptr = p.add(4);
        true
    }
}

/// Returns `TopTransactionContext` via canonical `sift_f2d_top_xact_mcxt`.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_uniq_top_xact_cx() -> *mut c_void {
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_top_xact_mcxt().cast() }
}

/// Reads `rel->rd_locator` via canonical `sift_f2d_rel_locator`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[inline]
pub unsafe fn sift_r3_uniq_rel_locator(rel: *mut c_void) -> CRelFileLocator {
    let mut loc = crate::f2d_storage_ffi::abi::CRelFileLocator {
        spc_oid: 0,
        db_oid: 0,
        rel_number: 0,
    };
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_rel_locator(rel, &mut loc) };
    CRelFileLocator {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}

/// Direct Rust call to `sift_manifest_overlaps`.
///
/// # Safety
/// Key pointers must be null or 40-byte key bounds.
#[inline]
pub unsafe fn sift_r3_uniq_manifest_overlaps(
    lo: *const u8,
    hi: *const u8,
    qlo: *const u8,
    qhi: *const u8,
) -> bool {
    unsafe { crate::f2_fsm_manifest_ffi::manifest_core::sift_manifest_overlaps(lo, hi, qlo, qhi) }
}

/// Direct Rust call to `sift_f2_part_overlaps`.
///
/// # Safety
/// `d` and `keys` must be valid pointers.
#[inline]
pub unsafe fn sift_r3_uniq_part_overlaps(d: *const CPartDesc, keys: *const CF2KeySet) -> bool {
    unsafe { crate::f2d_storage_ffi::prune_ffi::sift_f2_part_overlaps(d.cast(), keys.cast()) }
}

/// Direct Rust call to `sift_r3_stage_flush`.
///
/// # Safety
/// `index` and `err` must be valid.
#[inline]
pub unsafe fn sift_r3_uniq_stage_flush_try(index: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_r3_stage_flush(index, err) }
}

/// Direct Rust call to `sift_stage_has_pending`.
///
/// # Safety
/// `index` must be a valid PG `Relation`.
#[inline]
pub unsafe fn sift_r3_uniq_stage_has_pending(index: *mut c_void) -> bool {
    unsafe { crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_has_pending(index) }
}

#[inline]
pub unsafe fn sift_r3_uniq_first_reaching(plan: *const c_void, lo: *const u8) -> c_int {
    unsafe { sift_f2_first_reaching(plan, lo) }
}
#[inline]
pub unsafe fn sift_r3_uniq_last_overlapping(
    plan: *const c_void,
    first: c_int,
    hi: *const u8,
) -> c_int {
    unsafe { sift_f2_last_overlapping(plan, first, hi) }
}
#[inline]
pub unsafe fn sift_r3_uniq_walk_init(w: *mut c_void, rel: *mut c_void, label: *const c_char) {
    unsafe {
        *w.cast::<crate::f2d_storage_ffi::f2_root_ffi::CWalk>() =
            crate::f2d_storage_ffi::f2_root_ffi::CWalk {
                rel,
                what: label,
                steps: 0,
                bound: 1024,
            };
    }
}
#[inline]
pub unsafe fn sift_r3_uniq_walk_on_try(
    w: *mut c_void,
    blk: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let wr = unsafe { &mut *w.cast::<crate::f2d_storage_ffi::f2_root_ffi::CWalk>() };
    if blk == INVALID_BLOCK_NUMBER {
        unsafe { *out = false };
        return SiftStatus::Ok;
    }
    wr.steps += 1;
    if wr.steps > wr.bound {
        let st = unsafe { crate::f2d_storage_ffi::f2_root_ffi::sift_rs_walk_grow(wr, blk, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    unsafe { *out = true };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_uniq_slab_lru_find(loc: *const CRelFileLocator, part_id: u64) -> *mut c_void {
    unsafe {
        sift_r3_uniq_lru_find(
            false,
            loc,
            part_id,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    }
}
#[inline]
pub unsafe fn sift_r3_uniq_slab_lru_enter_try(
    loc: *const CRelFileLocator,
    part_id: u64,
    filter: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_r3_uniq_lru_enter_try(
            false,
            loc,
            part_id,
            filter,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_uniq_slab_lru_forget(loc: *const CRelFileLocator) {
    unsafe { sift_r3_uniq_lru_forget(false, loc) };
}
#[inline]
pub unsafe fn sift_r3_uniq_parts_lru_find(
    loc: *const CRelFileLocator,
    part_id: u64,
    entry_out: *mut *mut c_void,
    used_out: *mut u64,
) -> *mut c_void {
    unsafe { sift_r3_uniq_lru_find(true, loc, part_id, entry_out, used_out) }
}
#[inline]
pub unsafe fn sift_r3_uniq_parts_lru_enter_try(
    loc: *const CRelFileLocator,
    part_id: u64,
    filter: *mut c_void,
    entry_out: *mut *mut c_void,
    used_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_uniq_lru_enter_try(true, loc, part_id, filter, entry_out, used_out, err) }
}
#[inline]
pub unsafe fn sift_r3_uniq_parts_lru_forget(loc: *const CRelFileLocator) {
    unsafe { sift_r3_uniq_lru_forget(true, loc) };
}

#[inline]
unsafe fn sift_f2_first_reaching(plan: *const c_void, lo: *const u8) -> c_int {
    // SAFETY: forwards to canonical `scan_ffi::sift_f2_first_reaching`.
    unsafe { crate::r3_f2_gp_ffi::scan_ffi::sift_f2_first_reaching(plan.cast(), lo) }
}

#[inline]
unsafe fn sift_f2_last_overlapping(plan: *const c_void, first: c_int, hi: *const u8) -> c_int {
    // SAFETY: forwards to canonical `scan_ffi::sift_f2_last_overlapping`.
    unsafe { crate::r3_f2_gp_ffi::scan_ffi::sift_f2_last_overlapping(plan.cast(), first, hi) }
}

pub use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_uniq_completions, sift_r3_uniq_cur_subxid, sift_r3_uniq_cur_xid_try,
    sift_r3_uniq_dsm_try, sift_r3_uniq_gate_abort, sift_r3_uniq_key_exact,
    sift_r3_uniq_lock_page_try, sift_r3_uniq_lwlock_acq, sift_r3_uniq_lwlock_init,
    sift_r3_uniq_lwlock_rel, sift_r3_uniq_phase_visit, sift_r3_uniq_step_unlink,
    sift_r3_uniq_test_dsm_fail_owned, sift_r3_uniq_tranche_new, sift_r3_uniq_tranche_reg,
    sift_r3_uniq_unlock_page, sift_r3_uniq_xid_is_current, sift_r3_uniq_xid_runs,
};
unsafe extern "C" {
    fn sift_r3_host_cache_create_child(
        parent: *mut c_void,
        name: *const c_char,
        out_cx: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
