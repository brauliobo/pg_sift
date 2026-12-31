pub use crate::f2::manifest::aux::sift_l0_bounds_contains;
pub use crate::f2::storage::part::vis::sift_vis_deleted;
pub use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
pub use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PAGE_PAYLOAD};
pub use sift_abi::hash::SIFT_FIB64;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod hot;
pub mod href;
pub mod href_fetch;
pub mod l0_api;
pub mod pg;
pub mod shard_dir;
pub mod slab;
pub mod slab_flush;
pub mod stage;
pub mod xlog;
pub use crate::f2::consts::SIFT_L0_COMPACT_HDR;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_MAGIC;
pub use crate::storage::l0::ops::stage::del::*;
pub use crate::storage::l0::ops::stage::flush::*;
use core::ffi::c_int;
pub use href::*;
pub use href_fetch::*;
pub use shard_dir::*;
pub use sift_abi::range::SIFT_BOUND_TID_MAX;
pub use slab::*;
pub use slab_flush::*;
pub use stage::*;
pub use xlog::*;
pub const SIFT_L0_SLAB_SEALED: u16 = 1;
pub use crate::f2::consts::SIFT_L0_SLAB_SHARD_DIR;
pub const SIFT_L0_SLAB_REV: u16 = 4;
pub use crate::abi::consts::{SIFT_PT_L0_SLAB, SIFT_PT_PEND_DEL};
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_HEAPREF;
pub use crate::f2::storage::abi::consts::{
    SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1, SIFT_L0B_NONEMPTY,
};
pub const SIFT_STAGE_VALUES: c_int = 0;
pub const SIFT_STAGE_HEAP_VALUES: c_int = 1;
pub use crate::f2::storage::abi::consts::SIFT_STAGE_HEAP_REFS;
pub const SIFT_L0_FLUSH_NONE: u32 = 0;
pub const SIFT_L0_FLUSH_ASYNC: u32 = 1;
pub const SIFT_L0_FLUSH_QUEUED: u32 = 2;
pub const SIFT_L0_FLUSH_NOW: u32 = 3;
pub const SIFT_L0_FLUSH_RUNNING: u32 = 4;
pub const SIFT_L0_GC_APPLIED: u32 = 0;
pub const SIFT_L0_GC_STALE: u32 = 1;
pub const SIFT_L0_NOT_HOT: u32 = 2;
pub const SIFT_L0_OTHER_KIND: u32 = 3;
pub const SIFT_L0_GC_NO_PAGES: u32 = 4;
pub const SIFT_L0_HOT_MOVED: u32 = 5;
pub const SIFT_L0_SLAB_ADAPT_MAX_PAGES: u32 = 4096;
pub const SIFT_L0_SLAB_WATCHDOG_PAGES: u32 = 128;
pub use crate::abi::consts::{SIFT_COMB_HOT_EPOCHS, SIFT_COMB_HOT_STREAK};
pub use crate::f2::consts::SIFT_L0_SHARD_ABS_MAX;
/// C-ABI mirror of `SiftXlL0Append` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CXlL0Append {
    pub part_gen: u64,
    pub fxid: u64,
    pub prev_blk: u32,
    pub part_id: u32,
    pub chain_rows: u32,
    pub chain_pages: u16,
    pub page_flags: u16,
    pub batch_bytes: u16,
    pub is_new: u8,
    pub seal: u8,
    pub pad: u32,
}
/// C-ABI mirror of `SiftL0Totals` (16 bytes).
pub use crate::f2::storage::l0::gc_retire::CL0Totals;
pub use sift_pg_table::types::{CL0Bounds, CStageBy, CStageDel};
const _: () = assert!(core::mem::size_of::<CXlL0Append>() == 40);
const _: () = assert!(core::mem::size_of::<CL0Totals>() == 16);
#[inline]
pub(crate) fn spec_ncols(s: &sift_pg_base::abi::CSiftPartSpec) -> c_int {
    s.ncols
}
#[inline]
pub(crate) fn spec_kinds(s: &sift_pg_base::abi::CSiftPartSpec) -> *const c_int {
    s.kinds
}
#[inline]
pub(crate) fn spec_nsort(s: *const sift_pg_base::abi::CSiftPartSpec) -> c_int {
    unsafe { (*s).nsort }
}
#[inline]
pub(crate) fn spec_time_cols(s: *const sift_pg_base::abi::CSiftPartSpec) -> [c_int; 2] {
    unsafe { (*s).time_cols }
}
pub const SIZEOF_SIFT_CELL: usize = 56;
#[inline]
pub(crate) fn cell_isnull(c: *const u8) -> bool {
    unsafe { *c != 0 }
}
#[inline]
pub(crate) fn cell_tag(c: *const u8) -> u8 {
    unsafe { *c.add(1) }
}
#[inline]
pub(crate) fn cell_i(c: *const u8) -> i64 {
    unsafe { *c.add(8).cast() }
}
pub use crate::f2::storage::codec::p1::sift_r3_p1_mem_release_os as sift_r3_l0_mem_release_os;
/// The rows at which a slab is flushed.
pub(crate) fn slab_flush_rows() -> u32 {
    // SAFETY: the name is a string constant.
    let rows = unsafe { crate::c::sift_host_limit_get(c"l0_slab_flush_rows".as_ptr(), SIFT_L0_SLAB_FLUSH_ROWS.into()) };
    rows as u32
}

pub use crate::f2::storage::l0::ops::pg::calls::sift_r3_l0_phase_visit;
pub(crate) unsafe fn sift_r3_l0_bound_set_tid(buf: *mut u8, tid: u64) {
    let mut sb = sift_pg_core::sys::root::range::SiftBound::default();
    unsafe {
        if sift_pg_core::sys::root::range::sift_bound_unpack(buf, &mut sb)
            && sift_pg_core::sys::root::range::sift_bound_set_tid(&mut sb, tid)
        {
            sift_pg_core::sys::root::range::sift_bound_pack(&sb, buf);
        }
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_l0_ops: sift_pg_base::FnTable<6> = sift_pg_base::FnTable([
    l0_api::sift_l0_xlog_desc as *const (),
    l0_api::sift_l0_xlog_redo as *const (),
    stage::api::sift_stage_dead as *const (),
    stage::api::sift_stage_delete as *const (),
    stage::api::sift_stage_flush as *const (),
    stage::api::sift_stage_get as *const (),
]);
