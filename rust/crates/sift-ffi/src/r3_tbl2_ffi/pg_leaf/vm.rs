//! Direct Rust replacement for `src/host_pg/table_f2_vm_pg.c`.

#[path = "vm_sweep.rs"]
mod sweep;
pub(crate) use sweep::*;

use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;
use sift_table_am::vm_sweep::SIFT_VM_LOCK_SLOTS;

use sift_f2_manifest::wire::{SiftColMetaPageData, SiftPartitionEntry};

use crate::f2_fsm_manifest_ffi::mf_rt_aux::{read_col_delta_inner, read_parts_vec};
use crate::f2_fsm_manifest_ffi::mf_rt_read::{StructReadGuard, collect_range_inner};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::{part_tail_read_chain_inner, part_tail_read_inner};
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try;
use crate::f2_storage::store::{sift_f2_store_cached, store_open_impl};
use crate::f2d_storage_ffi::abi::{CGranuleDesc, CPendDelRec};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    sift_f2_step_budget, sift_maint_step_active, sift_maint_step_bytes, sift_maint_step_spent,
};
use crate::f2d_storage_ffi::compact_core_ffi::vac_run_api::sift_part_lock_acquire;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, sift_f2s3_chk_mcxt_create_try,
};
use crate::f2d_storage_ffi::pg_prims::{
    sift_f2_pg_check_interrupts_try, sift_f2_pg_vac_delay_point_try,
    sift_r3_del_manifest_find_entry_try, sift_r3_l0_pace_pay_try,
};
use crate::ffi_guard;
use crate::flip4_table_f2::vac_helpers::{
    CSiftVacOrphanBatch, sift_tbl_vacuum_orphan_batch_free, sift_tbl_vacuum_orphan_batch_init,
    sift_tbl_vacuum_tid_limit,
};
use crate::flip4_table_f2::vm_clear_orphan::{
    COrphanCount, CSiftVmOrphanSeen, sift_rs_vm_counts_stored, sift_tbl_vm_orphan_clear,
    sift_tbl_vm_orphan_read,
};
use crate::flip4_table_f2::vm_recycle::{
    CSiftVblkRelPool, CSiftVmClearRange, sift_tbl_vm_recycle_drain_runs,
    sift_tbl_vm_recycle_exit_cb, sift_tbl_vm_recycle_gen, sift_tbl_vm_recycle_resv_floor,
    sift_tbl_vm_recycle_sweep,
};
use crate::guard::host_try;
use crate::r3_core_ffi::cachebudget::CCacheKind;
use crate::r3_core_ffi::cachebudget_evict::sift_cache_register;
use crate::r3_core_ffi::cachebudget_ops::{
    sift_cache_delete_context, sift_rs_r3_cache_create_context,
};
use crate::r3_core_ffi::dispatch::sift_xact_callback;
use crate::r3_core_ffi::memtrack::{sift_mem_budget_bytes, sift_mem_release_os};
use crate::r3_core_ffi::part_lock::sift_part_lock_release;
use crate::r3_csys_ffi::shm_dsmreg::{sift_rs_dsm_find_build, sift_rs_dsm_try};
use crate::r3_f2_fm_ffi::col_delta_core::CSiftColDeltaPageData;
use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_col_delta_page_check;
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_r3_pend_del_read_chain;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta_exports::sift_r3_dv_refresh_desc;
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_read_next_fxid;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_r3_pin_granule_tids;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_r3_pin_open;
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_read_full;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::{sift_r3_rowbuf_new_named, sift_rowbuf_free};
use crate::r3_f2_pc_ffi::pg_mcxt_delete;
use crate::r3_f2_pc_ffi::tier_policy_ffi::sql::sift_ttl_rearm_rocompat;
use crate::r3_tbl2_ffi::cd_dir_cov::{
    CSiftColDeltaDirHdr, CSiftColDeltaPageReader, sift_cddir_page_check,
};
use crate::r3_tbl2_ffi::cd_fold::{
    CSiftColDeltaGc, sift_rs_col_delta_fold_gens, sift_rs_col_delta_gc,
};
use crate::r3_tbl2_ffi::cd_io::sift_rs_col_delta_fresh_entry;
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::pg_leaf::dispatch::vm_store_meta_inner;
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, SIFT_PART_EXT_REMOTE, hold_pin_try, lock_op, sift_f2_pg_col_meta_shm_try,
    sift_f2_pg_my_db, sift_f2_pg_rel_info, sift_f2_pg_sys_rel_gone_try, sift_f2_pg_vm_op_try,
    tbl_extra,
};
use crate::r3_tbl2_ffi::tbl_ddl::sift_rs_tbl_f2_flush_all_slabs;
use crate::r3_tbl2_ffi::tbl_vm::{CVmIo, CVmMetaSnap, CVmPartMeta, CVmPartSnap};
use crate::r3_tbl2_ffi::{
    INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PARTENTRY_HAS_COL_DELTA,
};
use crate::tbc_rest_ffi::shm_dhash::{
    CDHashLocal, sift_shm_dhash_delete, sift_shm_dhash_delete_if, sift_shm_dhash_insert_capped,
    sift_shm_dhash_lookup_copy, sift_shm_dhash_mutate, sift_shm_dhash_visit,
};
use crate::tbc_rest_ffi::shm_lease::sift_lease_vblock_cursor;
use crate::tbc_rest_ffi::shm_manifest_epoch::sift_shm_manifest_register_invalidator;
use crate::tbc_rest_ffi::shm_tid::{sift_rs_shm_tid_lease_floor, sift_shm_tid_vm_changes};
use crate::tbc_rest_ffi::tbl_vm_lease::{
    sift_tbl_vm_active, sift_tbl_vm_lease_evict_cb, sift_tbl_vm_lease_exit_cb,
    sift_tbl_vm_lease_inval_cb, sift_tbl_vm_lease_xact_cb,
};

const SIFT_ROCOMPAT_TABLE_VM: u64 = 1u64 << 5;
const SIFT_COL_DELTA_ANCHOR_MAGIC: u32 = 0x4344_4C41;
const SIFT_COL_DELTA_ANCHOR_VER: u16 = 1;
const SIFT_CDLA_KNOWN: u16 = 0x1F;
const SIFT_PAGE_HEADER_SIZE: usize = 24;
const SIFT_PART_CHANGE: c_int = 20986;
const PG_SHARE_LOCK: c_int = 5;
const SIFT_BUDGET_MAINT_MEM: c_int = 2;
const ORPHAN_SHARD_CAP: u32 = 1024;

use crate::r3_tbl2_ffi::pg_leaf::dml::sift_tbl_f2_tid_reset;
use crate::r3_tbl2_ffi::pg_leaf::vac::{
    vac_compact_chunks_try as sift_r3_vac_compact_chunks_try,
    vac_cutoff_allowable as sift_r3_vac_cutoff_allowable,
};

use crate::r3_core_ffi::core_vis_dsm_ops::dsm_host_code_id as sift_dsm_host_code_id;

unsafe extern "C" {
    fn sift_f2_pg_tranche(tr: c_int, name: *const c_char) -> c_int;
    fn sift_shm_dhash_ctrl_init(ctrl: *mut c_void, tranche: c_int, key_size: u32, val_size: u32);
    fn sift_shm_register_before_exit(cb: unsafe extern "C" fn(c_int, usize), arg: usize);
    fn sift_f2_invalidator_register(cb: unsafe extern "C" fn(u32));
    fn sift_shm_dhash_attach(
        loc: *mut CDHashLocal,
        ctrl: *mut c_void,
        create: bool,
        ctx_name: *const c_char,
    ) -> bool;
    fn sift_f2_pin_unhold(pin: *mut c_void);
}

use crate::r3_tbl2_ffi::cd_api_io::CSiftColDeltaDiskReader as CdDiskReader;
use crate::r3_tbl2_ffi::pg_leaf::cd_exec::sift_col_delta_disk_reader;

#[repr(C)]
#[derive(Copy, Clone)]
struct OrphanKey {
    db: u32,
    rel: u32,
}

#[repr(C)]
struct OrphanShmPrefix {
    tranche: c_int,
    _pad: u32,
    made: AtomicU64,
}

#[derive(Copy, Clone)]
struct VmlState {
    reg: bool,
    cx: *mut c_void,
}

struct DhashState {
    raw: *mut c_void,
    ctrl: *mut c_void,
    tried: bool,
    exit_hooked: bool,
    loc: CDHashLocal,
}

impl DhashState {
    const fn new() -> Self {
        Self {
            raw: ptr::null_mut(),
            ctrl: ptr::null_mut(),
            tried: false,
            exit_hooked: false,
            loc: CDHashLocal {
                ctrl: ptr::null_mut(),
                area: ptr::null_mut(),
                area_cx: ptr::null_mut(),
                exit_registered: false,
            },
        }
    }
}

thread_local! {
    static VML_STATE: Cell<VmlState> = const { Cell::new(VmlState { reg: false, cx: ptr::null_mut() }) };
    static RECYCLE_SHM: RefCell<DhashState> = const { RefCell::new(DhashState::new()) };
    static ORPHAN_SHM: RefCell<DhashState> = const { RefCell::new(DhashState::new()) };
}

#[inline]
fn rel_loc_eq(a: CRelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

#[inline]
fn to_shm_loc(a: CRelFileLocator) -> RelFileLocator {
    RelFileLocator {
        spc_oid: a.spc_oid,
        db_oid: a.db_oid,
        rel_number: a.rel_number,
    }
}

/* ---- VM Lease host helpers ---- */

pub(crate) unsafe fn vml_is_active(rel: *mut c_void) -> bool {
    let mut flags = 0u8;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
        )
    };
    (flags & (1 << 5)) != 0 && (flags & ((1 << 0) | (1 << 1))) == 0
}

pub(crate) unsafe fn vml_is_temp_or_recovery(rel: *mut c_void) -> bool {
    let mut flags = 0u8;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
        )
    };
    (flags & ((1 << 0) | (1 << 1))) != 0
}

pub(crate) unsafe fn vml_rel_info(
    rel: *mut c_void,
    loc: *mut RelFileLocator,
    rid: *mut u32,
    hash: *mut u32,
) {
    let mut cloc = CRelFileLocator::default();
    unsafe { sift_f2_pg_rel_info(rel, &mut cloc, rid, hash, ptr::null_mut()) };
    if !loc.is_null() {
        unsafe { *loc = to_shm_loc(cloc) };
    }
}

pub(crate) unsafe fn vml_store_next_vblock(store: *mut c_void) -> u64 {
    unsafe { (*tbl_extra(store)).pool.next_vblock }
}

pub(crate) unsafe fn vml_store_clear_pool(store: *mut c_void) {
    let p = unsafe { &mut (*tbl_extra(store)).pool };
    p.next_vblock = 0;
    p.end_vblock = 0;
    p.next_off = 1;
    p.refill_vblocks = 0;
}

pub(crate) unsafe fn vml_reset_run(relid: u32, loc: *const RelFileLocator) {
    let s = unsafe { sift_f2_store_cached(relid) };
    if !s.is_null() && rel_loc_eq(unsafe { (*s).locator }, unsafe { *loc }) {
        unsafe { sift_tbl_f2_tid_reset(s.cast()) };
    }
}

pub(crate) unsafe fn vml_run_left(relid: u32, loc: *const RelFileLocator) -> bool {
    let s = unsafe { sift_f2_store_cached(relid) };
    if s.is_null() || !rel_loc_eq(unsafe { (*s).locator }, unsafe { *loc }) {
        return false;
    }
    let p = unsafe { &(*tbl_extra(s.cast())).pool };
    p.next_vblock < p.end_vblock
}

pub(crate) fn vml_inval_hits(relhash: u32, hv: u32) -> bool {
    hv == 0 || hv == relhash
}

pub(crate) unsafe fn vml_cx_drop() {
    let mut st = VML_STATE.get();
    if !st.cx.is_null() {
        unsafe { sift_cache_delete_context(st.cx) };
        st.cx = ptr::null_mut();
        VML_STATE.set(st);
    }
}

extern "C" fn vml_exit_tramp(_code: c_int, _arg: usize) {
    sift_tbl_vm_lease_exit_cb();
}
unsafe extern "C" fn vml_xact_tramp(ev: c_int, _arg: *mut c_void) {
    sift_tbl_vm_lease_xact_cb(ev);
}
unsafe extern "C" fn vml_oldest_tramp(_ctx: *mut c_void) -> u64 {
    u64::MAX
}
unsafe extern "C" fn vml_evict_one_tramp(_ctx: *mut c_void) -> bool {
    false
}
unsafe extern "C" fn vml_evict_tramp(_ctx: *mut c_void) {
    sift_tbl_vm_lease_evict_cb();
}

struct SyncCacheKind(CCacheKind);
unsafe impl Sync for SyncCacheKind {}

static VML_CACHE_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_vm_leases".as_ptr(),
    oldest: Some(vml_oldest_tramp),
    evict_one: Some(vml_evict_one_tramp),
    evict_all: Some(vml_evict_tramp),
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});

pub(crate) unsafe fn vml_ensure_hooks_try(err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let mut st = VML_STATE.get();
        if !st.reg {
            unsafe {
                sift_shm_register_before_exit(vml_exit_tramp, 0);
                sift_xact_callback(Some(vml_xact_tramp), ptr::null_mut());
                sift_f2_invalidator_register(sift_tbl_vm_lease_inval_cb);
                sift_cache_register(&VML_CACHE_KIND.0);
            }
            st.reg = true;
            VML_STATE.set(st);
        }
        if st.cx.is_null() {
            let mut cx = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_rs_r3_cache_create_context(c"sift cache vm leases".as_ptr(), &mut cx, eb)
            })?;
            st.cx = cx;
            VML_STATE.set(st);
        }
        Ok(())
    })
}

pub(crate) unsafe fn vml_rel_gone_try(
    relid: u32,
    rnum: u32,
    out_gone: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2_pg_sys_rel_gone_try(relid, rnum, out_gone, err) }
}

pub(crate) unsafe fn vml_meta_counts_try(
    rel: *mut c_void,
    act: *mut bool,
    tot: *mut u64,
    vis: *mut u32,
    frz: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut flags = 0u8;
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
            )
        };
        let active = (flags & (1 << 5)) != 0;
        unsafe { *act = active };
        if active {
            host_try(|eb| unsafe { sift_f2_pg_col_meta_shm_try(rel, tot, vis, frz, eb) })?;
        }
        Ok(())
    })
}

/* ---- VM Recycle SHM helpers ---- */

pub(crate) unsafe fn vmr_rel_loc_temp(rel: *mut c_void, loc: *mut RelFileLocator) -> bool {
    let mut cloc = CRelFileLocator::default();
    let mut flags = 0u8;
    unsafe { sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), ptr::null_mut(), &mut flags) };
    unsafe { *loc = to_shm_loc(cloc) };
    (flags & (1 << 0)) != 0
}

#[repr(C, align(128))]
struct F2VmRecycleShm {
    tranche: c_int,
    _pad: [u8; 124],
    pools: [u8; 8448],
}

#[repr(C, align(128))]
struct F2VmOrphanShm {
    tranche: c_int,
    _pad0: u32,
    made: core::sync::atomic::AtomicU64,
    _pad1: [u8; 112],
    counts: [u8; 8448],
}

unsafe extern "C" fn vm_recycle_shm_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe { ptr::write_bytes(ptr.cast::<u8>(), 0, size_of::<F2VmRecycleShm>()) };
    let s = unsafe { &mut *ptr.cast::<F2VmRecycleShm>() };
    s.tranche = unsafe { sift_f2_pg_tranche(-1, c"SiftVblkRecycle".as_ptr()) };
    unsafe {
        sift_shm_dhash_ctrl_init(
            s.pools.as_mut_ptr().cast(),
            s.tranche,
            12,
            24 + 128 * 8 + 64 * 16,
        )
    };
}

unsafe extern "C" fn vm_orphan_shm_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe { ptr::write_bytes(ptr.cast::<u8>(), 0, size_of::<F2VmOrphanShm>()) };
    let s = unsafe { &mut *ptr.cast::<F2VmOrphanShm>() };
    s.tranche = unsafe { sift_f2_pg_tranche(-1, c"SiftVmOrphans".as_ptr()) };
    unsafe { sift_shm_dhash_ctrl_init(s.counts.as_mut_ptr().cast(), s.tranche, 8, 16) };
}

unsafe fn vm_dsm_attach(which: c_int, create: bool, ctrl_out: *mut *mut c_void) -> *mut c_void {
    let mut raw = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    if which == 0 {
        let name = c"sift_vblk_recycle_2".as_ptr();
        let raw = crate::r3_tbl2_ffi::pg_leaf::dsm_attach_or_create(
            name,
            size_of::<F2VmRecycleShm>(),
            vm_recycle_shm_init,
            create,
        );
        if !raw.is_null() {
            let s = unsafe { &mut *raw.cast::<F2VmRecycleShm>() };
            unsafe {
                let _ = sift_f2_pg_tranche(s.tranche, c"SiftVblkRecycle".as_ptr());
                *ctrl_out = s.pools.as_mut_ptr().cast();
            }
        }
    } else {
        let _ = unsafe {
            sift_rs_dsm_try(
                c"sift_vm_orphans".as_ptr(),
                size_of::<F2VmOrphanShm>(),
                vm_orphan_shm_init,
                false,
                0,
                &mut raw,
                &mut eb,
            )
        };
        if !raw.is_null() {
            let s = unsafe { &mut *raw.cast::<F2VmOrphanShm>() };
            unsafe {
                let _ = sift_f2_pg_tranche(s.tranche, c"SiftVmOrphans".as_ptr());
                *ctrl_out = s.counts.as_mut_ptr().cast();
            }
        }
    }
    raw
}

pub(crate) unsafe fn vmr_attach(create: bool) -> bool {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.ctrl.is_null() && (create || !s.tried) {
            if create {
                s.tried = true;
            }
            let mut ctrl = ptr::null_mut();
            let raw = unsafe { vm_dsm_attach(0, create, &mut ctrl) };
            if !raw.is_null() {
                s.raw = raw;
                s.ctrl = ctrl;
            }
        }
        if s.ctrl.is_null() {
            return false;
        }
        if !s.loc.area.is_null() && s.loc.ctrl == s.ctrl {
            return true;
        }
        let ctrl = s.ctrl;
        unsafe {
            sift_shm_dhash_attach(
                &mut s.loc,
                ctrl,
                create,
                c"sift cache vblock recycle".as_ptr(),
            )
        }
    })
}

extern "C" fn vmr_exit_tramp(_c: c_int, _a: usize) {
    sift_tbl_vm_recycle_exit_cb();
}

pub(crate) unsafe fn vmr_register_exit() {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        if !s.exit_hooked {
            unsafe { sift_shm_register_before_exit(vmr_exit_tramp, 0) };
            s.exit_hooked = true;
        }
    });
}

pub(crate) unsafe fn vmr_register_invalidators(
    dr: unsafe extern "C" fn(*const RelFileLocator),
    dd: extern "C" fn(u32),
) {
    sift_shm_manifest_register_invalidator(Some(dr), Some(dd));
}

pub(crate) unsafe fn vmr_mutate(
    loc: *const RelFileLocator,
    h: u64,
    create: bool,
    cb: unsafe extern "C" fn(*mut c_void, bool, *mut c_void),
    arg: *mut c_void,
) -> bool {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        unsafe {
            sift_shm_dhash_mutate(
                &mut s.loc,
                loc.cast(),
                h,
                create,
                Some(cb),
                arg,
                ptr::null_mut(),
            )
        }
    })
}

pub(crate) unsafe fn vmr_lookup_copy(
    loc: *const RelFileLocator,
    h: u64,
    snap: *mut CSiftVblkRelPool,
) -> bool {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        unsafe { sift_shm_dhash_lookup_copy(&mut s.loc, loc.cast(), h, snap.cast()) }
    })
}

pub(crate) unsafe fn vmr_delete(loc: *const RelFileLocator, h: u64) {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        let _ = unsafe { sift_shm_dhash_delete(&mut s.loc, loc.cast(), h) };
    });
}

unsafe extern "C" fn vmr_match_db_cb(
    key: *const c_void,
    _val: *const c_void,
    arg: *mut c_void,
) -> bool {
    unsafe { (*key.cast::<RelFileLocator>()).db_oid == *arg.cast::<u32>() }
}

pub(crate) unsafe fn vmr_delete_db(mut db: u32) {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        let _ = unsafe {
            sift_shm_dhash_delete_if(&mut s.loc, vmr_match_db_cb, (&mut db as *mut u32).cast())
        };
    });
}

/* ---- VM Clear / Orphan / Store / CD Newest helpers ---- */

pub(crate) unsafe fn vmc_can_clear_try(
    rel: *mut c_void,
    out_st: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut flags = 0u8;
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
            )
        };
        let res = if (flags & (1 << 0)) != 0 {
            0
        } else if (flags & (1 << 5)) != 0 {
            1
        } else {
            let mut m = SiftColMetaPageData::default();
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut m, eb) })?;
            if (m.common.ro_compat_flags & SIFT_ROCOMPAT_TABLE_VM) != 0 {
                2
            } else {
                0
            }
        };
        unsafe { *out_st = res };
        Ok(())
    })
}

pub(crate) unsafe fn vmc_lock_stripe_try(
    rel: *mut c_void,
    stripe: u32,
    out_loc: *mut RelFileLocator,
    out_new: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut cloc = CRelFileLocator::default();
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                &mut cloc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        unsafe { *out_loc = to_shm_loc(cloc) };
        host_try(|eb| unsafe {
            sift_f2_pg_vm_op_try(
                rel,
                1,
                0,
                0,
                stripe,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                out_new,
                eb,
            )
        })?;
        Ok(())
    })
}

pub(crate) unsafe fn vmc_clear_one_try(
    rel: *mut c_void,
    vb: u32,
    out_xid: *mut u64,
    out_loc: *mut RelFileLocator,
    step: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if step == 0 {
            let mut cloc = CRelFileLocator::default();
            unsafe {
                sift_f2_pg_rel_info(
                    rel,
                    &mut cloc,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            unsafe { *out_loc = to_shm_loc(cloc) };
            let mut lio = CSiftF2PgIo {
                a: 1,
                ..Default::default()
            };
            lock_op(8, &mut lio)?;
            unsafe { *out_xid = lio.u0 };
        } else {
            host_try(|eb| unsafe {
                sift_f2_pg_vm_op_try(
                    rel,
                    3,
                    u64::from(vb),
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    eb,
                )
            })?;
        }
        Ok(())
    })
}

struct VmClearRangesCtx {
    rel: *mut c_void,
    vmbuf: c_int,
}

pub(crate) unsafe fn vmc_clear_ranges_begin_try(
    rel: *mut c_void,
    ctx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _ = crate::r3_tbl2_ffi::pg_leaf::vm_call_u64_b(
            rel,
            4,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
        )?;
        let ctx = Box::into_raw(Box::new(VmClearRangesCtx { rel, vmbuf: 0 }));
        unsafe { *ctx_out = ctx.cast() };
        Ok(())
    })
}

pub(crate) unsafe extern "C" fn vmc_clear_page_cb(
    arg: *mut c_void,
    base: u64,
    words: *const u64,
) -> bool {
    let c = unsafe { &mut *arg.cast::<VmClearRangesCtx>() };
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2_pg_vm_op_try(
            c.rel,
            5,
            base,
            0,
            0,
            0,
            (&mut c.vmbuf as *mut c_int).cast(),
            ptr::null_mut(),
            words.cast(),
            ptr::null(),
            ptr::null_mut(),
            &mut ok,
            &mut eb,
        )
    };
    st == SiftStatus::Ok && ok
}

pub(crate) unsafe fn vmc_clear_ranges_end(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let mut c = unsafe { Box::from_raw(arg.cast::<VmClearRangesCtx>()) };
    if c.vmbuf != 0 {
        let mut eb = SiftErrBuf::zeroed();
        let _ = unsafe {
            sift_f2_pg_vm_op_try(
                c.rel,
                6,
                0,
                0,
                0,
                0,
                (&mut c.vmbuf as *mut c_int).cast(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut eb,
            )
        };
    }
}

fn orphan_attach() -> bool {
    ORPHAN_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.raw.is_null() {
            let mut ctrl = ptr::null_mut();
            let raw = unsafe { vm_dsm_attach(1, true, &mut ctrl) };
            if raw.is_null() {
                return false;
            }
            s.raw = raw;
            s.ctrl = ctrl;
        }
        let ctrl = s.ctrl;
        unsafe { sift_shm_dhash_attach(&mut s.loc, ctrl, true, c"sift cache vm orphans".as_ptr()) }
    })
}

unsafe extern "C" fn orphan_nop_cb(_v: *mut c_void, _a: *mut c_void) {}

unsafe extern "C" fn orphan_make_cb(val: *mut c_void, created: bool, raw_shm: *mut c_void) {
    if !created {
        return;
    }
    let c = unsafe { &mut *val.cast::<COrphanCount>() };
    c.orphans = AtomicU32::new(0);
    c.swept = AtomicU32::new(0);
    let shm = unsafe { &*raw_shm.cast::<OrphanShmPrefix>() };
    c.made = shm.made.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
}

pub(crate) unsafe fn vmo_my_db() -> u32 {
    unsafe { sift_f2_pg_my_db() }
}

pub(crate) unsafe fn vmo_relid(rel: *mut c_void) -> u32 {
    let mut rid = 0u32;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            &mut rid,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    rid
}

pub(crate) unsafe fn vmo_ensure(db: u32, relid: u32, h: u64) -> bool {
    if !orphan_attach() {
        return false;
    }
    let k = OrphanKey { db, rel: relid };
    ORPHAN_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        let raw = s.raw;
        unsafe {
            sift_shm_dhash_visit(
                &mut s.loc,
                (&k as *const OrphanKey).cast(),
                h,
                Some(orphan_nop_cb),
                ptr::null_mut(),
            ) || sift_shm_dhash_insert_capped(
                &mut s.loc,
                (&k as *const OrphanKey).cast(),
                h,
                ORPHAN_SHARD_CAP,
                Some(orphan_make_cb),
                raw,
            )
        }
    })
}

pub(crate) unsafe fn vmo_visit(
    db: u32,
    relid: u32,
    h: u64,
    attached_only: bool,
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
    arg: *mut c_void,
) -> bool {
    let ok = if attached_only {
        ORPHAN_SHM.with(|cell| !cell.borrow().loc.area.is_null())
    } else {
        orphan_attach()
    };
    if !ok {
        return false;
    }
    let k = OrphanKey { db, rel: relid };
    ORPHAN_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        unsafe {
            sift_shm_dhash_visit(
                &mut s.loc,
                (&k as *const OrphanKey).cast(),
                h,
                Some(cb),
                arg,
            )
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn vm_store_try(
    rel: *mut c_void,
    en: bool,
    cnt: bool,
    av: u32,
    af: u32,
    tot: u64,
    sf: u32,
    cf: u32,
    chk: extern "C" fn(u64, u64, u32, u32, u32, u64, bool, bool, u32, u32, u64, u32, u32) -> bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        vm_store_meta_inner(rel, en, cnt, av, af, tot, sf, cf, chk)
    })
}
