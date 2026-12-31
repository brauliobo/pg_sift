pub use sift_abi::hash::{SIFT_FIB64, SIFT_FMIX64_A, SIFT_FMIX64_B, SIFT_FOLD64};
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub(crate) mod bloom;
pub mod build;
pub(crate) mod cache;
pub mod insert;
mod key;
pub mod order;
mod part_io;
mod parts;
pub mod persist;
mod plan;
pub mod probe;
mod row;
pub mod shm;
mod slab;
mod slab_io;
mod violation;
pub use crate::f2::consts::{SIFT_UNIQ_BLOOM_BLOCK_BYTES, SIFT_UNIQ_BLOOM_PROBES};
pub use crate::f2::storage::abi::consts::SIFT_UNIQ_BLOOM_BLOCK_BITS;
pub use crate::f2::storage::abi::consts::{SIFT_UNIQ_FILTER_MAGIC, SIFT_UNIQ_FILTER_VERSION};
use core::ffi::{c_int, c_void};
use sift_abi::HostRel;
use sift_pg_base::pg::RelFields as _;
pub const SIFT_UNIQ_BLOOM_MAX_BYTES: usize = 1024 * 1024;
pub const SIFT_UNIQ_SHM_STRIPES: usize = 256;
pub const SIFT_UNIQ_SHM_BUCKETS: usize = 65536;
pub const SIFT_UNIQ_SHM_SLOTS: usize = 131_072;
pub const SIFT_UNIQ_SHM_SPARE: usize = 131_072;
pub const SIFT_UNIQ_INLINE_MAX: usize = 16;
pub const SIFT_UNIQ_LEN_EXTERNAL: u16 = 0xFFFF;
pub const SIFT_UNIQ_HITS: c_int = 8;
pub use crate::f2::consts::SIFT_L0_SHARD_ABS_MAX;
pub const SIFT_L0_HEAPREF_CAP: usize = 676;
pub const SIFT_UNIQUE_LOCK_BASE: u32 = 0xFFFF_8000;
pub const SIFT_UNIQUE_LOCK_SLOTS: u32 = 16384;
pub use sift_pg_base::abi::engine::{UNIQUE_CHECK_NO, UNIQUE_CHECK_YES};
pub const UNIQUE_CHECK_PARTIAL: c_int = 2;
pub use sift_pg_base::abi::engine::UNIQUE_CHECK_EXISTING;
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
pub use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CUniqPartId {
    pub part_gen: u64,
    pub xmin: u64,
    pub blk: u32,
    pub _pad: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CUniqKey {
    pub locator: CRelFileLocator,
    pub hash: u32,
    pub fp64: u64,
    pub len: u16,
    pub bytes: [u8; SIFT_UNIQ_INLINE_MAX],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUniqHit {
    pub xid: u32,
    pub tid: CItemPointerData,
    pub external: bool,
    pub _pad: u8,
}
pub use crate::f2::storage::build::granule_hooks::CUniqFilterHdr;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CL0HeapRef {
    pub ctid: CItemPointerData,
    pub flags: u16,
    pub xmin: u32,
}
pub use crate::abi::sift_types::SiftPlanPartList as CPlanPartList;
pub use crate::f2::storage::col_delta::CF2KeyRange;
pub use crate::f2::storage::l0::delvec::CChainStamp;
pub use crate::f2::storage::part::prune::CF2KeySet;
pub use sift_f2_l0::l0_wire::L0ShardDirData as CL0ShardDirData;
const _: () = assert!(core::mem::size_of::<CRelFileLocator>() == 12);
const _: () = assert!(core::mem::size_of::<CItemPointerData>() == 6);
const _: () = assert!(core::mem::size_of::<CUniqPartId>() == 24);
const _: () = assert!(core::mem::size_of::<CUniqHit>() == 12);
const _: () = assert!(core::mem::size_of::<CUniqFilterHdr>() == 16);
const _: () = {
    assert!(core::mem::size_of::<CL0HeapRef>() == 12);
    assert!(core::mem::offset_of!(CL0HeapRef, flags) == 6);
    assert!(core::mem::offset_of!(CL0HeapRef, xmin) == 8);
};
const _: () = assert!(core::mem::size_of::<CChainStamp>() == 32);
const _: () = assert!(core::mem::size_of::<CPlanPartList>() == 32);
const _: () = assert!(core::mem::size_of::<CF2KeyRange>() == 104);
const _: () = assert!(core::mem::size_of::<CF2KeySet>() == 1816);
pub const SIZEOF_PLAN_SNAPSHOT: usize = 608;
pub const SIZEOF_PARTITION_ENTRY: usize = 192;
pub const SIZEOF_PART_TAIL_VIEW: usize = 264;
#[inline]
pub(crate) fn pe_part_id(pe: *const u8) -> u64 {
    unsafe { *pe.cast() }
}
#[inline]
pub(crate) fn pe_key_lo(pe: *const u8) -> *const u8 {
    unsafe { pe.add(8) }
}
#[inline]
pub(crate) fn pe_key_hi(pe: *const u8) -> *const u8 {
    unsafe { pe.add(48) }
}
#[inline]
pub(crate) fn tv_l0_head(tv: *const u8) -> u32 {
    unsafe { *tv.add(28).cast() }
}
pub use crate::f2::storage::abi::base::sift_f2d_top_xact_mcxt as sift_r3_uniq_top_xact_cx;
pub use crate::host::sift_cache_limit_bytes as sift_r3_uniq_cache_limit_bytes;
pub use crate::host::sift_cache_used_in_xact as sift_r3_uniq_cache_used_in_xact;
#[inline]
pub unsafe fn sift_r3_uniq_rel_locator(rel: *mut HostRel) -> CRelFileLocator {
    unsafe { (*rel).locator() }
}
pub use crate::f2::storage::root::stor::{
    sift_r3_uniq_gate_abort, sift_r3_uniq_key_exact, sift_r3_uniq_phase_visit, sift_r3_uniq_step_unlink,
    sift_r3_uniq_test_dsm_fail_owned,
};
sift_pg_base::ptr_field_accessors! {
    pub(crate) fn plan_npartitions_mut(p: *mut c_void) -> *mut c_int = @84;
    pub(crate) fn plan_partitions_mut(p: *mut c_void) -> *mut *mut u8 = @88;
    pub(crate) fn plan_partlists_mut(p: *mut c_void) -> *mut *mut CPlanPartList = @96;
    pub(crate) fn plan_tails_mut(p: *mut c_void) -> *mut *mut u8 = @104;
}
sift_pg_base::ptr_field_accessors! { val;
    pub fn plan_manifest_ver(p: *const c_void) -> u64 = @16;
    pub(crate) fn plan_npartitions(p: *const c_void) -> c_int = @84;
    pub(crate) fn plan_partitions(p: *const c_void) -> *const u8 = @88;
    pub(crate) fn plan_partlists(p: *const c_void) -> *mut CPlanPartList = @96;
    pub(crate) fn plan_tails(p: *const c_void) -> *const u8 = @104;
    pub(crate) fn plan_parts_fp(p: *const c_void) -> u64 = @592;
    pub(crate) fn plan_vis_fp(p: *const c_void) -> u64 = @600;
}
