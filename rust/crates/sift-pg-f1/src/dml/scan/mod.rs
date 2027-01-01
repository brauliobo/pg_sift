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
use crate::dml::gscan_exec::{GscanState, ScanOwner};
#[cfg(feature = "host-pg")]
use crate::dml::heap_tuple::HeapTuple;
#[cfg(feature = "host-pg")]
use crate::dml::leaf::{CSiftTblRec, CSiftTblScanSeg, CSiftTblSeg, SIFT_TBL_MAX_OFF};
pub use crate::dml::mvcc::CSiftTblRowVer;
#[cfg(feature = "host-pg")]
use crate::dml::open_table::{F1Table, in_context};
#[cfg(feature = "host-pg")]
use crate::dml::scan::reader::CSiftTblCursor;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use core::mem::{offset_of, size_of};
#[cfg(feature = "host-pg")]
use core::ptr;
#[cfg(feature = "host-pg")]
use core::sync::atomic::AtomicU64;
#[cfg(feature = "host-pg")]
use sift_abi::bytes::PageBytes;
pub use sift_abi::ffi::CItemPointerData;
#[cfg(feature = "host-pg")]
use sift_abi::{HostRel, HostSlot, HostSnap};
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::PgBox;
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
pub(super) type PgScanEngine = F1ScanEngine<HeapTuple>;
#[cfg(feature = "host-pg")]
pub(super) struct F1ScanRsBox<'scan> {
    state: sift_pg_base::backend_cell::StateCell<Option<Box<F1ScanState<'scan>>>>,
    generation: core::cell::Cell<u64>,
}
#[cfg(feature = "host-pg")]
#[derive(Default)]
pub(super) struct F1ScanState<'scan> {
    engine: PgScanEngine,
    ranges: Vec<[u64; 2]>,
    image: Option<ScanImage<'scan>>,
}
#[cfg(feature = "host-pg")]
enum ScanImage<'a> {
    Local(PgBox<'a, SiftDirSnapshotC>, Vec<CSiftTblScanSeg>),
    Parallel(&'a SiftDirSnapshotC, &'a [CSiftTblScanSeg]),
}
/// The scan state lives outside its cell for one call, so a cleanup callback finds `None` and no live borrow.
#[cfg(feature = "host-pg")]
pub(super) struct ScanHold<'a, 'scan> {
    cell: &'a sift_pg_base::backend_cell::StateCell<Option<Box<F1ScanState<'scan>>>>,
    state: core::mem::ManuallyDrop<Box<F1ScanState<'scan>>>,
}
#[cfg(feature = "host-pg")]
impl<'a, 'scan> ScanHold<'a, 'scan> {
    pub(super) fn take(bx: &'a F1ScanRsBox<'scan>) -> Result<Self, SiftError> {
        let state = bx.state.take().ok_or_else(|| SiftError::invariant("scan has no engine"))?;
        Ok(Self { cell: &bx.state, state: core::mem::ManuallyDrop::new(state) })
    }
}
#[cfg(feature = "host-pg")]
impl<'scan> core::ops::Deref for ScanHold<'_, 'scan> {
    type Target = F1ScanState<'scan>;
    fn deref(&self) -> &Self::Target {
        &self.state
    }
}
#[cfg(feature = "host-pg")]
impl core::ops::DerefMut for ScanHold<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}
#[cfg(feature = "host-pg")]
impl Drop for ScanHold<'_, '_> {
    fn drop(&mut self) {
        // SAFETY: only Drop moves the box out, once, after all borrows have ended.
        let state = unsafe { core::mem::ManuallyDrop::take(&mut self.state) };
        self.cell.replace(Some(state));
    }
}
#[cfg(feature = "host-pg")]
impl ScanImage<'_> {
    fn parts(&self) -> (&SiftDirSnapshotC, &[CSiftTblScanSeg]) {
        match self {
            Self::Local(dir, segs) => (dir, segs),
            Self::Parallel(dir, segs) => (dir, segs),
        }
    }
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
    pub(super) fn image(&self) -> (&SiftDirSnapshotC, &[CSiftTblScanSeg]) {
        let base = ptr::from_ref(self);
        // SAFETY: the leader publishes the directory followed by the aligned segment array in DSM.
        unsafe {
            let segs = base.cast::<u8>().add(Self::segs_offset(self.dir_len)).cast();
            (&*base.add(1).cast(), sift_pg_base::guard::opt_slice(segs, self.nsegs.max(0) as usize))
        }
    }
}
#[cfg(feature = "host-pg")]
#[repr(C)]
pub(crate) struct SiftTblScan<'scan> {
    base: sift_pg_sys::pg::TableScanDescData,
    pub(super) ops: &'static crate::leaf::ops_vtables::F1TableFormatOpsC,
    pub(super) st: &'scan F1TblRel,
    rs: Option<core::ptr::NonNull<PgScanEngine>>,
    pub(super) rs_box: &'scan F1ScanRsBox<'scan>,
    pub(super) desc: Option<&'scan sift_abi::PgTupleDesc>,
    pub(super) snap_registered: bool,
    pub(super) nseg: c_int,
    seg: Option<core::ptr::NonNull<CSiftTblScanSeg>>,
    pub(super) cursor: CSiftTblCursor,
    pub(super) map: CSiftTblSeg,
    pub(super) ndpages: u32,
    cur: Option<core::ptr::NonNull<CSiftTblScanSeg>>,
    pub(super) curv: u32,
    pub(super) copy: &'scan mut PageBytes,
    pub(super) nrows: u32,
    rec: Option<core::ptr::NonNull<CSiftTblRec>>,
    dir: Option<core::ptr::NonNull<SiftDirSnapshotC>>,
    pub(super) g: Option<ScanOwner>,
    pub(super) want: Option<&'scan sift_pg_sys::pg::Bitmapset>,
    pub(super) par: Option<&'scan SiftTblParallel>,
    pub(super) an_p: u64,
    pub(super) an_m: u64,
    pub(super) an_v: u64,
    an_ranges: Option<core::ptr::NonNull<u64>>,
    pub(super) an_nranges: c_int,
    pub(super) an_keep: u32,
    pub(super) an_mask: [u64; AN_MASK_WORDS],
}
#[cfg(feature = "host-pg")]
const _: () = {
    let base = offset_of!(SiftTblScan<'_>, ops);
    assert!(size_of::<SiftTblScan<'_>>() - base == 4392);
    assert!(offset_of!(SiftTblScan<'_>, st) - base == 8);
    assert!(offset_of!(SiftTblScan<'_>, rs) - base == 16);
    assert!(offset_of!(SiftTblScan<'_>, rs_box) - base == 24);
    assert!(offset_of!(SiftTblScan<'_>, desc) - base == 32);
    assert!(offset_of!(SiftTblScan<'_>, snap_registered) - base == 40);
    assert!(offset_of!(SiftTblScan<'_>, nseg) - base == 44);
    assert!(offset_of!(SiftTblScan<'_>, seg) - base == 48);
    assert!(offset_of!(SiftTblScan<'_>, cursor) - base == 56);
    assert!(offset_of!(SiftTblScan<'_>, map) - base == 104);
    assert!(offset_of!(SiftTblScan<'_>, ndpages) - base == 4232);
    assert!(offset_of!(SiftTblScan<'_>, cur) - base == 4240);
    assert!(offset_of!(SiftTblScan<'_>, curv) - base == 4248);
    assert!(offset_of!(SiftTblScan<'_>, copy) - base == 4256);
    assert!(offset_of!(SiftTblScan<'_>, nrows) - base == 4264);
    assert!(offset_of!(SiftTblScan<'_>, dir) - base == 4280);
    assert!(offset_of!(SiftTblScan<'_>, g) - base == 4288);
    assert!(offset_of!(SiftTblScan<'_>, want) - base == 4296);
    assert!(offset_of!(SiftTblScan<'_>, par) - base == 4304);
    assert!(offset_of!(SiftTblScan<'_>, an_p) - base == 4312);
    assert!(offset_of!(SiftTblScan<'_>, an_ranges) - base == 4336);
    assert!(offset_of!(SiftTblScan<'_>, an_nranges) - base == 4344);
    assert!(offset_of!(SiftTblScan<'_>, an_keep) - base == 4348);
    assert!(offset_of!(SiftTblScan<'_>, an_mask) - base == 4352);
    assert!(size_of::<SiftDirSnapshotC>() == dir_off::SEGS);
    assert!(dir_off::META_NDOCS == 32);
    assert!(dir_off::META_NEXT_VB == 40);
};
#[cfg(feature = "host-pg")]
impl<'scan> SiftTblScan<'scan> {
    #[inline]
    pub(super) fn host_rel(&self) -> &'scan HostRel {
        // SAFETY: the backend keeps the owning relation open for the scan.
        unsafe { &*self.base.rs_rd.cast() }
    }
    #[inline]
    pub(super) fn in_context<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, SiftError>) -> Result<R, SiftError> {
        in_context(self.host_rel(), || f(self))
    }
    #[inline]
    pub(super) fn snap_opt(&self) -> Option<&HostSnap> {
        // SAFETY: PostgreSQL holds the current snapshot, if any, for this scan step.
        unsafe { self.base.rs_snapshot.cast::<HostSnap>().as_ref() }
    }
    #[inline]
    pub(super) fn snap_ref(&self) -> Result<&HostSnap, SiftError> {
        self.snap_opt().ok_or_else(|| SiftError::invariant("missing scan snapshot"))
    }
    #[inline]
    pub(super) fn gscan_mut(&mut self) -> Result<&mut GscanState<'_>, SiftError> {
        self.g.as_mut().map(ScanOwner::get_mut).ok_or_else(|| SiftError::invariant("missing group scan"))
    }
    #[inline]
    pub(super) fn rel_and_pin(&mut self) -> Result<(&HostRel, crate::dml::gscan_exec::ScanPin), SiftError> {
        let owner = self.g.as_mut().ok_or_else(|| SiftError::invariant("missing group scan"))?;
        let pin = owner.pin();
        Ok((self.host_rel(), pin))
    }
    #[inline]
    pub(super) fn pages(&self) -> PgPages<'_> {
        crate::store::pages::f1_pages(self.host_rel())
    }
    pub(super) fn load_wbuf_page(&mut self, seg: &CSiftTblScanSeg, pi: u32) -> Result<Option<u32>, SiftError> {
        let pages = crate::store::pages::f1_pages(self.host_rel());
        let m = crate::dml::scan::exec::seg_map_rs(&mut self.map, seg);
        let blk = crate::dml::core::wbuf_page_rs(&pages, m, pi)?;
        if !crate::dml::core::read_wbuf_page_copy_rs(&pages, blk, seg.generation, self.copy)? {
            return Ok(None);
        }
        Ok(Some(u32::from(sift_table_f1::wbuf::page_nrows(self.copy))))
    }
    #[inline]
    pub(super) const fn flags(&self) -> u32 {
        self.base.rs_flags
    }
    #[inline]
    pub(super) fn table(&self) -> F1Table<'_> {
        F1Table::with_state(self.host_rel(), self.st)
    }
    pub(super) fn cur_generation(&self) -> u64 {
        self.rs_box.generation.get()
    }
    pub(super) fn in_groups(&self) -> bool {
        self.rs_box.state.with_data(|s| s.as_ref().is_some_and(|s| s.engine.in_groups))
    }
    pub(super) fn run_engine<R>(
        &mut self,
        slot: Option<&mut HostSlot>,
        sample: Option<&mut sift_pg_base::sys::pg::SampleScanState>,
        f: impl FnOnce(&mut PgScanEngine, &mut PgF1ScanHost<'_, 'scan>) -> Result<R, SiftError>,
    ) -> Result<R, SiftError> {
        let bx = self.rs_box;
        let mut hold = ScanHold::take(bx)?;
        let F1ScanState { engine, ranges, image } = &mut *hold;
        let (dir, segments) = image.as_ref().ok_or_else(|| SiftError::invariant("scan has no directory"))?.parts();
        let range = engine.has_range.then_some(((engine.min_key >> 16) as u32, (engine.max_key >> 16) as u32));
        let mut host = PgF1ScanHost { scan: self, slot, sample, range, segments, dir, ranges };
        f(engine, &mut host)
    }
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
        tuple: None,
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(super) fn ip_to_key(ip: CItemPointerData) -> u64 {
    key_from_tid((u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo), ip.ip_posid)
}
#[cfg(feature = "host-pg")]
pub(crate) struct PgF1ScanHost<'a, 'scan> {
    pub(super) scan: &'a mut SiftTblScan<'scan>,
    pub(super) slot: Option<&'a mut HostSlot>,
    pub(super) sample: Option<&'a mut sift_pg_base::sys::pg::SampleScanState>,
    pub(super) range: Option<(u32, u32)>,
    segments: &'a [CSiftTblScanSeg],
    dir: &'a SiftDirSnapshotC,
    ranges: &'a mut Vec<[u64; 2]>,
}
#[cfg(feature = "host-pg")]
impl<'scan> PgF1ScanHost<'_, 'scan> {
    #[inline]
    pub(super) fn in_range(&self, blk: u32) -> bool {
        self.range.is_none_or(|(lo, hi)| blk >= lo && blk <= hi)
    }
    #[inline]
    pub(super) fn scan_and_slot(&mut self) -> Result<(&mut SiftTblScan<'scan>, &mut HostSlot), SiftError> {
        let slot = self.slot.as_deref_mut().ok_or_else(|| SiftError::invariant("scan step missing slot"))?;
        Ok((self.scan, slot))
    }
    #[inline]
    pub(super) fn sample_state(&mut self) -> Result<&mut sift_pg_base::sys::pg::SampleScanState, SiftError> {
        self.sample.as_deref_mut().ok_or_else(|| SiftError::invariant("scan step missing sample state"))
    }
}
