//! The states of the open tables of Format 1 in this backend.
use crate::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE};
use crate::abi::src::SiftDirSnapshotC;
use crate::dml::c_prims::{dir_off, rd_at, rel_off, sift_host_mcxt_register_cb};
use crate::dml::gcache::sift_rs_f1_gcache_drop;
use crate::dml::gscan_exec::fetch_trim_rs;
use crate::dml::leaf::{
    CSiftTblSeg, SIFT_SEG_IMMUTABLE, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SIFT_TBL_OPT_BACKPRESSURE,
    SIFT_TBL_OPT_WRITE_BUFFER_LIMIT, SIFT_TBL_SEG_WBUF, SIFT_TBL_VBLOCKS_SB,
};
use crate::dml::table::{
    relcache_drain_deleted, relcache_drain_kept, relcache_evict, relcache_exit_begin, relcache_install,
    relcache_lookup, relcache_oldest, relcache_xact_begin,
};
use crate::host::{sift_cache_register, sift_cache_tick, sift_shm_register_before_exit, sift_xact_callback};
use crate::store::entry::sift_dir_reload;
use crate::store::host::rel_name_string;
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::{SiftTblOptsRs, f1_opt_int_rs, f1_opts_load_rs};
use crate::table::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, pg_alloc_in, raise_pg_err};
use crate::table::f2::leaf::pfree;
use crate::table::f2::leaf_fast::table_cache;
use crate::table::f2::pg as host;
use crate::tomb::abi::CSiftTombLog;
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
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_table_f1::wbuf::write_buffer_capacity;
/// C-ABI mirror of `SiftTblRel` (`postgres/include/table/f1/ffi.h`).
///
/// Mutable scalar and pointer fields use `Cell` (and `tomb` uses `UnsafeCell`) so multiple
/// `&F1TblRel` borrows from the per-backend relcache can coexist without aliasing UB.
#[repr(C)]
pub(crate) struct F1TblRel {
    pub(crate) relid: Cell<u32>,
    pub(crate) relnumber: Cell<u32>,
    cxt: NonNull<HostMemCtx>,
    pub(crate) initialized: Cell<bool>,
    pub(crate) invalid: Cell<bool>,
    dir: Cell<NonNull<SiftDirSnapshotC>>,
    nwbuf: Cell<c_int>,
    wbuf: Cell<Option<NonNull<CSiftTblSeg>>>,
    pub(crate) wbuf_version: Cell<u32>,
    pub(crate) tomb: UnsafeCell<CSiftTombLog>,
    hops: Cell<Option<NonNull<c_void>>>,
    pub(crate) hops_gen: Cell<u64>,
    pub(crate) tgt_gen: Cell<u64>,
    pub(crate) tgt_blk: Cell<u32>,
    pub(crate) tgt_room: Cell<usize>,
    layout: Cell<Option<NonNull<super::seg_layout::TableLayout>>>,
    gcache: Cell<Option<NonNull<c_void>>>,
    pub(crate) fresh: Cell<bool>,
    pub(crate) defrag_tombs: Cell<u64>,
    pub(crate) defrag_scans: Cell<u64>,
    pub(crate) defrag_free: Cell<i64>,
    pub(crate) defrag_at: Cell<i64>,
    pub(crate) defrag_vblock: Cell<u64>,
    pub(crate) settle_horizon: Cell<u32>,
    opts: NonNull<SiftTblOptsRs>,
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
    pub(crate) fn from_host(st: &HostTableState) -> &Self {
        // SAFETY: caller guarantees `st` is a live `F1TblRel`.
        unsafe { &*st.as_ptr().cast::<Self>() }
    }
    #[inline]
    pub(crate) fn options(&self) -> &SiftTblOptsRs {
        // SAFETY: new_state loads these once before publishing the state.
        unsafe { self.opts.as_ref() }
    }
    pub(crate) fn context(&self) -> &HostMemCtx {
        // SAFETY: this context owns the state and all its cached layouts.
        unsafe { self.cxt.as_ref() }
    }
    pub(crate) fn has_wbuf_storage(&self) -> bool {
        self.wbuf.get().is_some()
    }
    pub(crate) fn cached_layout(
        &self,
        rel: &HostRel,
        from: &HostRel,
    ) -> Result<&super::seg_layout::TableLayout, SiftError> {
        // SAFETY: the cached layout is initialized once in this state's context.
        if let Some(layout) = self.layout.get() {
            return Ok(unsafe { layout.as_ref() });
        }
        let paths = super::seg_layout::declared_paths_rs(from, 0, None)?;
        let layout = super::seg_layout::layout_build_rs(rel, self.context(), paths.as_deref())?;
        self.layout.set(Some(NonNull::from(layout)));
        Ok(layout)
    }
    pub(crate) fn as_host(&self) -> &HostTableState {
        unsafe { &*ptr::from_ref(self).cast() }
    }
    #[inline]
    pub(crate) fn reload_dir(&self, rel: &HostRel) {
        // SAFETY: `rel` is open; `self.dir.as_ptr()` and `self.cxt` belong to this live table state.
        unsafe { sift_dir_reload(rel, &mut *self.dir.as_ptr().cast(), self.context()) };
    }
    #[inline]
    fn dir_ref(&self) -> &SiftDirSnapshotC {
        // SAFETY: `self.dir` always points to a live `SiftDirSnapshotC` allocated in `self.cxt`.
        unsafe { self.dir.get().as_ref() }
    }
    #[inline]
    fn dir_segs(&self) -> &[CSiftSegEntry] {
        let dir = self.dir_ref();
        // SAFETY: the cache allocation includes every segment following the header.
        unsafe {
            let segs = dir.segs();
            opt_slice(segs.as_ptr().cast(), segs.len())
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
        unsafe { rd_at(self.dir.get().as_ptr(), 20) }
    }
    #[inline]
    pub(crate) fn directory(&self) -> sift_pg_base::pg::borrow::PgRef<'_, SiftDirSnapshotC> {
        // SAFETY: the table state holds a NonNull directory and owns its allocation.
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(self.dir.get().as_ptr()).unwrap_unchecked() }
    }
    #[inline]
    pub(crate) fn clear_directory(&self) {
        self.nwbuf.set(0);
        // SAFETY: `self.dir` points to this state's mutable `SiftDirSnapshotC`.
        unsafe { (*self.dir.get().as_ptr()).nsegs = 0 };
    }
    fn directory_header(&self) -> SiftDirSnapshotC {
        SiftDirSnapshotC { chain: ptr::null_mut(), nchain: 0, ..*self.dir_ref() }
    }
    pub(super) fn parallel_directory(&self) -> (SiftDirSnapshotC, Vec<CSiftSegEntry>, u64) {
        (self.directory_header(), self.dir_segs_copy(), self.dir_next_vb())
    }
    pub(super) fn point_directory<'a>(&self, cx: &'a HostMemCtx, sb: u32) -> Result<&'a SiftDirSnapshotC, SiftError> {
        let entries = self.dir_segs().iter().filter(|s| s.kind == SIFT_SEG_IMMUTABLE && s.sb_lo <= sb && sb <= s.sb_hi);
        let n = entries.clone().count();
        let size = dir_off::SEGS + n * size_of::<CSiftSegEntry>();
        let out = pg_alloc_in(cx.as_ptr(), size, true)?.cast::<SiftDirSnapshotC>();
        // SAFETY: the new context allocation holds the header and exactly the selected entries.
        unsafe {
            out.write(SiftDirSnapshotC { nsegs: n as c_int, ..self.directory_header() });
            // Both the allocation and the header size are multiples of the entry alignment.
            let start: *mut CSiftSegEntry = out.add(1).cast();
            let dst = opt_slice_mut(start, n);
            for (slot, entry) in dst.iter_mut().zip(entries) {
                *slot = *entry;
            }
            Ok(&*out)
        }
    }
    pub(super) fn merge_candidates(&self) -> &[crate::bm25::SiftSegEntry] {
        unsafe { crate::store::ops::column_entries(&*self.directory().as_ptr().cast()) }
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
        self.wbufs().to_vec()
    }
    fn wbufs(&self) -> &[CSiftTblSeg] {
        let Some(buf) = self.wbuf.get() else { return &[] };
        // SAFETY: replace_wbuf publishes the initialized length with the allocation.
        unsafe { opt_slice(buf.as_ptr(), self.nwbuf.get() as usize) }
    }
    pub(super) fn wbuf_page(
        &self,
        pages: &sift_pg_base::pg::pages::PgPages<'_>,
        vb: u64,
    ) -> Result<Option<(u32, u64)>, SiftError> {
        let Some((i, seg)) = self.wbufs().iter().enumerate().find(|(_, seg)| seg.holds(vb)) else { return Ok(None) };
        let idx = (vb - seg.vbase) as u32;
        if idx < seg.npages {
            return Ok(Some((seg.page[idx as usize], seg.gen_id)));
        }
        let mut fresh = *seg;
        let block = super::core::wbuf_page_rs(pages, &mut fresh, idx)?;
        if self.wbufs().get(i).is_some_and(|old| old.gen_id == fresh.gen_id && old.hdr == fresh.hdr) {
            if let Some(buf) = self.wbuf.get() {
                // SAFETY: the directory still has the same entry. No slice is held across this write.
                unsafe { buf.as_ptr().add(i).write(fresh) };
            }
        }
        Ok(Some((block, fresh.gen_id)))
    }
    pub(super) fn scan_buffers(&self, rel: &HostRel) -> Result<Vec<super::leaf::CSiftTblScanSeg>, SiftError> {
        let mut segments: Vec<_> = self
            .wbufs()
            .iter()
            .map(|w| super::leaf::CSiftTblScanSeg {
                generation: w.gen_id,
                hdr: w.hdr,
                vbase: w.vbase,
                vcap: w.vcap as u16,
                npages: 0,
            })
            .collect();
        let pages = crate::store::pages::f1_pages(rel);
        for seg in segments.iter_mut().rev() {
            seg.npages = super::core::buffer_pages(&pages, seg.hdr, seg.generation)? as u16;
        }
        Ok(segments)
    }
    pub(crate) fn replace_wbuf(&self, segs: &[CSiftTblSeg], ver: u32) -> Result<(), SiftError> {
        unsafe {
            let count = c_int::try_from(segs.len()).map_err(|_| SiftError::invariant("too many write buffers"))?;
            // SAFETY: this context owns the buffer until replacement or relcache retirement.
            let cx = McxtRef::from_raw(self.context().as_ptr());
            let copy = cx.alloc_slice(segs)?;
            let old = self.wbuf.replace(Some(NonNull::from(copy).cast()));
            self.nwbuf.set(count);
            self.wbuf_version.set(ver);
            if let Some(old) = old {
                // SAFETY: no borrow survives replacement and the old chunk belongs to this state.
                pfree(old.as_ptr().cast());
            }
            Ok(())
        }
    }
    #[inline]
    pub(crate) fn wbuf_vcap(&self) -> u32 {
        write_buffer_capacity(f1_opt_int_rs(self.options(), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT), SIFT_TBL_VBLOCKS_SB)
    }
    #[inline]
    pub(crate) fn dir_backpressure(&self) -> bool {
        let bp = f1_opt_int_rs(self.options(), SIFT_TBL_OPT_BACKPRESSURE);
        if bp <= 0 {
            return false;
        }
        let max_segs = crate::table::f2::leaf_fast::max_segments();
        self.dir_nsegs() * 100 > max_segs * bp
    }
    #[inline]
    pub(crate) fn dir_pressure(&self) -> bool {
        let max_segs = crate::table::f2::leaf_fast::max_segments();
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
        unsafe { (*self.tomb.get()).record_write() };
    }
    #[inline]
    pub(crate) fn tomb_has_hot(&self) -> bool {
        // SAFETY: `self.tomb` is initialized in `new_state`.
        unsafe { (*self.tomb.get()).has_hot() }
    }
    #[inline]
    pub(crate) fn tomb_sync_all_res(&self, rel: &HostRel, full: bool) -> Result<(), SiftError> {
        let tomb = self.tomb.get();
        // SAFETY: `rel` is open and `tomb` points to its initialized log and directory slot.
        unsafe {
            sift_rs_f1_tomb_sync(
                rel,
                &mut *tomb,
                self.directory().as_ptr().cast::<crate::store::ops::CSiftDirSnapshot>().as_ref(),
                full,
            )
        }
    }
    pub(super) fn sync_view(&self, rel: &HostRel, dir: &SiftDirSnapshotC) -> Result<(), SiftError> {
        // SAFETY: the open relation owns the log, the scan owns the directory image.
        unsafe { sift_rs_f1_tomb_sync(rel, &mut *self.tomb.get(), Some(&*ptr::from_ref(dir).cast()), false) }
    }
}
const F1_TBL_STATE_BYTES: usize = 544;
unsafe extern "C" fn f1_tbl_cache_oldest_raw(p: *mut c_void) -> u64 {
    sift_f1_tbl_cache_oldest_cb(core::ptr::NonNull::new(p))
}
unsafe extern "C" fn f1_tbl_cache_evict_raw(p: *mut c_void) -> bool {
    sift_f1_tbl_cache_evict_cb(core::ptr::NonNull::new(p))
}
static F1_TBL_CACHE_KIND: sift_pg_base::abi::shared_types::SyncCacheKind =
    sift_pg_base::abi::shared_types::SyncCacheKind(sift_pg_base::abi::shared_types::CCacheKind {
        name: c"table_f1_store".as_ptr(),
        oldest: Some(f1_tbl_cache_oldest_raw),
        evict_one: Some(f1_tbl_cache_evict_raw),
        evict_all: None,
        counts: core::ptr::null_mut(),
        bytes: None,
        ctx: core::ptr::null_mut(),
    });
static TBL_CACHE_REG: AtomicBool = AtomicBool::new(false);
pub(crate) extern "C" fn sift_f1_tbl_cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    if ev != XACT_EVENT_COMMIT && ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PREPARE {
        return;
    }
    relcache_xact_begin();
    relcache_drain_deleted();
    relcache_drain_kept(|st| drop(end_transaction(st)));
}
pub(crate) extern "C" fn sift_f1_tbl_cache_exit_cb(_code: c_int, _arg: usize) {
    relcache_exit_begin();
    relcache_drain_deleted();
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_oldest_cb(_ctx: Option<core::ptr::NonNull<c_void>>) -> u64 {
    relcache_oldest()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_evict_cb(_ctx: Option<core::ptr::NonNull<c_void>>) -> bool {
    relcache_evict()
}
fn end_transaction(st: &F1TblRel) -> Result<(), SiftError> {
    fetch_trim_rs(st)?;
    // SAFETY: `st` has an initialized tombstone log.
    unsafe { sift_tomb_xact_end(&mut *st.tomb.get()) };
    Ok(())
}
fn register_callbacks() {
    if TBL_CACHE_REG.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: the callbacks and the kind live as long as the library.
    unsafe {
        sift_xact_callback(Some(sift_f1_tbl_cache_xact_cb));
        sift_shm_register_before_exit(sift_f1_tbl_cache_exit_cb, 0);
        sift_cache_register(&F1_TBL_CACHE_KIND.0);
    }
}
fn new_state(_rel: &HostRel, relid: u32, relnumber: u32, tick: u64) -> Result<&F1TblRel, SiftError> {
    unsafe {
        let cxt = host::cache_context()?;
        // SAFETY: `cxt` is a newly allocated cache memory context owned by the backend relcache.
        let cxt_ref = cxt.as_ref().ok_or_else(|| SiftError::invariant("cache_context returned null"))?;
        let raw = pg_alloc_in(cxt.cast(), F1_TBL_STATE_BYTES, true)?;
        // SAFETY: `cxt` is a live cache context and `raw` lives in `cxt`.
        sift_pg_base::host_result!(sift_host_mcxt_register_cb(cxt_ref.as_ptr(), sift_rs_f1_gcache_drop, raw.cast()))?;
        let dir = pg_alloc_in(cxt.cast(), dir_off::SEGS, true)?.cast::<SiftDirSnapshotC>();
        let dir = NonNull::new(dir).ok_or_else(|| SiftError::invariant("missing initial directory"))?;
        let opts = NonNull::from(f1_opts_load_rs(relid, cxt_ref)?);
        let state = raw.cast::<F1TblRel>();
        // SAFETY: initialize the non-null fields before borrowing the zeroed relcache allocation.
        let st = {
            (&raw mut (*state).cxt).write(NonNull::from(cxt_ref));
            (&raw mut (*state).dir).write(Cell::new(dir));
            (&raw mut (*state).opts).write(opts);
            &*state
        };
        st.relid.set(relid);
        st.relnumber.set(relnumber);
        st.tgt_blk.set(INVALID_BLOCK_NUMBER);
        host::tomb_init(st.tomb.get().cast(), cxt, st.dir.as_ptr().cast())?;
        // SAFETY: `tomb_init` just initialized `st.tomb`.
        (*st.tomb.get()).enable_spill();
        relcache_install(relid, relnumber, tick, st, cxt_ref);
        Ok(st)
    }
}
pub(crate) fn tbl_rel<'r>(rel: &'r HostRel) -> Result<&'r F1TblRel, SiftError> {
    let table = table_cache(rel)?;
    if table.is_f1 == 0 {
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            &format!(
                "sift_table \"{}\" is a table of Format {}.0, which this function does not read",
                rel_name_string(rel),
                table.id
            ),
            Some("The function reads the segments of a sift_table of Format 1."),
            Some("sift.parts, sift.space and sift.check describe a table of any format."),
        ));
    }
    register_callbacks();
    let tick = sift_cache_tick();
    let (relid, relnumber) = (table.id as u32, table.number as u32);
    if let Some(st) = relcache_lookup(rel, relid, relnumber, table.cached != 0, tick) {
        return Ok(st);
    }
    new_state(rel, relid, relnumber, tick)
}
