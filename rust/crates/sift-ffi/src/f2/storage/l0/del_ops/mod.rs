//! Live C-ABI cutover replacing `src/col/f2/del/{pend_xlog,pend_ready,route,slab,pend,delete}.c`.

pub use sift_abi::format::SIFT_BOUND_BYTES;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod bulk_helpers;
pub mod bulk_orch;
pub mod delete;
pub mod pend;
pub mod pend_xlog;
pub mod pg_hooks;
pub mod pg_leaf;
pub mod route_slab;
pub mod slab_flush;

pub use pg_leaf::{
    sift_r3_del_gate_finish_try, sift_r3_del_global_vis_removable_fxid,
    sift_r3_del_maint_here_available, sift_r3_del_maint_note_parts_try,
    sift_r3_del_maint_request_fold_try, sift_r3_del_manifest_find_entry_try,
    sift_r3_del_manifest_find_key_try, sift_r3_del_part_tail_read_try, sift_r3_del_pd_append_try,
    sift_r3_del_pd_read_page_try, sift_r3_del_rel_index_invalid, sift_r3_del_write_new_pages_try,
    sift_r3_del_xid_in_progress,
};

#[allow(unused_imports)]
pub use bulk_helpers::*;

#[allow(unused_imports)]
pub use delete::*;
#[allow(unused_imports)]
pub use pend::*;
#[allow(unused_imports)]
pub use pend_xlog::*;
#[allow(unused_imports)]
pub use route_slab::*;

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::r3_f2_gp_ffi::delvec_ffi::CChainStamp;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PEND_DEL_REV;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PEND_DEL_MAGIC;
pub use crate::f2::storage::abi::consts::SIFT_PEND_DEL_SEALED;
pub use crate::f2::storage::abi::consts::SIFT_PEND_DEL_SETTLED;
pub const SIFT_PEND_DEL_PLAIN: u16 = 1 << 4;
pub use crate::f2::storage::abi::consts::SIFT_PEND_DEL_WAITING;
pub const SIFT_PEND_DEL_WAIT_INDEX: u16 = 1 << 6;
pub use crate::f2::storage::abi::consts::SIFT_PEND_DEL_WAIT_SLAB;
pub const SIFT_PEND_DEL_WAIT_MASK: u16 =
    SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PEND_DEL_FOLD_PAGES;
pub const SIFT_PEND_DEL_PAGES_SHIFT: u32 = 8;
pub const SIFT_PEND_DEL_PAGES_MASK: u16 = 0xFF00;
pub const SIFT_PEND_DEL_CAP: usize = 507;
pub const SIFT_BULK_DEL_MIN: c_int = 64;
pub const SIFT_DEL_FINISH_TRIES: c_int = 16;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PD_TID_UPDATED;
pub use crate::f2::storage::abi::consts::SIFT_PD_TID_MASK;
pub use crate::f2::storage::abi::consts::SIFT_PD_TID_SUCC;
pub const SIFT_PD_TID_RUN: u64 = 1u64 << 61;

pub use crate::f2::storage::abi::consts::SIFT_DEL_SLAB_BUSY;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_FLUSH_ROWS;
pub use crate::f2::storage::abi::consts::SIFT_SLAB_ABSENT;
pub use crate::f2::storage::abi::consts::SIFT_SLAB_DUE;
pub use crate::f2::storage::abi::consts::SIFT_SLAB_WAITING;
pub const SIFT_L0_GRACE_PAGES: u32 = 8;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_HEAPREF;
pub use crate::f2::storage::abi::consts::SIFT_PD_CHAIN_ALL;
pub use crate::f2::storage::abi::consts::SIFT_PD_CHAIN_UNSETTLED;
pub const PD_MAX_RECS: c_int = (u16::MAX as c_int) - 1;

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

/// Opaque C-ABI buffer for `SiftPartitionEntry` (192 bytes, align 8).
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

/// Opaque C-ABI buffer for `SiftPartTailView` (264 bytes, align 8).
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

/// Direct Rust call to `sift_xid_to_fxid`.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_del_xid_to_fxid(xid: u32) -> u64 {
    crate::f2d_storage_ffi::granule_core_ffi::sift_xid_to_fxid(xid)
}

/// Initializes a pending-delete page header directly in Rust (`SIFT_PT_PEND_DEL`).
///
/// # Safety
/// `page` must point to 8192 writable bytes.
#[inline]
pub unsafe fn sift_r3_del_page_init_pend(page: *mut u8, gen_id: u64, part_id: u32) {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_init_part(
            page.cast(),
            crate::r3_f2_gp_ffi::l0_ffi::SIFT_PT_PEND_DEL,
            gen_id,
            part_id,
        );
    }
}

/// Reads `SiftPageGetUsed(page)` directly in Rust.
///
/// # Safety
/// `page` must point to a valid 8192-byte Sift page.
#[inline]
pub unsafe fn sift_r3_del_page_get_used(page: *const u8) -> u32 {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_get_used(page.cast()) }
}

/// Sets `SiftPageSetUsed(page, used)` and seals CRC32C directly in Rust.
///
/// # Safety
/// `page` must point to a valid writable 8192-byte Sift page.
#[inline]
pub unsafe fn sift_r3_del_page_set_used_seal(page: *mut u8, used: u32) {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_set_used(page.cast(), used);
        crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_seal(page.cast());
    }
}

/// Direct Rust call to `sift_part_lock_mode_held` (`SIFT_PART_CHANGE = 20986`, `ExclusiveLock = 7`).
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[inline]
pub unsafe fn sift_r3_del_part_lock_held(rel: *mut c_void, part_id: u64) -> bool {
    unsafe {
        crate::r3_core_ffi::part_lock::sift_part_lock_mode_held(rel, part_id as u32, 20986, 7)
    }
}

/// Direct C-ABI entrypoints replacing trampolines in `f2_del_pg_ops.c` & `f2_del_pg_bulk.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pd_apply(
    page: *mut u8,
    rec: *const CXlPdAppend,
    enc: *const CPendDelRec,
) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            pend_xlog::sift_r3_pd_apply(page, rec, enc, eb)
        });
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_chain_ready_at(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    head_page: *const u8,
    min_normal: c_int,
    growing: c_int,
    may_flush_slab: bool,
    urgent: bool,
    blocked_slab: *mut u32,
) -> bool {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, false, |r, eb| {
            route_slab::sift_r3_pend_del_chain_ready_at(
                rel,
                e,
                tv,
                head_page,
                min_normal,
                growing,
                may_flush_slab,
                urgent,
                blocked_slab,
                r,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_chain_ready(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    min_normal: c_int,
    growing: c_int,
    may_flush_slab: bool,
) -> bool {
    unsafe {
        sift_pend_del_chain_ready_at(
            rel,
            e,
            core::ptr::null(),
            core::ptr::null(),
            min_normal,
            growing,
            may_flush_slab,
            false,
            core::ptr::null_mut(),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_worker_ready(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    urgent: bool,
) -> bool {
    unsafe {
        sift_pend_del_chain_ready_at(
            rel,
            e,
            core::ptr::null(),
            core::ptr::null(),
            SIFT_PEND_DEL_FOLD_PAGES,
            0,
            true,
            urgent,
            core::ptr::null_mut(),
        )
    }
}

pub(crate) unsafe fn sift_l0_slab_due(
    rel: *mut c_void,
    entry: *const CPartitionEntryBuf,
    horizon: u64,
) -> CSlabDue {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, core::mem::zeroed(), |d, eb| {
            route_slab::sift_r3_l0_slab_due(rel, entry, horizon, d, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_read_live(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    n: *mut c_int,
) -> *mut CPendDelRec {
    let mut s = sift_abi::pg::INVALID_BLOCK_NUMBER;
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, core::ptr::null_mut(), |r, eb| {
            pend::sift_r3_pend_del_read_chain(
                rel,
                part_id,
                head,
                &mut s,
                n,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                false,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                r,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_stamp(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    scope: c_int,
) -> CChainStamp {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, core::mem::zeroed(), |st, eb| {
            pend::sift_r3_pend_del_stamp(rel, part_id, head, scope, st, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_del_bulk(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    fold: bool,
    spec: *const c_void,
) -> c_int {
    unsafe {
        delete::sift_del_bulk_range(
            rel,
            part_id,
            key_lo,
            core::ptr::null(),
            recs_in,
            n_in,
            fold,
            spec,
        )
    }
}

// Host leaf functions live in `pg_leaf.rs` backed by `src/host_pg/f2_del_uniq_pg.c`.

/// Pure-Rust replacement for `sift_r3_del_l0_slab_flush_available_try`.
pub(crate) unsafe fn sift_r3_del_l0_slab_flush_available_try(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `sift_r3_l0_slab_flush_available`.
    unsafe {
        crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_r3_l0_slab_flush_available(
            rel,
            e.cast(),
            out,
            err,
        )
    }
}

/// Pure-Rust replacement for `sift_r3_del_pd_stamp_unsettled_try`.
pub(crate) unsafe fn sift_r3_del_pd_stamp_unsettled_try(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `sift_r3_pend_del_stamp` with `SIFT_PD_CHAIN_UNSETTLED (1)`.
    unsafe { pend::sift_r3_pend_del_stamp(rel, part_id, head, 1, out, err) }
}

/// Pure-Rust replacement for `sift_r3_del_bulk_try`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_del_bulk_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    fold: bool,
    spec: *const c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `sift_r3_del_bulk_range` (handles both null and non-null `key_hi`).
    unsafe {
        delete::sift_r3_del_bulk_range(rel, part_id, key_lo, key_hi, recs, n, fold, spec, out, err)
    }
}

/// Pure-Rust replacement for `sift_r3_del_l0_slab_flush_at_try`.
pub(crate) unsafe fn sift_r3_del_l0_slab_flush_at_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ignored = false;
    // SAFETY: delegates to Rust `sift_r3_l0_slab_flush_at`.
    unsafe {
        crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_r3_l0_slab_flush_at(
            rel,
            part_id,
            key_lo,
            spec,
            blk,
            &mut ignored,
            err,
        )
    }
}

/// Pure-Rust replacement for `sift_r3_del_next_forced_blocker_try`.
pub(crate) unsafe fn sift_r3_del_next_forced_blocker_try(
    rel: *mut c_void,
    part_id: *mut u64,
    key_lo: *mut u8,
    blocked_slab: *mut u32,
    out_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust `slab_flush::next_forced_blocker_impl`.
    unsafe {
        slab_flush::next_forced_blocker_impl(rel, part_id, key_lo, blocked_slab, out_more, err)
    }
}
