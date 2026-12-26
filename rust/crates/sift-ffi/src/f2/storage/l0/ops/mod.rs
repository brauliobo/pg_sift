//! Live C-ABI cutover replacing `src/col/f2/l0/{xlog,stage_del,stage_part,slab_flush,hot/*}.c`
//! (and remaining L0 modules).

pub use crate::f2_fsm_manifest_ffi::manifest_aux::sift_l0_bounds_contains;
pub use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
pub use crate::f2d_storage_ffi::part_vis_ffi::sift_vis_deleted;
pub use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PAGE_PAYLOAD};
pub use sift_abi::hash::SIFT_FIB64;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod hot;
pub mod href;
pub mod href_fetch;
pub mod l0_api;
pub mod pg_href_append;
pub mod pg_href_io;
pub mod pg_href_ops;
pub mod pg_l0;
pub mod pg_l0_hot;
pub mod pg_l0_hot_flush;
pub mod pg_slab;
pub mod pg_stage;
pub mod shard_dir;
pub mod slab;
pub mod slab_flush;
pub mod stage;
pub mod stage_api;
pub mod stage_del;
pub mod stage_flush;
pub(crate) mod stage_flush_orch;
pub mod stage_part;
pub mod xlog;

#[allow(unused_imports)]
pub use hot::*;
#[allow(unused_imports)]
pub use href::*;
#[allow(unused_imports)]
pub use href_fetch::*;
#[allow(unused_imports)]
pub use shard_dir::*;
#[allow(unused_imports)]
pub use slab::*;
#[allow(unused_imports)]
pub use slab_flush::*;
#[allow(unused_imports)]
pub use stage::*;
#[allow(unused_imports)]
pub use stage_del::*;
#[allow(unused_imports)]
pub use stage_flush::*;
#[allow(unused_imports)]
pub use stage_part::*;
#[allow(unused_imports)]
pub use xlog::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

pub const SIFT_BOUND_TID_MAX: u64 = 0x0000_FFFF_FFFF_FFFF;

pub const SIFT_L0_COMPACT_HDR: u16 = 16;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_MAGIC;
pub const SIFT_L0_SLAB_SEALED: u16 = 1;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_L0_SLAB_SHARD_DIR;
pub const SIFT_L0_SLAB_REV: u16 = 4;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_HEAPREF;
pub const SIFT_L0_DIR_HEAPREF: u16 = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PT_L0_SLAB;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PT_PEND_DEL;
pub const SIZEOF_L0_SLAB_HDR: u32 = 40;

pub use crate::f2::storage::abi::consts::SIFT_L0B_HAS_KEYS;
pub use crate::f2::storage::abi::consts::SIFT_L0B_HAS_TIME0;
pub use crate::f2::storage::abi::consts::SIFT_L0B_HAS_TIME1;
pub use crate::f2::storage::abi::consts::SIFT_L0B_NONEMPTY;

pub const SIFT_STAGE_VALUES: c_int = 0;
pub const SIFT_STAGE_HEAP_VALUES: c_int = 1;
pub use crate::f2::storage::abi::consts::SIFT_STAGE_HEAP_REFS;

pub const SIFT_L0_COLD: c_int = 0;
pub const SIFT_L0_HOT: c_int = 1;
pub const SIFT_L0_REFUSED: c_int = 2;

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
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_COMB_HOT_EPOCHS;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_COMB_HOT_STREAK;
pub const SIFT_L0_SHARD_ABS_MAX: u32 = 8;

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

/// C-ABI mirror of `SiftL0Bounds` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CL0Bounds {
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub flags: u32,
    pub key_sig: u32,
}

impl Default for CL0Bounds {
    fn default() -> Self {
        Self {
            time_min: [0; 2],
            time_max: [0; 2],
            key_lo: [0; SIFT_BOUND_BYTES],
            key_hi: [0; SIFT_BOUND_BYTES],
            flags: 0,
            key_sig: 0,
        }
    }
}

/// C-ABI mirror of `SiftL0Totals` (16 bytes).
#[allow(unused_imports)]
pub use crate::f2::storage::l0::gc_retire::CL0Totals;

/// C-ABI mirror of `SiftStageBy` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageBy {
    pub xid: u32,
    pub cid: u32,
    pub sub: u32,
    pub provisional: bool,
    pub unchanged: bool,
    pub _pad: [u8; 2],
    pub row_bounds: *const CL0Bounds,
}

impl Default for CStageBy {
    fn default() -> Self {
        Self {
            xid: 0,
            cid: 0,
            sub: 0,
            provisional: false,
            unchanged: false,
            _pad: [0; 2],
            row_bounds: core::ptr::null(),
        }
    }
}

/// C-ABI mirror of `SiftStageDel` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageDel {
    pub _head: [u8; 40],
    pub tid: u64,
    pub succ_tid: u64,
    pub xmax: u32,
    pub cmax: u32,
    pub subxid: u32,
    pub _pad0: u8,
    pub is_update: bool,
    pub _pad1: [u8; 2],
}

/// C-ABI mirror of `SiftStagePart` (264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStagePart {
    pub part_id: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub rb: *mut c_void,
    pub _pad0: [u8; 16],
    pub tid_min: u64,
    pub tid_max: u64,
    pub dropped: *mut c_void,
    pub ndropped: c_int,
    pub sub_disordered: bool,
    pub _pad1: [u8; 3],
    pub l0_bounds: CL0Bounds,
}

const _: () = assert!(core::mem::size_of::<CXlL0Append>() == 40);
const _: () = assert!(core::mem::size_of::<CL0Bounds>() == 120);
const _: () = assert!(core::mem::size_of::<CL0Totals>() == 16);
const _: () = assert!(core::mem::size_of::<CStageBy>() == 24);
const _: () = assert!(core::mem::size_of::<CStageDel>() == 72);
const _: () = assert!(core::mem::size_of::<CStagePart>() == 264);

// Verified SiftTxnStage accessors (sizeof == 608).
#[inline]
pub fn st_cx(st: *const c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *st.cast::<*mut c_void>() }
}
#[inline]
pub fn st_spec(st: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(24).cast() }
}
#[inline]
pub fn st_routing_mut(st: *mut c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(200).cast() }
}
#[inline]
pub fn st_updates_slot(st: *mut c_void) -> *mut *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(400).cast() }
}
#[inline]
pub fn st_parts_slot(st: *mut c_void) -> *mut *mut CStagePart {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(408).cast() }
}
#[inline]
pub fn st_nparts_mut(st: *mut c_void) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(416).cast() }
}
#[inline]
pub fn st_cap_parts_mut(st: *mut c_void) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(420).cast() }
}
#[inline]
pub fn st_part_htab_slot(st: *mut c_void) -> *mut *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(424).cast() }
}
#[inline]
pub fn st_part_htab_mask_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(432).cast() }
}
#[inline]
pub fn st_ndropped_mut(st: *mut c_void) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(456).cast() }
}
#[inline]
pub fn st_dels(st: *const c_void) -> *mut CStageDel {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *st.cast::<u8>().add(504).cast() }
}
#[inline]
pub fn st_ndels_mut(st: *mut c_void) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(512).cast() }
}
#[inline]
pub fn st_del_htab_slot(st: *mut c_void) -> *mut *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(520).cast() }
}
#[inline]
pub fn st_del_htab_cap_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(528).cast() }
}
#[inline]
pub fn st_dels_disordered_mut(st: *mut c_void) -> *mut bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(532).cast() }
}
#[inline]
pub fn st_row_source(st: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *st.cast::<u8>().add(600).cast() }
}
#[inline]
pub fn st_sub_max_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(604).cast() }
}

// Verified SiftRowBuf accessors.
#[inline]
pub(crate) fn rb_n(rb: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(16).cast() }
}
#[inline]
pub(crate) fn rb_tid(rb: *const c_void) -> *const u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(24).cast() }
}
#[inline]
pub(crate) fn rb_mem_bytes(rb: *const c_void) -> usize {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(200).cast() }
}

// Verified SiftPartSpec accessors (sizeof == 176).
#[inline]
pub(crate) fn spec_ncols(s: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *s.cast::<u8>().add(0).cast() }
}
#[inline]
pub(crate) fn spec_kinds(s: *const c_void) -> *const c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *s.cast::<u8>().add(8).cast() }
}
#[inline]
pub(crate) fn spec_nsort(s: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *s.cast::<u8>().add(16).cast() }
}
#[inline]
pub(crate) fn spec_time_cols(s: *const c_void) -> [c_int; 2] {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *s.cast::<u8>().add(92).cast() }
}

// Verified SiftCell accessors (sizeof == 56).
pub const SIZEOF_SIFT_CELL: usize = 56;
#[inline]
pub(crate) fn cell_isnull(c: *const u8) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c != 0 }
}
#[inline]
pub(crate) fn cell_tag(c: *const u8) -> u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c.add(1) }
}
#[inline]
pub(crate) fn cell_i(c: *const u8) -> i64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *c.add(8).cast() }
}

#[inline]
pub unsafe fn sift_r3_l0_rowbuf_free(rb: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::sift_rowbuf_free(rb.cast()) };
}
#[inline]
pub unsafe fn sift_r3_l0_rowbuf_drop_at_try(
    rb: *mut c_void,
    idx: c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2_part_l0_ffi::rowbuf_reorder::sift_rowbuf_drop_at(rb.cast(), idx) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_l0_rowbuf_drop_if_try(
    rb: *mut c_void,
    pred: unsafe extern "C" fn(*mut c_void, c_int, *mut c_void) -> bool,
    arg: *mut c_void,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    struct Ctx {
        pred: unsafe extern "C" fn(*mut c_void, c_int, *mut c_void) -> bool,
        arg: *mut c_void,
    }
    unsafe extern "C" fn adapt(
        rb: *mut crate::f2_part_l0_ffi::rowbuf_sort::SiftRowBuf,
        i: c_int,
        ctx: *mut c_void,
    ) -> bool {
        let c = unsafe { &*ctx.cast::<Ctx>() };
        unsafe { (c.pred)(rb.cast(), i, c.arg) }
    }
    let mut ctx = Ctx { pred, arg };
    unsafe {
        *out = crate::f2_part_l0_ffi::rowbuf_reorder::sift_rowbuf_drop_if(
            rb.cast(),
            Some(adapt),
            (&raw mut ctx).cast(),
        );
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_l0_mem_release_os(bytes: usize) {
    crate::r3_core_ffi::memtrack::sift_mem_release_os(bytes);
}
#[inline]
pub unsafe fn sift_r3_l0_part_lock_release(rel: *mut c_void, part_id: u64, kind: c_int) {
    let plk = if kind == 0 { 20986 } else { 20987 };
    unsafe { crate::r3_core_ffi::part_lock::sift_part_lock_release(rel, part_id as u32, plk, 7) };
}
#[inline]
pub unsafe fn sift_r3_l0_part_lock_held(rel: *mut c_void, part_id: u64, kind: c_int) -> bool {
    let plk = if kind == 0 { 20986 } else { 20987 };
    unsafe { crate::r3_core_ffi::part_lock::sift_part_lock_mode_held(rel, part_id as u32, plk, 7) }
}
#[inline]
pub unsafe fn sift_r3_l0_manifest_find_key_try(
    rel: *mut c_void,
    key_lo: *const u8,
    entry_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::del_ops_ffi::sift_r3_del_manifest_find_key_try(
            rel,
            key_lo,
            entry_buf.cast(),
            err,
        )
    }
}

pub use crate::r3_f2_gp_ffi::l0_ffi::pg_l0::{
    sift_r3_l0_bms_add_member_try, sift_r3_l0_bms_del_member, sift_r3_l0_bms_free,
    sift_r3_l0_bms_is_member, sift_r3_l0_call_del_emit_try, sift_r3_l0_cdi_restore_updates_try,
    sift_r3_l0_hot_flush_body_try, sift_r3_l0_hot_flush_post_try, sift_r3_l0_hot_my_shard,
    sift_r3_l0_hot_partition_is_hot, sift_r3_l0_hot_peek_head_try, sift_r3_l0_hot_scan_dir_try,
    sift_r3_l0_hot_settle_body_try, sift_r3_l0_hot_table_gc, sift_r3_l0_hot_table_hot,
    sift_r3_l0_hot_table_try_c, sift_r3_l0_hot_test_fatal_try, sift_r3_l0_hot_write_batches_try,
    sift_r3_l0_hot_write_refs_try, sift_r3_l0_manifest_lock_part_try,
    sift_r3_l0_manifest_route_check_try, sift_r3_l0_manifest_route_try, sift_r3_l0_note_slab_flush,
    sift_r3_l0_pace_pay_try, sift_r3_l0_part_lock_acquire_try, sift_r3_l0_part_tail_read_try,
    sift_r3_l0_part_tail_widen_bounds_try, sift_r3_l0_phase_visit, sift_r3_l0_post_flush_try,
    sift_r3_l0_rowbuf_new_try, sift_r3_l0_slab_flush_at_prep_try, sift_r3_l0_spool_close,
    sift_r3_l0_spool_pool_try, sift_r3_l0_spool_read_try, sift_r3_l0_spool_rewind_try,
    sift_r3_l0_spool_write_top_try, sift_r3_l0_stage_row_source_try, sift_r3_l0_xlog_append_try,
    sift_r3_l0_xlog_desc_try, sift_r3_l0_xlog_redo_try,
};

unsafe extern "C" {
    pub fn sift_l0_shard_of(procno: c_int, nshards: u32) -> u32;

    // Host-safe C hooks in src/col/f2/l0/r3_l0_pg.c

    // Stage part hooks

    // Slab flush & bounds hooks

    // Hot directory hooks

}

#[inline]
pub unsafe fn sift_r3_l0_fsm_note_orphans(rel: *mut c_void) {
    let loc = unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_rel_locator(rel) };
    unsafe {
        crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans(
            core::ptr::from_ref(&loc).cast(),
        )
    };
}

/// Pure-Rust replacement for `sift_r3_l0_bound_set_tid`.
pub(crate) unsafe fn sift_r3_l0_bound_set_tid(buf: *mut u8, tid: u64) {
    let mut sb = crate::flip7_core_root::range::SiftBound::default();
    // SAFETY: `buf` is a 40-byte packed bound; calls Rust `sift_bound_{unpack,set_tid,pack}`.
    unsafe {
        if crate::flip7_core_root::range::sift_bound_unpack(buf, &mut sb)
            && crate::flip7_core_root::range::sift_bound_set_tid(&mut sb, tid)
        {
            crate::flip7_core_root::range::sift_bound_pack(&sb, buf);
        }
    }
}

/// Pure-Rust replacement for `sift_r3_l0_hot_is_dir_try`.
pub(crate) unsafe fn sift_r3_l0_hot_is_dir_try(
    rel: *mut c_void,
    blk: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let bg = slab::BufGuard::read_share(rel, blk)?;
        // SAFETY: `bg.page_ptr()` is a valid pinned 8 KiB page; `out` is writable.
        unsafe { *out = shard_dir::sift_l0_page_is_dir(bg.page_ptr()) };
        Ok(())
    })
}

/// Pure-Rust replacement for `sift_r3_l0_hot_page_info`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_l0_hot_page_info(
    pg: *const c_char,
    lsn_out: *mut u64,
    lower_out: *mut u16,
    ptype_out: *mut u16,
    is_dir_out: *mut bool,
    page_rows_out: *mut u32,
    nrecs_out: *mut u16,
    max_xid_out: *mut u64,
) {
    // SAFETY: `pg` is a valid 8 KiB page and all output pointers are non-null.
    unsafe {
        let page = &*pg.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
        let lsn = sift_f2_l0::l0_wire::slab_page_lsn(page);
        let lower = u16::from_le_bytes([page[12], page[13]]);
        let ptype = sift_f2_wire::page::SiftPageOpaque::decode(page).page_type;
        let is_dir = shard_dir::sift_l0_page_is_dir(pg);
        let slab_non_dir = ptype == SIFT_PT_L0_SLAB && !is_dir;
        *lsn_out = lsn;
        *lower_out = lower;
        *ptype_out = ptype;
        *is_dir_out = is_dir;
        *page_rows_out = if slab_non_dir {
            u32::from(u16::from_le_bytes([page[24 + 16], page[24 + 17]]))
        } else {
            0
        };
        *nrecs_out = if ptype == SIFT_PT_PEND_DEL {
            u16::from_le_bytes([page[24 + 6], page[24 + 7]])
        } else {
            0
        };
        *max_xid_out = if slab_non_dir {
            u64::from_le_bytes([
                page[24 + 32],
                page[24 + 33],
                page[24 + 34],
                page[24 + 35],
                page[24 + 36],
                page[24 + 37],
                page[24 + 38],
                page[24 + 39],
            ])
        } else {
            0
        };
    }
}

/// Pure-Rust replacement for `sift_r3_l0_slab_is_href_try`.
pub(crate) unsafe fn sift_r3_l0_slab_is_href_try(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "testing")]
    {
        // SAFETY: delegates to Rust `sift_r3_l0_slab_is_href`.
        unsafe { href_fetch::sift_r3_l0_slab_is_href(rel, part_id, head, out, err) }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (rel, part_id, head, err);
        // SAFETY: `out` is writable.
        unsafe { *out = false };
        SiftStatus::Ok
    }
}

/// Pure-Rust replacement for `sift_r3_l0_slab_flush_cold_try`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_l0_slab_flush_cold_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    head: u32,
    started: *const u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::r3_f2_gp_ffi::delvec_ffi::sift_r3_dv_alloc_scratch_cx;
    use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
    use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
        sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_release_os,
    };
    use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_r3_rowbuf_new_named;
    use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete;

    // SAFETY: creates scratch context, reads slab into RowBuf, publishes part, cleans up context.
    unsafe {
        let cur = sift_r3_mcxt_current();
        let cx = sift_r3_dv_alloc_scratch_cx(cur, c"sift l0 slab flush".as_ptr(), err);
        if cx.is_null() {
            return SiftStatus::ErrOom;
        }
        let old = sift_r3_mcxt_switch(cx);
        let mut rb: *mut crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf = core::ptr::null_mut();
        let mut st = sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb, err);
        if st == SiftStatus::Ok {
            let mut pages: *mut u32 = core::ptr::null_mut();
            let mut npages: c_int = 0;
            let mut is_href = false;
            st = slab::sift_r3_l0_slab_read_full(
                rel,
                part_id,
                head,
                rb.cast(),
                spec,
                core::ptr::null_mut(),
                0,
                core::ptr::null(),
                &mut pages,
                &mut npages,
                &mut is_href,
                err,
            );
            if st == SiftStatus::Ok {
                st = slab::sift_r3_l0_slab_publish(
                    rel,
                    part_id,
                    key_lo,
                    spec,
                    rb.cast(),
                    pages,
                    npages,
                    started,
                    out,
                    err,
                );
            }
            sift_r3_l0_rowbuf_free(rb.cast());
        }
        let freed = sift_r3_p1_ctx_mem_allocated(cx);
        let _ = sift_r3_mcxt_switch(old);
        sift_r3_rb_ctx_delete(cx);
        sift_r3_p1_mem_release_os(freed);
        st
    }
}

/// Pure-Rust replacement for `sift_r3_l0_hot_test_draining_try`.
pub(crate) unsafe fn sift_r3_l0_hot_test_draining_try(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hbuf = [0u64; 80];
    // SAFETY: initializes `SiftHrefIo` and reads directory header via Rust `sift_r3_l0_dir_read`.
    unsafe {
        href_fetch::sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32);
        let io_ptr = hbuf
            .as_ptr()
            .cast::<u8>()
            .add(552)
            .cast::<shard_dir::CL0PageIO>();
        let mut dir = crate::r3_f2_gp_ffi::uniq_ffi::CL0ShardDirData::default();
        let st = shard_dir::sift_r3_l0_dir_read(io_ptr, anchor, &mut dir, err);
        if st == SiftStatus::Ok {
            *out = dir.draining_slab_blk;
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_l0_shm_dir_blk(shm: *const c_void) -> u32 {
    // SAFETY: `shm` is a valid `CL0ShardShm *`.
    unsafe {
        (*shm.cast::<shard_dir::CL0ShardShm>())
            .dir_blk
            .load(core::sync::atomic::Ordering::Relaxed)
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_l0_shm_heapref(shm: *const c_void) -> u32 {
    // SAFETY: `shm` is a valid `CL0ShardShm *`.
    unsafe {
        (*shm.cast::<shard_dir::CL0ShardShm>())
            .heapref
            .load(core::sync::atomic::Ordering::Relaxed)
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_l0_shm_active(shm: *const c_void) -> u32 {
    // SAFETY: `shm` is a valid `CL0ShardShm *`.
    unsafe {
        (*shm.cast::<shard_dir::CL0ShardShm>())
            .active
            .load(core::sync::atomic::Ordering::Relaxed)
    }
}
