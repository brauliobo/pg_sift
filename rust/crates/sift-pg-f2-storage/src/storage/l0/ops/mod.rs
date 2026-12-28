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
pub use crate::storage::l0::ops::stage::part::*;
use core::ffi::{c_char, c_int, c_void};
pub use hot::*;
pub use href::*;
pub use href_fetch::*;
pub use shard_dir::*;
pub use sift_abi::range::SIFT_BOUND_TID_MAX;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub use slab::*;
pub use slab_flush::*;
pub use stage::*;
pub use xlog::*;
pub const SIFT_L0_SLAB_SEALED: u16 = 1;
pub use crate::f2::consts::SIFT_L0_SLAB_SHARD_DIR;
pub const SIFT_L0_SLAB_REV: u16 = 4;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_HEAPREF;
pub const SIFT_L0_DIR_HEAPREF: u16 = 1;
pub use crate::abi::consts::{SIFT_PT_L0_SLAB, SIFT_PT_PEND_DEL};
pub const SIZEOF_L0_SLAB_HDR: u32 = 40;
pub use crate::f2::storage::abi::consts::{
    SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1, SIFT_L0B_NONEMPTY,
};
pub const SIFT_STAGE_VALUES: c_int = 0;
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
pub use sift_pg_table::types::CL0Bounds;
pub use sift_pg_table::types::{CStageBy, CStageDel};
/// C-ABI mirror of `SiftStagePart` (264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStagePart {
    pub part_id: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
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
const _: () = assert!(core::mem::size_of::<CL0Totals>() == 16);
const _: () = assert!(core::mem::size_of::<CStagePart>() == 264);
#[inline]
pub fn st_cx(st: *const sift_abi::HostTransactionStage) -> *mut sift_abi::HostMemCtx {
    unsafe { (*st.cast::<*mut c_void>()).cast() }
}
#[inline]
pub fn st_spec(
    st: *const sift_abi::HostTransactionStage,
) -> *const sift_pg_base::abi::CSiftPartSpec {
    unsafe { st.byte_add(24).cast() }
}
#[inline]
pub(crate) fn rb_n(rb: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf) -> c_int {
    unsafe { (*rb).n }
}
#[inline]
pub(crate) fn rb_tid(rb: &crate::f2::storage::l0::rowbuf_sort::SiftRowBuf) -> *const u64 {
    rb.tid
}
#[inline]
pub(crate) fn rb_mem_bytes(rb: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf) -> usize {
    unsafe { (*rb).mem_bytes as usize }
}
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
#[inline]
pub unsafe fn sift_r3_l0_rowbuf_free(rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf) {
    unsafe { crate::f2::storage::l0::rowbuf::sift_rowbuf_free(rb.cast()) };
}
#[inline]
pub unsafe fn sift_r3_l0_rowbuf_drop_at_try(
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    idx: c_int,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_drop_at(rb, idx) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_l0_rowbuf_drop_if_try(
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    pred: crate::f2::storage::l0::rowbuf_reorder::SiftRowDrop,
    arg: *mut c_void,
    out: &mut c_int,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_drop_if(rb, Some(pred), arg);
    }
    SiftStatus::Ok
}
pub use crate::f2::storage::codec::p1::sift_r3_p1_mem_release_os as sift_r3_l0_mem_release_os;
#[inline]
pub unsafe fn sift_r3_l0_part_lock_release(rel: *mut HostRel, part_id: u64, kind: c_int) {
    let plk = if kind == 0 { 20986 } else { 20987 };
    unsafe { crate::host::sift_part_lock_release(rel, part_id as u32, plk, 7) };
}
#[inline]
pub unsafe fn sift_r3_l0_part_lock_held(rel: *mut HostRel, part_id: u64, kind: c_int) -> bool {
    let plk = if kind == 0 { 20986 } else { 20987 };
    unsafe { crate::host::sift_part_lock_mode_held(rel, part_id as u32, plk, 7) }
}
#[inline]
pub unsafe fn sift_r3_l0_manifest_find_key_try(
    rel: *mut HostRel,
    key_lo: *const u8,
    entry_buf: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::del::sift_r3_del_manifest_find_key_try(
            rel,
            key_lo,
            entry_buf.cast(),
            err,
        )
    }
}
pub use crate::f2::storage::l0::ops::pg::l0::{
    SiftR3L0HotFlushBodyTryArgs, SiftR3L0HotPeekHeadTryArgs, SiftR3L0HotSettleBodyTryArgs,
    SiftR3L0HotWriteBatchesTryArgs, SiftR3L0HotWriteRefsTryArgs, sift_r3_l0_bms_add_member_try,
    sift_r3_l0_bms_del_member, sift_r3_l0_bms_free, sift_r3_l0_bms_is_member,
    sift_r3_l0_cdi_restore_updates_try, sift_r3_l0_hot_flush_body_try,
    sift_r3_l0_hot_flush_post_try, sift_r3_l0_hot_my_shard, sift_r3_l0_hot_partition_is_hot,
    sift_r3_l0_hot_peek_head_try, sift_r3_l0_hot_scan_dir_try, sift_r3_l0_hot_settle_body_try,
    sift_r3_l0_hot_table_hot, sift_r3_l0_hot_table_try_c, sift_r3_l0_hot_test_fatal_try,
    sift_r3_l0_hot_write_batches_try, sift_r3_l0_hot_write_refs_try,
    sift_r3_l0_manifest_lock_part_try, sift_r3_l0_manifest_route_check_try,
    sift_r3_l0_manifest_route_try, sift_r3_l0_note_slab_flush, sift_r3_l0_pace_pay_try,
    sift_r3_l0_part_lock_acquire_try, sift_r3_l0_part_tail_read_try,
    sift_r3_l0_part_tail_widen_bounds_try, sift_r3_l0_phase_visit, sift_r3_l0_post_flush_try,
    sift_r3_l0_rowbuf_new_try, sift_r3_l0_slab_flush_at_prep_try, sift_r3_l0_spool_close,
    sift_r3_l0_spool_pool_try, sift_r3_l0_spool_read_try, sift_r3_l0_spool_rewind_try,
    sift_r3_l0_spool_write_top_try, sift_r3_l0_stage_row_source_try, sift_r3_l0_xlog_append_try,
    sift_r3_l0_xlog_desc_try, sift_r3_l0_xlog_redo_try,
};
#[inline]
pub unsafe fn sift_r3_l0_fsm_note_orphans(rel: *mut HostRel) {
    let loc = unsafe { crate::f2::storage::l0::uniq::sift_r3_uniq_rel_locator(rel) };
    unsafe { crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans(core::ptr::from_ref(&loc)) };
}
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
pub(crate) unsafe fn sift_r3_l0_hot_is_dir_try(
    rel: *mut HostRel,
    blk: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let bg = slab::BufGuard::read_share(rel, blk)?;
    unsafe { *out = shard_dir::sift_l0_page_is_dir(bg.page_ptr()) };
    Ok(())
}
pub(crate) struct SiftR3L0HotPageInfoArgs<'a5, 'a6> {
    pub(crate) nrecs_out: &'a5 mut u16,
    pub(crate) max_xid_out: &'a6 mut u64,
}
impl<'a5, 'a6> SiftR3L0HotPageInfoArgs<'a5, 'a6> {
    #[inline(always)]
    pub(crate) fn new(nrecs_out: &'a5 mut u16, max_xid_out: &'a6 mut u64) -> Self {
        Self {
            nrecs_out,
            max_xid_out,
        }
    }
}

pub(crate) unsafe fn sift_r3_l0_hot_page_info(
    pg: *const c_char,
    lsn_out: &mut u64,
    lower_out: &mut u16,
    ptype_out: &mut u16,
    is_dir_out: &mut bool,
    page_rows_out: &mut u32,
    SiftR3L0HotPageInfoArgs {
        nrecs_out,
        max_xid_out,
    }: SiftR3L0HotPageInfoArgs<'_, '_>,
) {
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
pub(crate) unsafe fn sift_r3_l0_slab_is_href_try(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "testing")]
    {
        unsafe {
            sift_pg_base::guard::run_ffi(err, || {
                href_fetch::sift_r3_l0_slab_is_href(rel, part_id, head, out)
            })
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (rel, part_id, head, err);
        *out = false;
        SiftStatus::Ok
    }
}
pub(crate) struct SiftR3L0SlabFlushColdTryArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) key_lo: *const u8,
    pub(crate) spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub(crate) head: u32,
    pub(crate) started: *const u64,
    pub(crate) out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_l0_slab_flush_cold_try(
    SiftR3L0SlabFlushColdTryArgs {
        rel,
        part_id,
        key_lo,
        spec,
        head,
        started,
        out,
        err,
    }: SiftR3L0SlabFlushColdTryArgs<'_, '_>,
) -> SiftStatus {
    use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
    use crate::f2::storage::codec::p1::{sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_release_os};
    use crate::f2::storage::l0::delvec::sift_r3_dv_alloc_scratch_cx;
    use crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_new_named;
    use crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete;
    unsafe {
        let cur = sift_r3_mcxt_current();
        let cx = sift_r3_dv_alloc_scratch_cx(cur, c"sift l0 slab flush".as_ptr(), err);
        if cx.is_null() {
            return SiftStatus::ErrOom;
        }
        let old = sift_r3_mcxt_switch(cx.cast());
        let mut rb = core::ptr::null_mut();
        let mut st = sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb, err);
        if st == SiftStatus::Ok {
            let mut pages = core::ptr::null_mut();
            let mut npages: c_int = 0;
            let mut is_href = false;
            st = slab::sift_r3_l0_slab_read_full(
                rel,
                part_id,
                head,
                rb.cast(),
                spec,
                core::ptr::null_mut(),
                slab::SiftR3L0SlabReadFullArgs {
                    tid: 0,
                    want_cols: core::ptr::null(),
                    pages: &mut pages,
                    npages: &mut npages,
                    out: &mut is_href,
                    err,
                },
            );
            if st == SiftStatus::Ok {
                st = sift_pg_base::guard::run_ffi(err, || {
                    slab::sift_r3_l0_slab_publish(slab::SiftR3L0SlabPublishArgs {
                        rel,
                        part_id,
                        key_lo,
                        spec,
                        rb: rb.cast(),
                        pages,
                        npages,
                        started,
                        out,
                    })
                });
            }
            sift_r3_l0_rowbuf_free(rb.cast());
        }
        let freed = sift_r3_p1_ctx_mem_allocated(cx.cast());
        let _ = sift_r3_mcxt_switch(old);
        sift_r3_rb_ctx_delete(cx.cast());
        sift_r3_p1_mem_release_os(freed);
        st
    }
}
pub(crate) unsafe fn sift_r3_l0_hot_test_draining_try(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut hbuf = [0u64; 80];
    unsafe {
        href_fetch::sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32);
        let io_ptr = hbuf.as_ptr().byte_add(552).cast::<shard_dir::CL0PageIO>();
        let mut dir = crate::f2::storage::l0::uniq::CL0ShardDirData::default();
        let st = sift_pg_base::guard::run_ffi(err, || {
            shard_dir::sift_r3_l0_dir_read(io_ptr, anchor, &mut dir)
        });
        if st == SiftStatus::Ok {
            *out = dir.draining_slab_blk;
        }
        st
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_l0_shm_dir_blk(shm: *const c_void) -> u32 {
    unsafe {
        (*shm.cast::<shard_dir::CL0ShardShm>())
            .dir_blk
            .load(core::sync::atomic::Ordering::Relaxed)
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_l0_shm_heapref(shm: *const c_void) -> u32 {
    unsafe {
        (*shm.cast::<shard_dir::CL0ShardShm>())
            .heapref
            .load(core::sync::atomic::Ordering::Relaxed)
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_l0_shm_active(shm: *const c_void) -> u32 {
    unsafe {
        (*shm.cast::<shard_dir::CL0ShardShm>())
            .active
            .load(core::sync::atomic::Ordering::Relaxed)
    }
}
sift_pg_base::ptr_field_accessors! {
    pub fn st_routing_mut(st: *mut sift_abi::HostTransactionStage) -> *mut c_void = @200;
    pub fn st_updates_slot(st: *mut sift_abi::HostTransactionStage) -> *mut *mut c_void = @400;
    pub fn st_parts_slot(st: *mut sift_abi::HostTransactionStage) -> *mut *mut CStagePart = @408;
    pub fn st_nparts_mut(st: *mut sift_abi::HostTransactionStage) -> *mut c_int = @416;
    pub fn st_cap_parts_mut(st: *mut sift_abi::HostTransactionStage) -> *mut c_int = @420;
    pub fn st_part_htab_slot(st: *mut sift_abi::HostTransactionStage) -> *mut *mut u32 = @424;
    pub fn st_part_htab_mask_mut(st: *mut sift_abi::HostTransactionStage) -> *mut u32 = @432;
    pub fn st_ndropped_mut(st: *mut sift_abi::HostTransactionStage) -> *mut c_int = @456;
    pub fn st_ndels_mut(st: *mut sift_abi::HostTransactionStage) -> *mut c_int = @512;
    pub fn st_del_htab_slot(st: *mut sift_abi::HostTransactionStage) -> *mut *mut u32 = @520;
    pub fn st_del_htab_cap_mut(st: *mut sift_abi::HostTransactionStage) -> *mut u32 = @528;
    pub fn st_dels_disordered_mut(st: *mut sift_abi::HostTransactionStage) -> *mut bool = @532;
    pub fn st_sub_max_mut(st: *mut sift_abi::HostTransactionStage) -> *mut u32 = @604;
}
sift_pg_base::ptr_field_accessors! { val;
    pub fn st_dels(st: *const sift_abi::HostTransactionStage) -> *mut CStageDel = @504;
    pub fn st_row_source(st: *const sift_abi::HostTransactionStage) -> c_int = @600;
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_l0_ops: sift_pg_base::FnTable<10> =
    sift_pg_base::FnTable([
        l0_api::sift_l0_scan as *const ::core::ffi::c_void,
        l0_api::sift_l0_slab_flush as *const ::core::ffi::c_void,
        l0_api::sift_l0_xlog_desc as *const ::core::ffi::c_void,
        l0_api::sift_l0_xlog_redo as *const ::core::ffi::c_void,
        stage::api::sift_stage_dead as *const ::core::ffi::c_void,
        stage::api::sift_stage_delete as *const ::core::ffi::c_void,
        stage::api::sift_stage_flush as *const ::core::ffi::c_void,
        stage::api::sift_stage_get as *const ::core::ffi::c_void,
        stage::flush::sift_r3_sf_layout_on_subxact as *const ::core::ffi::c_void,
        stage::flush::sift_r3_sf_layout_on_xact_end as *const ::core::ffi::c_void,
    ]);
