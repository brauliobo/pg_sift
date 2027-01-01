use crate::common::{SyncCacheKind, sift_f2_invalidator_register, sift_f2_pg_tranche};
use crate::host::{sift_f2_pin_unhold, sift_shm_dhash_attach, sift_shm_dhash_ctrl_init, sift_shm_register_before_exit};
mod sweep;
use crate::am::vac::sift_tbl_vacuum_tid_limit;
use crate::am::vm_clear_orphan::{COrphanCount, CSiftVmOrphanSeen, sift_tbl_vm_orphan_clear, sift_tbl_vm_orphan_read};
use crate::am::vm_recycle::{
    CSiftVblkRelPool, CSiftVmClearRange, sift_tbl_vm_recycle_drain_runs, sift_tbl_vm_recycle_exit_cb,
    sift_tbl_vm_recycle_gen, sift_tbl_vm_recycle_resv_floor, sift_tbl_vm_recycle_sweep,
};
use crate::cd::dir_cov_pg::{CSiftColDeltaDirHdr, sift_cddir_page_check};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{
    INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_ROCOMPAT_TABLE_VM,
};
use crate::f2::vm::{CVmIo, CVmMetaSnap, CVmPartMeta, CVmPartSnap};
use crate::host::{
    dsm_find, dsm_try, part_tail_read_chain_inner, part_tail_read_inner, pg_mcxt_delete, read_col_delta_inner,
    read_parts_vec, sift_cache_delete_context, sift_cache_register, sift_col_delta_page_check, sift_f2_step_budget,
    sift_f2_store_cached, sift_f2d_read_next_fxid, sift_f2s3_chk_mcxt_create_try, sift_lease_vblock_cursor,
    sift_maint_step_active, sift_maint_step_bytes, sift_maint_step_spent, sift_mem_budget_bytes, sift_mem_release_os,
    sift_r3_del_manifest_find_entry_try, sift_r3_dv_refresh_desc, sift_r3_pend_del_read_chain,
    sift_r3_pin_granule_tids, sift_r3_pin_open, sift_rs_r3_cache_create_context, sift_rs_shm_tid_lease_floor,
    sift_shm_dhash_delete, sift_shm_dhash_delete_if, sift_shm_dhash_insert_capped, sift_shm_dhash_lookup_copy,
    sift_shm_dhash_mutate, sift_shm_dhash_visit, sift_shm_manifest_register_invalidator, sift_shm_tid_vm_changes,
    sift_tbl_vm_active, sift_tbl_vm_lease_evict_cb, sift_tbl_vm_lease_exit_cb, sift_tbl_vm_lease_inval_cb,
    sift_tbl_vm_lease_xact_cb, sift_ttl_rearm_rocompat, sift_xact_callback, slab_tids, store_open_impl,
};
pub use crate::leaf::dispatch::vm_store_try;
pub use crate::leaf::vm::sweep::*;
use crate::leaf::{CSiftF2PgIo, col_meta_shm, hold_pin_try, sift_f2_pg_rel_info, sys_rel_gone, tbl_extra, vm_op};
use crate::types::{
    CCacheKind, CDHashLocal, CSiftColDeltaPageData, CSiftF2PartPin, CSiftF2Store, CSiftPartTailView,
    CSiftPartitionEntry, SIFT_PARTENTRY_TAIL_BACKED, StructReadGuard, sift_f2_pg_vac_delay_point_try,
};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::{SIFT_CDLA_KNOWN, SIFT_COL_DELTA_ANCHOR_MAGIC, SIFT_COL_DELTA_ANCHOR_VER};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_shm::RelFileLocator;
use sift_table_am::vm_plan::SIFT_VM_WORDS_PER_PAGE;
use sift_table_am::vm_sweep::SIFT_VM_LOCK_SLOTS;
const SIFT_PAGE_HEADER_SIZE: usize = 24;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
const ORPHAN_SHARD_CAP: u32 = 1024;
use crate::cd::api_io::CSiftColDeltaDiskReader as CdDiskReader;
use crate::leaf::cd_exec::sift_col_delta_disk_reader;
use crate::leaf::dml::sift_tbl_f2_tid_reset;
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
    cx: *mut sift_abi::HostMemCtx,
}
struct DhashState {
    raw: *mut u8,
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
sift_pg_base::pg_backend_local! {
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
    RelFileLocator { spc_oid: a.spc_oid, db_oid: a.db_oid, rel_number: a.rel_number }
}
/* ---- VM Lease host helpers ---- */
pub fn vml_is_active(rel: &HostRel) -> bool {
    let flags = crate::leaf::rel_flags(rel);
    (flags & (1 << 5)) != 0 && (flags & ((1 << 0) | (1 << 1))) == 0
}
pub fn vml_is_temp_or_recovery(rel: &HostRel) -> bool {
    let flags = crate::leaf::rel_flags(rel);
    (flags & ((1 << 0) | (1 << 1))) != 0
}
pub unsafe fn vml_rel_info(rel: &HostRel, loc: *mut RelFileLocator, rid: *mut u32, hash: *mut u32) {
    unsafe {
        let mut cloc = CRelFileLocator::default();
        sift_f2_pg_rel_info(rel.as_ptr(), &mut cloc, rid, hash, ptr::null_mut());
        if !loc.is_null() {
            *loc = to_shm_loc(cloc);
        }
    }
}
pub unsafe fn vml_store_next_vblock(store: &crate::types::CSiftF2Store) -> u64 {
    unsafe { (*tbl_extra(store)).pool.next_vblock }
}
pub unsafe fn vml_store_clear_pool(store: &crate::types::CSiftF2Store) {
    let p = unsafe { &mut (*tbl_extra(store)).pool };
    p.next_vblock = 0;
    p.end_vblock = 0;
    p.next_off = 1;
    p.refill_vblocks = 0;
}
pub unsafe fn vml_reset_run(relid: u32, loc: *const RelFileLocator) {
    unsafe {
        let s = sift_f2_store_cached(relid);
        if !s.is_null() && rel_loc_eq((*s).locator, *loc) {
            sift_tbl_f2_tid_reset(s.cast());
        }
    }
}
pub unsafe fn vml_run_left(relid: u32, loc: *const RelFileLocator) -> bool {
    unsafe {
        let s = sift_f2_store_cached(relid);
        if s.is_null() || !rel_loc_eq((*s).locator, *loc) {
            return false;
        }
        let p = &(*tbl_extra(&*s)).pool;
        p.next_vblock < p.end_vblock
    }
}
pub fn vml_inval_hits(relhash: u32, hv: u32) -> bool {
    hv == 0 || hv == relhash
}
pub unsafe fn vml_cx_drop() {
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
static VML_CACHE_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_vm_leases".as_ptr(),
    oldest: Some(vml_oldest_tramp),
    evict_one: Some(vml_evict_one_tramp),
    evict_all: Some(vml_evict_tramp),
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});
pub unsafe fn vml_ensure_hooks_try() -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut st = VML_STATE.get();
        if !st.reg {
            sift_shm_register_before_exit(vml_exit_tramp, 0);
            sift_xact_callback(Some(vml_xact_tramp), ptr::null_mut());
            sift_f2_invalidator_register(sift_tbl_vm_lease_inval_cb);
            sift_cache_register(&VML_CACHE_KIND.0);
            st.reg = true;
            VML_STATE.set(st);
        }
        if st.cx.is_null() {
            let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_rs_r3_cache_create_context(c"sift cache vm leases".as_ptr(), output, eb)
            })?;
            st.cx = cx;
            VML_STATE.set(st);
        }
        Ok(())
    }
}
pub unsafe fn vml_rel_gone_try(relid: u32, rnum: u32, out_gone: *mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out_gone = sys_rel_gone(relid, rnum)?;
            Ok(())
        })
    }
}
pub unsafe fn vml_meta_counts_try(
    rel: &HostRel,
    act: &mut bool,
    tot: &mut u64,
    vis: &mut u32,
    frz: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let flags = crate::leaf::rel_flags(rel);
    let active = (flags & (1 << 5)) != 0;
    *act = active;
    if active {
        (*tot, *vis, *frz) = col_meta_shm(rel)?;
    }
    Ok(())
}
/* ---- VM Recycle SHM helpers ---- */
pub unsafe fn vmr_rel_loc_temp(rel: &HostRel, loc: &mut RelFileLocator) -> bool {
    let (mut cloc, mut flags) = (CRelFileLocator::default(), 0u8);
    unsafe { sift_f2_pg_rel_info(rel.as_ptr(), &mut cloc, ptr::null_mut(), ptr::null_mut(), &mut flags) };
    *loc = to_shm_loc(cloc);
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
    unsafe {
        sift_pg_base::guard::opt_slice_mut(ptr.cast::<u8>(), size_of::<F2VmRecycleShm>()).fill(0);
        let s = &mut *ptr.cast::<F2VmRecycleShm>();
        s.tranche = sift_f2_pg_tranche(-1, c"SiftVblkRecycle".as_ptr());
        sift_shm_dhash_ctrl_init(s.pools.as_mut_ptr().cast(), s.tranche, 12, size_of::<CSiftVblkRelPool>() as u32);
    }
}
unsafe extern "C" fn vm_orphan_shm_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(ptr.cast::<u8>(), size_of::<F2VmOrphanShm>()).fill(0);
        let s = &mut *ptr.cast::<F2VmOrphanShm>();
        s.tranche = sift_f2_pg_tranche(-1, c"SiftVmOrphans".as_ptr());
        sift_shm_dhash_ctrl_init(s.counts.as_mut_ptr().cast(), s.tranche, 8, 16);
    }
}
unsafe fn vm_dsm_attach(which: c_int, create: bool, ctrl_out: &mut *mut c_void) -> *mut c_void {
    let raw;
    if which == 0 {
        let (name, size) = (c"sift_vblk_recycle_2", size_of::<F2VmRecycleShm>());
        raw = if create {
            unsafe { dsm_try(name, size, vm_recycle_shm_init) }.unwrap_or(ptr::null_mut())
        } else {
            dsm_find(name).ok().flatten().map_or(ptr::null_mut(), |(at, _)| at)
        };
        if !raw.is_null() {
            unsafe {
                let s = &mut *raw.cast::<F2VmRecycleShm>();
                let _ = sift_f2_pg_tranche(s.tranche, c"SiftVblkRecycle".as_ptr());
                *ctrl_out = s.pools.as_mut_ptr().cast();
            }
        }
    } else {
        let (name, size) = (c"sift_vm_orphans", size_of::<F2VmOrphanShm>());
        raw = unsafe { dsm_try(name, size, vm_orphan_shm_init) }.unwrap_or(ptr::null_mut());
        if !raw.is_null() {
            unsafe {
                let s = &mut *raw.cast::<F2VmOrphanShm>();
                let _ = sift_f2_pg_tranche(s.tranche, c"SiftVmOrphans".as_ptr());
                *ctrl_out = s.counts.as_mut_ptr().cast();
            }
        }
    }
    raw
}
pub unsafe fn vmr_attach(create: bool) -> bool {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.ctrl.is_null() && (create || !s.tried) {
            if create {
                s.tried = true;
            }
            let mut ctrl = ptr::null_mut();
            let raw = unsafe { vm_dsm_attach(0, create, &mut ctrl) };
            if !raw.is_null() {
                s.raw = raw.cast();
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
                ptr::from_mut(&mut s.loc).cast(),
                ctrl.cast(),
                create,
                c"sift cache vblock recycle".as_ptr(),
            )
        }
    })
}
extern "C" fn vmr_exit_tramp(_c: c_int, _a: usize) {
    sift_tbl_vm_recycle_exit_cb();
}
pub unsafe fn vmr_register_exit() {
    RECYCLE_SHM.with(|cell| {
        let mut s = cell.borrow_mut();
        if !s.exit_hooked {
            unsafe { sift_shm_register_before_exit(vmr_exit_tramp, 0) };
            s.exit_hooked = true;
        }
    });
}
pub fn vmr_register_invalidators(dr: unsafe extern "C" fn(*const RelFileLocator), dd: extern "C" fn(u32)) {
    sift_shm_manifest_register_invalidator(Some(dr), Some(dd));
}
pub unsafe fn vmr_mutate(
    loc: *const RelFileLocator,
    h: u64,
    create: bool,
    cb: unsafe extern "C" fn(*mut c_void, bool, *mut c_void),
    arg: *mut c_void,
) -> bool {
    RECYCLE_SHM.with(|cell| {
        let s = cell.borrow_mut();
        unsafe {
            let mutate = &mut |value: &[Cell<u8>], created| cb(value.as_ptr().cast_mut().cast(), created, arg);
            sift_shm_dhash_mutate(
                &s.loc,
                sift_pg_base::guard::opt_slice(loc.cast(), size_of::<RelFileLocator>()),
                h,
                create,
                mutate,
            )
        }
    })
}
pub unsafe fn vmr_lookup_copy(loc: *const RelFileLocator, h: u64, snap: *mut CSiftVblkRelPool) -> bool {
    RECYCLE_SHM.with(|cell| {
        let s = cell.borrow_mut();
        unsafe {
            let out = sift_pg_base::guard::opt_slice_mut(snap.cast::<u8>(), size_of::<CSiftVblkRelPool>());
            sift_shm_dhash_lookup_copy(
                &s.loc,
                sift_pg_base::guard::opt_slice(loc.cast(), size_of::<RelFileLocator>()),
                h,
                out,
            )
        }
    })
}
pub unsafe fn vmr_delete(loc: *const RelFileLocator, h: u64) {
    RECYCLE_SHM.with(|cell| {
        let s = cell.borrow_mut();
        let _ = unsafe {
            sift_shm_dhash_delete(&s.loc, sift_pg_base::guard::opt_slice(loc.cast(), size_of::<RelFileLocator>()), h)
        };
    });
}
pub unsafe fn vmr_delete_db(db: u32) {
    RECYCLE_SHM.with(|cell| {
        let s = cell.borrow_mut();
        // SAFETY: every key of this table is a locator.
        let of_db = &mut |key: &[u8]| unsafe { key.as_ptr().cast::<RelFileLocator>().read_unaligned() }.db_oid == db;
        let _ = unsafe { sift_shm_dhash_delete_if(&s.loc, of_db) };
    });
}
/* ---- VM Clear / Orphan / Store / CD Newest helpers ---- */
pub fn vmc_can_clear_try(rel: &HostRel, out_st: &mut c_int) -> Result<(), sift_host::SiftError> {
    let flags = crate::leaf::rel_flags(rel);
    let res = if (flags & (1 << 0)) != 0 {
        0
    } else if (flags & (1 << 5)) != 0 {
        1
    } else {
        let m = crate::leaf::read_col_meta(rel)?;
        if (m.common.ro_compat_flags & SIFT_ROCOMPAT_TABLE_VM) != 0 { 2 } else { 0 }
    };
    *out_st = res;
    Ok(())
}
pub unsafe fn vmc_lock_stripe_try(
    rel: &HostRel,
    stripe: u32,
    out_loc: &mut RelFileLocator,
    out_new: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let cloc = crate::leaf::file_locator(rel);
    *out_loc = to_shm_loc(cloc);
    let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 1, b: stripe, ..Default::default() };
    vm_op(&mut io)?;
    *out_new = io.b0;
    Ok(())
}
pub unsafe fn vmc_clear_one_try(
    rel: &HostRel,
    vb: u32,
    out_xid: &mut u64,
    out_loc: &mut RelFileLocator,
    step: c_int,
) -> Result<(), sift_host::SiftError> {
    if step == 0 {
        let cloc = crate::leaf::file_locator(rel);
        *out_loc = to_shm_loc(cloc);
        *out_xid = crate::leaf::lock_top_xid()?;
    } else {
        vm_op(&mut CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 3, u0: u64::from(vb), ..Default::default() })?;
    }
    Ok(())
}
/// Clears ranges of the visibility map and keeps the page of the map that it changed last pinned.
pub(crate) struct VmClear<'a> {
    rel: &'a HostRel,
    vmbuf: c_int,
}
impl<'a> VmClear<'a> {
    pub(crate) fn begin(rel: &'a HostRel) -> Result<Self, SiftError> {
        vm_op(&mut CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 4, ..Default::default() })?;
        Ok(Self { rel, vmbuf: 0 })
    }
    /// Clears the bits of the page that holds block `base`. False when the map ends before that page.
    pub(crate) fn page(&mut self, base: u64, words: &[u64; SIFT_VM_WORDS_PER_PAGE]) -> Result<bool, SiftError> {
        let mut io = CSiftF2PgIo {
            p0: self.rel.as_ptr().cast(),
            p1: (&raw mut self.vmbuf).cast(),
            cp0: words.as_ptr().cast(),
            u0: base,
            a: 5,
            ..Default::default()
        };
        vm_op(&mut io)?;
        Ok(io.b0)
    }
}
impl Drop for VmClear<'_> {
    fn drop(&mut self) {
        let vmbuf = (&raw mut self.vmbuf).cast();
        let _ = vm_op(&mut CSiftF2PgIo { p0: self.rel.as_ptr().cast(), p1: vmbuf, a: 6, ..Default::default() });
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
            s.raw = raw.cast();
            s.ctrl = ctrl;
        }
        let ctrl = s.ctrl;
        unsafe {
            sift_shm_dhash_attach(
                ptr::from_mut(&mut s.loc).cast(),
                ctrl.cast(),
                true,
                c"sift cache vm orphans".as_ptr(),
            )
        }
    })
}
unsafe fn orphan_make_cb(val: *mut c_void, created: bool, raw_shm: *mut c_void) {
    unsafe {
        if !created {
            return;
        }
        let c = &mut *val.cast::<COrphanCount>();
        c.orphans = AtomicU32::new(0);
        c.swept = AtomicU32::new(0);
        let shm = &*raw_shm.cast::<OrphanShmPrefix>();
        c.made = shm.made.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    }
}
pub fn vmo_my_db() -> u32 {
    // SAFETY: a backend sets its database once, before it runs a statement.
    unsafe { sift_pg_base::pg::externs::MyDatabaseId }
}
pub fn vmo_relid(rel: &HostRel) -> u32 {
    let rid = crate::leaf::rel_id(rel);
    rid
}
pub unsafe fn vmo_ensure(db: u32, relid: u32, h: u64) -> bool {
    if !orphan_attach() {
        return false;
    }
    let k = OrphanKey { db, rel: relid };
    ORPHAN_SHM.with(|cell| {
        let s = cell.borrow_mut();
        let raw = s.raw;
        unsafe {
            let make = &mut |value: &[Cell<u8>], created| {
                orphan_make_cb(value.as_ptr().cast_mut().cast(), created, raw.cast())
            };
            // SAFETY: the key is two integers without padding.
            let key = sift_pg_base::guard::opt_slice((&raw const k).cast(), size_of::<OrphanKey>());
            sift_shm_dhash_visit(&s.loc, key, h, &mut |_| ())
                || sift_shm_dhash_insert_capped(&s.loc, key, h, ORPHAN_SHARD_CAP, make)
        }
    })
}
pub unsafe fn vmo_visit(
    db: u32,
    relid: u32,
    h: u64,
    attached_only: bool,
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
    arg: *mut c_void,
) -> bool {
    let ok = if attached_only { ORPHAN_SHM.with(|cell| !cell.borrow().loc.area.is_null()) } else { orphan_attach() };
    if !ok {
        return false;
    }
    let k = OrphanKey { db, rel: relid };
    ORPHAN_SHM.with(|cell| {
        let s = cell.borrow_mut();
        unsafe {
            let visit = &mut |value: &[Cell<u8>]| cb(value.as_ptr().cast_mut().cast(), arg);
            let key = sift_pg_base::guard::opt_slice((&raw const k).cast(), size_of::<OrphanKey>());
            sift_shm_dhash_visit(&s.loc, key, h, visit)
        }
    })
}
