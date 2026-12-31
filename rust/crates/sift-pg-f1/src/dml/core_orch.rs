//! The states of the open tables of Format 1 in this backend.
use crate::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE};
use crate::abi::src::SiftDirSnapshotC;
use crate::dml::c_prims::{dir_off, mcxt_delete, mcxt_reg_cb, rd_at, rel_off};
use crate::dml::gcache::sift_rs_f1_gcache_drop;
use crate::dml::gscan_exec::fetch_trim_rs;
use crate::dml::leaf::{
    CSiftTblLayout, CSiftTblSeg, Q_F1_GUC_VAL, SIFT_SEG_IMMUTABLE, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED,
    SIFT_TBL_OPT_BACKPRESSURE, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT, SIFT_TBL_SEG_WBUF, SIFT_TBL_VBLOCKS_SB,
};
use crate::dml::table::{
    sift_rs_f1_relcache_evict, sift_rs_f1_relcache_exit_begin, sift_rs_f1_relcache_install, sift_rs_f1_relcache_lookup,
    sift_rs_f1_relcache_oldest, sift_rs_f1_relcache_pop_delete, sift_rs_f1_relcache_pop_keep,
    sift_rs_f1_relcache_xact_begin,
};
use crate::host::{
    sift_cache_delete_context, sift_cache_register, sift_cache_tick, sift_shm_register_before_exit, sift_xact_callback,
};
use crate::store::entry::sift_dir_reload;
use crate::store::host::rel_name_string;
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::{SiftTblOptsRs, f1_opt_int_rs, f1_opts_load_rs};
use crate::table::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, pg_alloc_in, raise_pg_err, tbl_pg_val};
use crate::table::f2::leaf::{pfree, tbl_q};
use crate::table::f2::leaf_fast::table_cache;
use crate::table::f2::pg as host;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::entry::{sift_tomb_sync, sift_tomb_sync_all};
use crate::tomb::runtime::{sift_rs_f1_tomb_sync, sift_tomb_xact_end};
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f1::wbuf::write_buffer_capacity;
/// C-ABI mirror of `SiftTblRel` (`postgres/include/table/f1/ffi.h`).
///
/// Mutable scalar and pointer fields use `Cell` (and `tomb` uses `UnsafeCell`) so multiple
/// `&F1TblRel` borrows from the per-backend relcache can coexist without aliasing UB.
#[repr(C)]
pub(crate) struct F1TblRel {
    pub(crate) relid: Cell<u32>,
    pub(crate) relnumber: Cell<u32>,
    pub(crate) cxt: Cell<*mut HostMemCtx>,
    pub(crate) initialized: Cell<bool>,
    pub(crate) invalid: Cell<bool>,
    pub(crate) dir: Cell<*mut SiftDirSnapshotC>,
    pub(crate) nwbuf: Cell<c_int>,
    pub(crate) wbuf: Cell<*mut CSiftTblSeg>,
    pub(crate) wbuf_version: Cell<u32>,
    pub(crate) tomb: UnsafeCell<CSiftTombLog>,
    pub(crate) hops: Cell<*mut c_void>,
    pub(crate) hops_gen: Cell<u64>,
    pub(crate) tgt_gen: Cell<u64>,
    pub(crate) tgt_blk: Cell<u32>,
    pub(crate) tgt_room: Cell<usize>,
    pub(crate) layout: Cell<*mut CSiftTblLayout>,
    pub(crate) gcache: Cell<*mut c_void>,
    pub(crate) fresh: Cell<bool>,
    pub(crate) defrag_tombs: Cell<u64>,
    pub(crate) defrag_scans: Cell<u64>,
    pub(crate) defrag_free: Cell<i64>,
    pub(crate) defrag_at: Cell<i64>,
    pub(crate) defrag_vblock: Cell<u64>,
    pub(crate) settle_horizon: Cell<u32>,
    pub(crate) opts: Cell<*const SiftTblOptsRs>,
}
const _: () = {
    assert!(offset_of!(F1TblRel, dir) == rel_off::DIR && offset_of!(F1TblRel, tomb) == rel_off::TOMB);
    assert!(offset_of!(F1TblRel, tgt_gen) == rel_off::TGT_GEN && offset_of!(F1TblRel, layout) == rel_off::LAYOUT);
    assert!(offset_of!(F1TblRel, fresh) == rel_off::FRESH && offset_of!(F1TblRel, opts) == rel_off::OPTS);
    assert!(size_of::<SiftDirSnapshotC>() == dir_off::SEGS && size_of::<F1TblRel>() <= F1_TBL_STATE_BYTES);
};
#[inline]
pub(crate) fn is_wbuf_seg(kind: u32, flags: u32) -> bool {
    kind != u32::from(SIFT_SEG_IMMUTABLE) && (flags & SIFT_TBL_SEG_WBUF as u32) != 0
}
impl F1TblRel {
    /// # Safety
    /// `st` must point to a live `F1TblRel` belonging to the backend relcache for `'a`.
    #[inline]
    pub(crate) unsafe fn from_host<'a>(st: *const HostTableState) -> &'a Self {
        // SAFETY: caller guarantees `st` is a live `F1TblRel` for `'a`.
        unsafe { &*st.cast::<Self>() }
    }
    #[inline]
    pub(crate) fn as_host(&self) -> *mut HostTableState {
        ptr::from_ref(self).cast_mut().cast()
    }
    #[inline]
    pub(crate) fn tomb_ptr(&self) -> *mut CSiftTombLog {
        self.tomb.get()
    }
    #[inline]
    pub(crate) fn dir_slot(&self) -> *mut *mut SiftDirSnapshotC {
        self.dir.as_ptr()
    }
    #[inline]
    pub(crate) fn reload_dir(&self, rel: &HostRel) {
        // SAFETY: `rel` is open; `self.dir_slot()` and `self.cxt` belong to this live table state.
        unsafe { sift_dir_reload(rel.as_ptr(), self.dir_slot().cast(), self.cxt.get()) };
    }
    #[inline]
    fn dir_ref(&self) -> &SiftDirSnapshotC {
        // SAFETY: `self.dir` always points to a live `SiftDirSnapshotC` allocated in `self.cxt`.
        unsafe { &*self.dir.get() }
    }
    #[inline]
    pub(crate) fn dir_segs(&self) -> &[CSiftSegEntry] {
        let dir = self.dir.get();
        // SAFETY: `dir` points to a live `SiftDirSnapshotC` followed by `nsegs` `CSiftSegEntry` items.
        unsafe {
            let segs: *const CSiftSegEntry = dir.add(1).cast();
            opt_slice(segs, (*dir).nsegs.max(0) as usize)
        }
    }
    #[inline]
    pub(crate) fn dir_nsegs(&self) -> c_int {
        self.dir_ref().nsegs
    }
    #[inline]
    pub(crate) fn dir_next_vb(&self) -> u64 {
        self.dir_ref().meta[5]
    }
    #[inline]
    pub(crate) fn dir_version(&self) -> u32 {
        self.dir_ref().version
    }
    #[inline]
    pub(crate) fn dir_meta_flags(&self) -> u32 {
        // SAFETY: `self.dir` points to a live `SiftDirSnapshotC`; `meta.flags` sits at byte offset 20.
        unsafe { rd_at(self.dir.get(), 20) }
    }
    #[inline]
    pub(crate) fn dir_meta_ptr(&self) -> *mut c_void {
        self.dir.get().cast()
    }
    #[inline]
    pub(crate) fn dir_meta_reads_ptr(&self) -> *mut c_void {
        // SAFETY: `dir_off::META_READS` (624) lies inside `SiftMetaPageData` (704 bytes).
        unsafe { self.dir.get().cast::<u8>().add(dir_off::META_READS).cast() }
    }
    #[inline]
    pub(crate) fn clear_dir_nsegs(&self) {
        // SAFETY: `self.dir` points to this state's mutable `SiftDirSnapshotC`.
        unsafe { (*self.dir.get()).nsegs = 0 };
    }
    pub(crate) fn dir_segs_copy(&self) -> Vec<CSiftSegEntry> {
        self.dir_segs().to_vec()
    }
    pub(crate) fn find_open_wbuf(&self) -> Option<(usize, CSiftSegEntry)> {
        self.dir_segs()
            .iter()
            .enumerate()
            .find(|(_, s)| {
                u32::from(s.kind) == SIFT_SEG_WBUF_OPEN as u32 && is_wbuf_seg(u32::from(s.kind), u32::from(s.flags))
            })
            .map(|(i, s)| (i, *s))
    }
    pub(crate) fn has_sealed_wbuf(&self) -> bool {
        self.dir_segs().iter().any(|s| {
            u32::from(s.kind) == SIFT_SEG_WBUF_SEALED as u32 && (u32::from(s.flags) & SIFT_TBL_SEG_WBUF as u32) != 0
        })
    }
    pub(crate) fn wbufs_copy(&self) -> Vec<CSiftTblSeg> {
        // SAFETY: `self.wbuf` holds `self.nwbuf.max(0)` initialized `CSiftTblSeg` entries.
        unsafe { opt_slice(self.wbuf.get(), self.nwbuf.get().max(0) as usize).to_vec() }
    }
    /// # Safety
    /// No other code may hold a reference to this state's `wbuf` slice during the lifetime.
    #[inline]
    pub(crate) unsafe fn wbufs_mut(&self) -> &mut [CSiftTblSeg] {
        // SAFETY: `self.wbuf` holds `self.nwbuf.max(0)` entries and caller ensures exclusive access.
        unsafe { opt_slice_mut(self.wbuf.get(), self.nwbuf.get().max(0) as usize) }
    }
    pub(crate) fn replace_wbuf(&self, segs: &[CSiftTblSeg], ver: u32) -> Result<(), SiftError> {
        let new_wbuf = pg_alloc_in(self.cxt.get(), segs.len().max(1) * core::mem::size_of::<CSiftTblSeg>(), true)?
            .cast::<CSiftTblSeg>();
        if !segs.is_empty() {
            // SAFETY: `new_wbuf` was just allocated for `segs.len()` `CSiftTblSeg` entries.
            unsafe { opt_slice_mut(new_wbuf, segs.len()) }.copy_from_slice(segs);
        }
        let old = self.wbuf.replace(new_wbuf);
        self.nwbuf.set(segs.len() as c_int);
        self.wbuf_version.set(ver);
        if !old.is_null() {
            // SAFETY: `old` was allocated in `self.cxt` by `replace_wbuf`.
            unsafe { pfree(old.cast()) };
        }
        Ok(())
    }
    #[inline]
    pub(crate) fn wbuf_vcap(&self) -> u32 {
        write_buffer_capacity(f1_opt_int_rs(self.opts.get(), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT), SIFT_TBL_VBLOCKS_SB)
    }
    #[inline]
    pub(crate) fn dir_backpressure(&self) -> bool {
        let bp = f1_opt_int_rs(self.opts.get(), SIFT_TBL_OPT_BACKPRESSURE);
        if bp <= 0 {
            return false;
        }
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as i32;
        self.dir_nsegs() * 100 > max_segs * bp
    }
    #[inline]
    pub(crate) fn dir_pressure(&self) -> bool {
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as i32;
        self.dir_nsegs() * 2 >= max_segs
    }
    #[inline]
    pub(crate) fn set_target(&self, gen_id: u64, blk: u32, room: usize) {
        self.tgt_gen.set(gen_id);
        self.tgt_blk.set(blk);
        self.tgt_room.set(room);
    }
    #[inline]
    pub(crate) fn tomb_generation(&self) -> u64 {
        // SAFETY: `self.tomb` is initialized in `new_state`.
        unsafe { (*self.tomb.get()).generation }
    }
    #[inline]
    pub(crate) fn tomb_inc_written(&self) {
        // SAFETY: `self.tomb` is initialized and single-threaded per backend.
        unsafe { (*self.tomb.get()).written += 1 };
    }
    #[inline]
    pub(crate) fn tomb_has_hot(&self) -> bool {
        // SAFETY: `self.tomb` is initialized in `new_state`.
        unsafe { (*self.tomb.get()).has_hot() }
    }
    #[inline]
    pub(crate) fn tomb_sync_all_res(&self, rel: &HostRel, full: bool) -> Result<(), SiftError> {
        let tomb = self.tomb_ptr();
        // SAFETY: `rel` is open and `tomb` points to its initialized log and directory slot.
        unsafe { sift_rs_f1_tomb_sync(rel.as_ptr(), tomb, (*(*tomb).dir).cast(), full) }
    }
    #[inline]
    pub(crate) fn tomb_sync_void(&self, rel: &HostRel, all: bool) {
        let tomb = self.tomb_ptr();
        // SAFETY: `rel` is open and `tomb` is this state's initialized tombstone log.
        unsafe {
            if all {
                sift_tomb_sync_all(rel.as_ptr(), tomb.cast());
            } else {
                sift_tomb_sync(rel.as_ptr(), tomb.cast());
            }
        }
    }
}
const F1_TBL_STATE_BYTES: usize = 544;
unsafe extern "C" {
    static sift_f1_tbl_cache_kind: c_void;
}
static TBL_CACHE_REG: AtomicBool = AtomicBool::new(false);
fn drain_f1_delete_queue() {
    while let Some(p) = sift_rs_f1_relcache_pop_delete() {
        // SAFETY: `p` is an expired `F1TblRel` context popped from the delete queue.
        drop(unsafe { mcxt_delete(p.as_ptr()) });
    }
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    if ev != XACT_EVENT_COMMIT && ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PREPARE {
        return;
    }
    sift_rs_f1_relcache_xact_begin();
    drain_f1_delete_queue();
    while let Some(st) = sift_rs_f1_relcache_pop_keep() {
        // SAFETY: the cache gives out live states only.
        drop(end_transaction(unsafe { F1TblRel::from_host(st.as_ptr()) }));
    }
}
pub(crate) extern "C" fn sift_f1_tbl_cache_exit_cb(_code: c_int, _arg: usize) {
    sift_rs_f1_relcache_exit_begin();
    drain_f1_delete_queue();
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_f1_relcache_oldest()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_evict_cb(_ctx: *mut c_void) -> bool {
    let Some(cxt) = sift_rs_f1_relcache_evict() else {
        return false;
    };
    // SAFETY: `cxt` is an evictable relcache context not used in this transaction.
    unsafe { sift_cache_delete_context(cxt.as_ptr()) };
    true
}
fn end_transaction(st: &F1TblRel) -> Result<(), SiftError> {
    fetch_trim_rs(st)?;
    // SAFETY: `st` has an initialized tombstone log.
    unsafe { sift_tomb_xact_end(st.tomb_ptr().cast()) };
    Ok(())
}
fn register_callbacks() {
    if TBL_CACHE_REG.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: the callbacks and the kind live as long as the library.
    unsafe {
        sift_xact_callback(Some(sift_f1_tbl_cache_xact_cb), ptr::null_mut());
        sift_shm_register_before_exit(sift_f1_tbl_cache_exit_cb, 0);
        sift_cache_register((&raw const sift_f1_tbl_cache_kind).cast());
    }
}
fn new_state(relid: u32, relnumber: u32) -> Result<(NonNull<HostTableState>, NonNull<HostMemCtx>), SiftError> {
    let cxt = host::cache_context()?;
    let cxt_nn = NonNull::new(cxt).ok_or_else(|| SiftError::invariant("cache_context returned null"))?;
    let raw = pg_alloc_in(cxt.cast(), F1_TBL_STATE_BYTES, true)?;
    let st_nn = NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("pg_alloc_in returned null"))?;
    // SAFETY: `cxt` is a live cache context and `raw` lives in `cxt`.
    unsafe { mcxt_reg_cb(cxt_nn.as_ref(), sift_rs_f1_gcache_drop, raw.cast())? };
    let dir = pg_alloc_in(cxt.cast(), dir_off::SEGS, true)?.cast::<SiftDirSnapshotC>();
    // SAFETY: `raw` is zeroed, aligned, and at least `size_of::<F1TblRel>()` bytes in `cxt`.
    let st = unsafe { &*raw.cast::<F1TblRel>() };
    st.relid.set(relid);
    st.relnumber.set(relnumber);
    st.cxt.set(cxt);
    st.tgt_blk.set(INVALID_BLOCK_NUMBER);
    st.dir.set(dir);
    host::tomb_init(st.tomb_ptr().cast(), cxt, st.dir_slot().cast())?;
    // SAFETY: `tomb_init` just initialized `st.tomb`.
    unsafe { (*st.tomb.get()).spill = true };
    st.opts.set(f1_opts_load_rs(relid, cxt.cast())?);
    Ok((st_nn, cxt_nn))
}
pub(crate) fn tbl_rel<'r>(rel: &'r HostRel) -> Result<&'r F1TblRel, SiftError> {
    let st = tbl_rel_impl(rel)?;
    // SAFETY: `tbl_rel_impl` returns a live relcache `F1TblRel` kept alive for the current transaction.
    Ok(unsafe { F1TblRel::from_host(st.as_ptr()) })
}
pub(super) fn tbl_rel_impl(rel: &HostRel) -> Result<NonNull<HostTableState>, SiftError> {
    let rel_ptr = rel.as_ptr();
    let table = table_cache(rel_ptr)?;
    if table.is_f1 == 0 {
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            &format!(
                "sift_table \"{}\" is a table of Format {}.0, which this function does not read",
                rel_name_string(rel_ptr),
                table.id
            ),
            Some("The function reads the segments of a sift_table of Format 1."),
            Some("sift.parts, sift.space and sift.check describe a table of any format."),
        ));
    }
    register_callbacks();
    let tick = sift_cache_tick();
    let (relid, relnumber) = (table.id as u32, table.number as u32);
    if let Some(st) = sift_rs_f1_relcache_lookup(relid, relnumber, table.cached != 0, tick) {
        return Ok(st);
    }
    let (st, cxt) = new_state(relid, relnumber)?;
    sift_rs_f1_relcache_install(relid, relnumber, tick, st, cxt);
    Ok(st)
}
pub unsafe fn sift_tbl_rel(rel: *mut HostRel) -> *mut c_void {
    // SAFETY: caller passes an open relation.
    unsafe { tbl_pg_val(rel, || tbl_rel_impl(&*rel).map(|st| st.as_ptr().cast())) }
}
