pub use sift_abi::format::SIFT_BOUND_BYTES;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
pub mod bulk;
pub mod bulk_orch;
pub mod delete;
pub mod pend;
pub mod pend_xlog;
pub mod pg;
pub mod pg_hooks;
pub mod route_slab;
pub mod slab_flush;
pub use crate::abi::consts::SIFT_PEND_DEL_REV;
pub use crate::f2::consts::SIFT_PEND_DEL_MAGIC;
use crate::f2::storage::abi::base::CPendDelRec;
pub use crate::f2::storage::abi::consts::{SIFT_PEND_DEL_SEALED, SIFT_PEND_DEL_SETTLED};
use crate::f2::storage::l0::delvec::CChainStamp;
pub use crate::storage::l0::del::bulk::*;
pub use crate::storage::l0::del::delete::*;
pub use crate::storage::l0::del::pend::*;
pub use crate::storage::l0::del::pend_xlog::*;
pub use crate::storage::l0::del::pg::{
    del_manifest_find_entry, sift_r3_del_gate_finish_try, sift_r3_del_global_vis_removable_fxid,
    sift_r3_del_maint_note_parts_try, sift_r3_del_maint_request_fold_try, sift_r3_del_manifest_find_key_try,
    sift_r3_del_part_tail_read_try, sift_r3_del_pd_append_try, sift_r3_del_pd_read_page_try,
    sift_r3_del_rel_index_invalid,
};
pub use crate::storage::l0::del::route_slab::*;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_pg_base::pg::frame::pg_result_out;
pub const SIFT_PEND_DEL_PLAIN: u16 = 1 << 4;
pub use crate::f2::consts::SIFT_PEND_DEL_WAIT_INDEX;
pub use crate::f2::storage::abi::consts::{SIFT_PEND_DEL_WAIT_SLAB, SIFT_PEND_DEL_WAITING};
pub const SIFT_PEND_DEL_WAIT_MASK: u16 = SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB;
pub use crate::f2::consts::SIFT_PEND_DEL_FOLD_PAGES;
pub const SIFT_PEND_DEL_PAGES_SHIFT: u32 = 8;
pub const SIFT_PEND_DEL_PAGES_MASK: u16 = 0xFF00;
pub use crate::f2::consts::SIFT_PEND_DEL_CAP;
pub const SIFT_BULK_DEL_MIN: c_int = 64;
pub const SIFT_DEL_FINISH_TRIES: c_int = 16;
pub use crate::abi::consts::SIFT_PD_TID_UPDATED;
pub use crate::f2::storage::abi::consts::{SIFT_PD_TID_MASK, SIFT_PD_TID_SUCC};
pub const SIFT_PD_TID_RUN: u64 = 1u64 << 61;
pub use crate::f2::storage::abi::consts::{
    SIFT_DEL_SLAB_BUSY, SIFT_L0_SLAB_FLUSH_ROWS, SIFT_SLAB_ABSENT, SIFT_SLAB_DUE, SIFT_SLAB_WAITING,
};
pub const SIFT_L0_GRACE_PAGES: u32 = 8;
pub use crate::f2::storage::abi::consts::{SIFT_L0_SLAB_HEAPREF, SIFT_PD_CHAIN_ALL, SIFT_PD_CHAIN_UNSETTLED};
pub const PD_MAX_RECS: c_int = (u16::MAX as i32) - 1;
/// C-ABI mirror of `SiftPendDelPageData` header (32 bytes before `recs[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPendDelPageData {
    pub magic: u32,
    pub flags: u16,
    pub nrecs: u16,
    pub crc32c: u32,
    pub next_or_prev_blk: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}
/// C-ABI mirror of `SiftXlPdAppend` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CXlPdAppend {
    pub gen_id: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub prev_blk: u32,
    pub part_id: u32,
    pub take: u16,
    pub held: u16,
    pub add_flags: u16,
    pub is_new: u16,
}
/// C-ABI mirror of `SiftSlabDue` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSlabDue {
    pub state: c_int,
    pub head: u32,
    pub wait_xid: u64,
}
sift_pg_base::from_zeros!(CSlabDue);
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CPartitionEntryBuf(pub [u8; 192]);
impl CPartitionEntryBuf {
    #[inline]
    pub fn part_id(&self) -> u64 {
        u64::from_ne_bytes(self.0[0..8].try_into().unwrap_or([0; 8]))
    }
    #[inline]
    pub fn key_lo(&self) -> *const u8 {
        self.0.as_ptr().wrapping_add(8)
    }
}
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CPartTailViewBuf(pub [u8; 264]);
impl CPartTailViewBuf {
    #[inline]
    pub fn l0_head(&self) -> u32 {
        u32::from_ne_bytes(self.0[28..32].try_into().unwrap_or([0; 4]))
    }
    #[inline]
    pub fn pd_head(&self) -> u32 {
        u32::from_ne_bytes(self.0[48..52].try_into().unwrap_or([0; 4]))
    }
}
const _: () = assert!(core::mem::size_of::<CPendDelPageData>() == 32);
const _: () = assert!(core::mem::size_of::<CXlPdAppend>() == 40);
const _: () = assert!(core::mem::size_of::<CSlabDue>() == 16);
pub use crate::f2::storage::granule::core::sift_xid_to_fxid as sift_r3_del_xid_to_fxid;
pub unsafe extern "C" fn sift_pd_apply(page: *mut u8, rec: *const CXlPdAppend, enc: *const CPendDelRec) {
    unsafe {
        pg_global::result(|| {
            crate::storage::l0::del::pend_xlog::sift_r3_pd_apply(
                &mut *page.cast(),
                &*rec,
                sift_pg_base::guard::opt_slice(enc.cast(), (*rec).encoded_bytes()),
            )
        });
    }
}

pub unsafe fn sift_pend_del_worker_ready(
    rel: &HostRel,
    e: &sift_f2_manifest::SiftPartitionEntry,
    urgent: bool,
) -> bool {
    unsafe {
        pg_result_out(rel.as_ptr(), false, |r| {
            *r = route_slab::chain_ready_impl(rel, e, None, None, SIFT_PEND_DEL_FOLD_PAGES, 0, true, urgent, None)?;
            Ok(())
        })
    }
}
pub(crate) unsafe fn sift_l0_slab_due(rel: &HostRel, entry: &CPartitionEntryBuf, horizon: u64) -> CSlabDue {
    unsafe {
        pg_result_out(rel.as_ptr(), FromZeros::new_zeroed(), |d| {
            *d = slab_flush::l0_slab_due_impl(rel, entry, horizon)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_pend_del_stamp(rel: &HostRel, part_id: u64, head: u32, scope: c_int) -> CChainStamp {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), FromZeros::new_zeroed(), |st| {
            *st = pend::pend_del_stamp_impl(rel, part_id, head, scope)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_del_bulk(
    rel: &HostRel,
    part_id: u64,
    key_lo: &sift_f2_manifest::BoundBytes,
    recs: &[CPendDelRec],
    fold: bool,
    spec: &sift_pg_base::abi::CSiftPartSpec,
) -> c_int {
    unsafe {
        pg_result_out(rel.as_ptr(), 0, |out| {
            *out = bulk_orch::del_bulk_range_orch(rel, part_id, key_lo, None, recs, fold, Some(spec))?;
            Ok(())
        })
    }
}
