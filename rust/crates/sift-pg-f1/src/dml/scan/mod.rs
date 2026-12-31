#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
pub mod idx;
#[cfg(feature = "host-pg")]
pub mod io;
#[cfg(feature = "host-pg")]
pub mod orch;
#[cfg(feature = "host-pg")]
pub mod reader;
#[cfg(feature = "host-pg")]
use crate::abi::src::SiftDirSnapshotC;
#[cfg(feature = "host-pg")]
use crate::dml::c_prims::dir_off;
#[cfg(feature = "host-pg")]
use crate::dml::core_orch::F1TblRel;
#[cfg(feature = "host-pg")]
use crate::dml::gscan_exec::GscanState;
#[cfg(feature = "host-pg")]
use crate::dml::leaf::{CSiftTblRec, CSiftTblScanSeg, CSiftTblSeg, Q_F1_TUP_FIELDS, SIFT_TBL_MAX_OFF};
pub use crate::dml::mvcc::CSiftTblRowVer;
#[cfg(feature = "host-pg")]
use crate::dml::open_table::{F1Table, in_context};
#[cfg(feature = "host-pg")]
use crate::dml::scan::reader::CSiftTblCursor;
#[cfg(feature = "host-pg")]
use core::ffi::{c_int, c_void};
#[cfg(feature = "host-pg")]
use core::mem::{offset_of, size_of};
#[cfg(feature = "host-pg")]
use core::ptr::{self, NonNull};
#[cfg(feature = "host-pg")]
use core::sync::atomic::AtomicU64;
#[cfg(feature = "host-pg")]
use sift_abi::bytes::PageBytes;
pub use sift_abi::ffi::CItemPointerData;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap, HostTableState};
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::pages::PgPages;
#[cfg(feature = "host-pg")]
use sift_table_f1::scan_engine::{F1RowVerMeta, F1ScanEngine, key_from_tid};
#[cfg(feature = "host-pg")]
const AN_MASK_WORDS: usize = (SIFT_TBL_MAX_OFF as usize).div_ceil(64);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblBlockRow {
    pub tid: CItemPointerData,
    pub _pad: u16,
    pub token: u32,
    pub pos: u32,
    pub xmin: u32,
    pub cmin: u32,
}
const _: () = assert!(core::mem::size_of::<CSiftTblBlockRow>() == 24);
#[cfg(feature = "host-pg")]
pub(super) type PgTuplePtr = NonNull<sift_pg_sys::pg::HeapTupleData>;
#[cfg(feature = "host-pg")]
pub(super) type PgScanEngine = F1ScanEngine<PgTuplePtr>;
#[cfg(feature = "host-pg")]
#[repr(C)]
pub(super) struct F1ScanRsBox {
    pub(super) rs: *mut PgScanEngine,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
pub(crate) struct SiftTblParallel {
    pub(super) base: sift_pg_sys::pg::ParallelTableScanDescData,
    pub(super) next: AtomicU64,
    pub(super) nunits: u64,
    pub(super) nwbuf: u64,
    pub(super) nsegs: c_int,
    pub(super) dir_len: usize,
}
#[cfg(feature = "host-pg")]
const _: () = {
    assert!(size_of::<SiftTblParallel>() - offset_of!(SiftTblParallel, next) == 40);
    assert!(offset_of!(SiftTblParallel, nunits) - offset_of!(SiftTblParallel, next) == 8);
    assert!(offset_of!(SiftTblParallel, nwbuf) - offset_of!(SiftTblParallel, next) == 16);
    assert!(offset_of!(SiftTblParallel, nsegs) - offset_of!(SiftTblParallel, next) == 24);
    assert!(offset_of!(SiftTblParallel, dir_len) - offset_of!(SiftTblParallel, next) == 32);
};
#[cfg(feature = "host-pg")]
impl SiftTblParallel {
    #[inline]
    pub(super) fn segs_offset(dir_len: usize) -> usize {
        crate::common::align8(size_of::<Self>() + dir_len)
    }
    #[inline]
    pub(super) fn dir_ptr(&self) -> *const SiftDirSnapshotC {
        // SAFETY: `SiftTblParallel` in DSM is immediately followed by `dir_len` bytes of `SiftDirSnapshot`.
        unsafe { ptr::from_ref(self).add(1).cast() }
    }
    #[inline]
    pub(super) fn segs_ptr(&self) -> *const CSiftTblScanSeg {
        let off = Self::segs_offset(self.dir_len);
        // SAFETY: `SiftTblParallel` in DSM holds `nsegs` scan segments at `segs_offset(dir_len)`.
        unsafe { ptr::from_ref(self).cast::<u8>().add(off).cast() }
    }
    #[inline]
    pub(super) fn dir_bytes_mut(&mut self, len: usize) -> &mut [u8] {
        // SAFETY: caller allocated `segs_offset(len)` bytes for the parallel scan image.
        let p: *mut u8 = unsafe { ptr::from_mut(self).add(1).cast() };
        // SAFETY: `p` is valid for `len` writable bytes in DSM.
        unsafe { opt_slice_mut(p, len) }
    }
    #[inline]
    pub(super) fn segs_slice_mut(&mut self, dir_len: usize, nsegs: usize) -> &mut [CSiftTblScanSeg] {
        let off = Self::segs_offset(dir_len);
        // SAFETY: caller allocated room for `nsegs` entries at `off`.
        let p: *mut CSiftTblScanSeg = unsafe { ptr::from_mut(self).cast::<u8>().add(off).cast() };
        // SAFETY: `p` is 8-byte aligned and valid for `nsegs` writable `CSiftTblScanSeg` entries.
        unsafe { opt_slice_mut(p, nsegs) }
    }
}
#[cfg(feature = "host-pg")]
#[repr(C)]
pub(crate) struct SiftTblScan {
    pub(super) base: sift_pg_sys::pg::TableScanDescData,
    pub(super) ops: *const c_void,
    pub(super) st: *mut HostTableState,
    pub(super) rs: *mut PgScanEngine,
    pub(super) rs_box: *mut F1ScanRsBox,
    pub(super) rowcxt: *mut HostMemCtx,
    pub(super) desc: *mut c_void,
    pub(super) snap_registered: bool,
    pub(super) nseg: c_int,
    pub(super) seg: *const CSiftTblScanSeg,
    pub(super) cursor: CSiftTblCursor,
    pub(super) map: CSiftTblSeg,
    pub(super) ndpages: u32,
    pub(super) cur: *const CSiftTblScanSeg,
    pub(super) curv: u32,
    pub(super) copy: *mut PageBytes,
    pub(super) nrows: u32,
    pub(super) rec: *const CSiftTblRec,
    pub(super) dir: *const SiftDirSnapshotC,
    pub(super) g: *mut GscanState,
    pub(super) want: *mut c_void,
    pub(super) par: *mut SiftTblParallel,
    pub(super) an_p: u64,
    pub(super) an_m: u64,
    pub(super) an_v: u64,
    pub(super) an_ranges: *mut u64,
    pub(super) an_nranges: c_int,
    pub(super) an_keep: u32,
    pub(super) an_mask: [u64; AN_MASK_WORDS],
}
#[cfg(feature = "host-pg")]
const _: () = {
    let base = offset_of!(SiftTblScan, ops);
    assert!(size_of::<SiftTblScan>() - base == 4400);
    assert!(offset_of!(SiftTblScan, st) - base == 8);
    assert!(offset_of!(SiftTblScan, rs) - base == 16);
    assert!(offset_of!(SiftTblScan, rs_box) - base == 24);
    assert!(offset_of!(SiftTblScan, rowcxt) - base == 32);
    assert!(offset_of!(SiftTblScan, desc) - base == 40);
    assert!(offset_of!(SiftTblScan, snap_registered) - base == 48);
    assert!(offset_of!(SiftTblScan, nseg) - base == 52);
    assert!(offset_of!(SiftTblScan, seg) - base == 56);
    assert!(offset_of!(SiftTblScan, cursor) - base == 64);
    assert!(offset_of!(SiftTblScan, map) - base == 112);
    assert!(offset_of!(SiftTblScan, ndpages) - base == 4240);
    assert!(offset_of!(SiftTblScan, cur) - base == 4248);
    assert!(offset_of!(SiftTblScan, curv) - base == 4256);
    assert!(offset_of!(SiftTblScan, copy) - base == 4264);
    assert!(offset_of!(SiftTblScan, nrows) - base == 4272);
    assert!(offset_of!(SiftTblScan, dir) - base == 4288);
    assert!(offset_of!(SiftTblScan, g) - base == 4296);
    assert!(offset_of!(SiftTblScan, want) - base == 4304);
    assert!(offset_of!(SiftTblScan, par) - base == 4312);
    assert!(offset_of!(SiftTblScan, an_p) - base == 4320);
    assert!(offset_of!(SiftTblScan, an_ranges) - base == 4344);
    assert!(offset_of!(SiftTblScan, an_nranges) - base == 4352);
    assert!(offset_of!(SiftTblScan, an_keep) - base == 4356);
    assert!(offset_of!(SiftTblScan, an_mask) - base == 4360);
    assert!(size_of::<SiftDirSnapshotC>() == dir_off::SEGS);
    assert!(dir_off::META_NDOCS == 32);
    assert!(dir_off::META_NEXT_VB == 40);
};
#[cfg(feature = "host-pg")]
impl SiftTblScan {
    /// # Safety
    /// `raw` must point to a live `SiftTblScan` allocated by `sift_tbl_scan_begin` with exclusive access for `'a`.
    #[inline]
    pub(super) unsafe fn from_raw<'a, T>(raw: *mut T) -> &'a mut Self {
        // SAFETY: caller guarantees `raw` is a live `SiftTblScan` with exclusive access for `'a`.
        unsafe { &mut *raw.cast::<Self>() }
    }
    #[inline]
    pub(super) const fn rel(&self) -> *mut HostRel {
        self.base.rs_rd.cast()
    }
    #[inline]
    pub(super) fn host_rel(&self) -> &HostRel {
        // SAFETY: a live scan holds its relation open for its entire lifetime.
        unsafe { &*self.rel() }
    }
    #[inline]
    pub(super) fn f1_rel(&self) -> &F1TblRel {
        // SAFETY: a live scan holds the live table state of its open relation.
        unsafe { F1TblRel::from_host(self.st) }
    }
    #[inline]
    pub(super) fn in_context<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, SiftError>) -> Result<R, SiftError> {
        let rel = self.rel();
        // SAFETY: a live scan holds its relation open for its entire lifetime.
        in_context(unsafe { &*rel }, || f(self))
    }
    #[inline]
    pub(super) const fn snapshot(&self) -> *mut HostSnap {
        self.base.rs_snapshot.cast()
    }
    #[inline]
    pub(super) fn snap_opt(&self) -> Option<&HostSnap> {
        // SAFETY: `rs_snapshot` is either null or a live PostgreSQL snapshot for this scan.
        unsafe { self.snapshot().as_ref() }
    }
    #[inline]
    pub(super) fn snap_ref(&self) -> &HostSnap {
        // SAFETY: a live scan holds a valid PostgreSQL snapshot for its duration.
        unsafe { &*self.snapshot() }
    }
    #[inline]
    pub(super) fn gscan_ref(&self) -> &GscanState {
        // SAFETY: caller only calls when `self.g` is an active `GscanState` owned by this scan.
        unsafe { &*self.g }
    }
    #[inline]
    pub(super) fn gscan_mut(&mut self) -> &mut GscanState {
        // SAFETY: caller only calls when `self.g` is an active `GscanState` owned by this scan.
        unsafe { &mut *self.g }
    }
    #[inline]
    pub(super) fn rel_and_gscan(&mut self) -> (&HostRel, &mut GscanState) {
        let (rel, g) = (self.rel(), self.g);
        // SAFETY: `rel` is open for the scan's lifetime and `g` is exclusively owned by this scan.
        unsafe { (&*rel, &mut *g) }
    }
    #[inline]
    pub(super) fn pages(&self) -> PgPages<'_> {
        // SAFETY: a live scan holds its relation open for its entire lifetime.
        unsafe { crate::store::pages::f1_pages(self.rel()) }
    }
    pub(super) fn load_wbuf_page(&mut self, seg: &CSiftTblScanSeg, pi: u32) -> Result<Option<u32>, SiftError> {
        // SAFETY: a live scan holds its relation open and owns its `copy` buffer exclusively.
        let (pages, copy) = unsafe { (crate::store::pages::f1_pages(self.rel()), &mut *self.copy) };
        let m = crate::dml::scan::exec::seg_map_rs(&mut self.map, seg);
        let blk = crate::dml::core::wbuf_page_rs(&pages, m, pi)?;
        if !crate::dml::core::read_wbuf_page_copy_rs(&pages, blk, seg.generation, copy)? {
            return Ok(None);
        }
        Ok(Some(u32::from(sift_table_f1::wbuf::page_nrows(copy))))
    }
    #[inline]
    pub(super) const fn flags(&self) -> u32 {
        self.base.rs_flags
    }
    #[inline]
    pub(super) fn table(&self) -> F1Table<'_> {
        F1Table::with_state(self.host_rel(), self.f1_rel())
    }
    #[inline]
    pub(super) fn segs(&self) -> &[CSiftTblScanSeg] {
        // SAFETY: `self.seg` points to `self.nseg.max(0)` initialized scan segments (or null when 0).
        unsafe { opt_slice(self.seg, self.nseg.max(0) as usize) }
    }
    #[inline]
    pub(super) fn copy(&self) -> &PageBytes {
        // SAFETY: a live scan owns its `copy` buffer.
        unsafe { &*self.copy }
    }
    #[inline]
    pub(super) fn an_ranges(&self) -> &[u64] {
        // SAFETY: `self.an_ranges` points to `self.an_nranges.max(0) * 2` initialized `u64` bounds.
        unsafe { opt_slice(self.an_ranges, (self.an_nranges.max(0) as usize) * 2) }
    }
    #[inline]
    pub(super) fn dir_ref(&self) -> Option<&SiftDirSnapshotC> {
        // SAFETY: `self.dir` is either null or points to the scan's live directory snapshot.
        unsafe { self.dir.as_ref() }
    }
    #[inline]
    pub(super) fn dir_next_vb(&self) -> u64 {
        self.dir_ref().map_or(0, |d| d.meta[5])
    }
    #[inline]
    pub(super) fn dir_ndocs(&self) -> u64 {
        self.dir_ref().map_or(0, |d| d.meta[4])
    }
    #[inline]
    pub(super) fn cur_generation(&self) -> u64 {
        // SAFETY: `self.cur` is set to a live entry of `self.seg` before reading records from `self.copy`.
        unsafe { self.cur.as_ref() }.map_or(0, |c| c.generation)
    }
    #[inline]
    pub(super) fn engine_mut(&mut self) -> Option<&mut PgScanEngine> {
        // SAFETY: `self.rs` is exclusively owned by this scan while live.
        unsafe { self.rs.as_mut() }
    }
    #[inline]
    pub(super) fn in_groups(&self) -> bool {
        // SAFETY: `self.rs` is owned by this scan; no `&mut PgScanEngine` is live here.
        unsafe { self.rs.as_ref() }.is_some_and(|e| e.in_groups)
    }
    /// Runs `f` with disjoint borrows of the scan's `PgScanEngine` and its `PgF1ScanHost`.
    /// `PgF1ScanHost` never touches `self.rs`, preserving exclusive access to `PgScanEngine`.
    pub(super) fn run_engine<R>(
        &mut self,
        slot: Option<&mut HostSlot>,
        sample: Option<&mut sift_pg_base::sys::pg::SampleScanState>,
        f: impl FnOnce(&mut PgScanEngine, &mut PgF1ScanHost<'_>) -> Result<R, SiftError>,
    ) -> Result<R, SiftError> {
        let rs = self.rs;
        // SAFETY: `rs` is a separate heap `Box<PgScanEngine>`, disjoint from `SiftTblScan`, and `PgF1ScanHost` never reads `scan.rs`.
        let engine = unsafe { rs.as_mut() }.ok_or_else(|| SiftError::invariant("scan has no engine"))?;
        let range = engine.has_range.then_some(((engine.min_key >> 16) as u32, (engine.max_key >> 16) as u32));
        let mut host = PgF1ScanHost { scan: self, slot, sample, range };
        f(engine, &mut host)
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(super) fn sift_f1_scan_tup_key(tup: PgTuplePtr) -> u64 {
    crate::table::f2::leaf::tbl_q(Q_F1_TUP_FIELDS, tup.as_ptr().cast(), ptr::null(), 0)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(super) fn rv_from_c(c: &CSiftTblRowVer) -> F1RowVerMeta {
    F1RowVerMeta { key: c.key, wbuf: c.wbuf, xmin: c.xmin, cmin: c.cmin, flags: c.flags, token: c.token }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(super) fn rv_to_c(r: &F1RowVerMeta) -> CSiftTblRowVer {
    CSiftTblRowVer {
        key: r.key,
        wbuf: r.wbuf,
        _pad0: [0; 3],
        xmin: r.xmin,
        cmin: r.cmin,
        flags: r.flags,
        _pad1: [0; 2],
        token: r.token,
        _pad2: 0,
        tuple: ptr::null_mut(),
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(super) fn ip_to_key(ip: CItemPointerData) -> u64 {
    key_from_tid((u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo), ip.ip_posid)
}
#[cfg(feature = "host-pg")]
pub(crate) struct PgF1ScanHost<'a> {
    pub(super) scan: &'a mut SiftTblScan,
    pub(super) slot: Option<&'a mut HostSlot>,
    pub(super) sample: Option<&'a mut sift_pg_base::sys::pg::SampleScanState>,
    pub(super) range: Option<(u32, u32)>,
}
#[cfg(feature = "host-pg")]
impl PgF1ScanHost<'_> {
    #[inline]
    pub(super) fn in_range(&self, blk: u32) -> bool {
        self.range.is_none_or(|(lo, hi)| blk >= lo && blk <= hi)
    }
    #[inline]
    pub(super) fn scan_and_slot(&mut self) -> Result<(&mut SiftTblScan, &mut HostSlot), SiftError> {
        let slot = self.slot.as_deref_mut().ok_or_else(|| SiftError::invariant("scan step missing slot"))?;
        Ok((self.scan, slot))
    }
    #[inline]
    pub(super) fn sample_ptr(&mut self) -> *mut sift_pg_base::sys::pg::SampleScanState {
        self.sample.as_deref_mut().map_or(ptr::null_mut(), ptr::from_mut)
    }
}
