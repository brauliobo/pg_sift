use crate::core::ctest::SiftCTestC;
use crate::core::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftColBatchC};
use crate::table::col::dict::SiftCDictC;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::ahead::Ahead;
pub use sift_f1_store::scan_consts::*;
pub(crate) mod ahead;
pub mod filter;
pub mod ggroups_gfree;
pub mod gmem;
pub mod gorder;
pub(crate) mod hooks_direct;
pub mod pg_filter;
pub mod point_scope;
pub mod prune;
pub mod prune_point;
pub mod read;
pub(crate) mod segment_access;
pub mod source;
pub(crate) mod tid_visibility;
pub mod unit;
pub mod view_mem;
pub use crate::abi::bm::{SIFT_CPOINT_DENSE_ROWS, SIFT_CPOINT_DENSE_SHARE};
pub(crate) use crate::common::bit_test;
pub use crate::consts::SIFT_COLO_POINT_ROWS;
pub(crate) use crate::consts::SIFT_CPOINT_TID_MAXOFF;
pub use crate::consts::SIFT_CUNIT_UNKNOWN;
pub use crate::consts::{
    COL_TEST_IS_NULL, COL_TEST_LUT, COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_RANGE, COL_TEST_NOT_SET,
    COL_TEST_RANGE, COL_TEST_SET,
};
pub use crate::consts::{SIFT_COL_META_FLAG, SIFT_COLENC_CC, SIFT_COLENC_ISTR, SIFT_COLZ_NOSUM};
pub use crate::consts::{SIFT_COLO_NOACL, SIFT_COLO_POINTS};
pub use crate::consts::{SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN};
pub(crate) use crate::core::unit::SIFT_CKEYED_BATCH;
pub use crate::table::col::gorder::read::SIFT_CGORD_ROWS;
pub use sift_abi::col::{SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX};
use sift_f1_store::scan_cache::{UnitMasks, set_ones};
pub use sift_f1_store::wire::SIFT_BLK_PAGES;
/// C-ABI mirror of `SiftCGOrdCuts` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdCutsC {
    pub lo: u32,
    pub hi: u32,
    pub lo_cut: bool,
    pub hi_cut: bool,
    pub null_cut: bool,
}
/// C-ABI mirror of `SiftCGOrdWant` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCGOrdWantC {
    pub rows: u32,
    pub desc: bool,
    pub pad_5: u8,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub bygroup: bool,
    pub pad_25: [u8; 7],
}
pub use crate::abi::bm::SiftColSBRefC;
#[derive(Clone, Debug, Default)]
pub(crate) enum GExact {
    #[default]
    Unchecked,
    Unknown,
    Known {
        dead: core::ptr::NonNull<[u64]>,
        av: [u64; SIFT_PAGEMASK_WORDS],
    },
}
#[derive(Debug)]
pub(crate) struct ColCursor {
    segment: core::ptr::NonNull<crate::seg::SiftColSegmentC>,
    pub(crate) cached: bool,
    pub(crate) cache: UnitMasks,
    pub(crate) scan: UnitMasks,
    pub(crate) done: Vec<u64>,
    pub cgen: u32,
    pub cseg_gen: u64,
    pub cur: u32,
    pub end: u32,
    pub nosuper_to: u32,
    pub ahead: Cell<Ahead>,
    pub prow: Option<Vec<u32>>,
    pub ppred: c_int,
    pub ptids: bool,
    pub gends: bool,
    pub gwin: [u32; 4],
    pub gcuts: SiftCGOrdCutsC,
    pub gfree: bool,
    pub gclean: Option<bool>,
    pub(crate) gexact: Vec<GExact>,
    pub rhint: u32,
    pub prun: usize,
    pub others: bool,
    pub ptidv: Option<std::rc::Rc<[u64]>>,
    pub(crate) points: Option<PointCache>,
    lazy: Option<LazyPoints>,
}
#[derive(Debug)]
struct LazyPoints {
    stream: core::ptr::NonNull<crate::seg::points_stream::PointStream<'static>>,
    kept: Vec<u64>,
    pending: Vec<u64>,
}
#[derive(Copy, Clone, Debug)]
pub struct ScanBatch {
    pub(crate) b: core::ptr::NonNull<SiftColBatchC>,
    pub id: u32,
    pub lane: bool,
    pub xstamp: u32,
}
#[derive(Debug)]
pub(crate) struct DictionaryTest {
    segment: core::ptr::NonNull<crate::seg::SiftColSegmentC>,
    key: prune::PredicateKey,
    test: SiftCTestC,
}
#[derive(Debug)]
pub(crate) struct PointCache {
    pub generation: u64,
    pub col: c_int,
    pub keys: Vec<i64>,
    pub tids: std::rc::Rc<[u64]>,
    pub keep: Vec<u64>,
}

impl ColCursor {
    /// # Safety
    /// The open segment must outlive the source that stores this cursor.
    pub(crate) unsafe fn new(seg: crate::seg::segment::Segment<'_>) -> Self {
        Self {
            segment: core::ptr::NonNull::from(seg.record()),
            cached: false,
            cache: UnitMasks::default(),
            scan: UnitMasks::default(),
            done: Vec::new(),
            cgen: 0,
            cseg_gen: 0,
            cur: 0,
            end: 0,
            nosuper_to: 0,
            ahead: Cell::default(),
            prow: None,
            ppred: 0,
            ptids: false,
            gends: false,
            gwin: [0; 4],
            gcuts: Default::default(),
            gfree: false,
            gclean: None,
            gexact: Vec::new(),
            rhint: 0,
            prun: 0,
            others: false,
            ptidv: None,
            points: None,
            lazy: None,
        }
    }
    pub(crate) fn segment(&self) -> crate::seg::segment::Segment<'_> {
        unsafe { crate::seg::segment::Segment::from_ref(self.segment.as_ref()) }
    }

    fn masks(&self) -> &UnitMasks {
        if self.cached { &self.cache } else { &self.scan }
    }
}
#[derive(Debug)]
pub struct PruneRange<'a> {
    pub ulo: u32,
    pub uhi: u32,
    pub setcut: &'a mut [u64],
}
/// C-ABI mirror of `SiftColVisibility` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColVisibilityC {
    pub sb_mask: *const c_void,
    pub filter_page: *const c_void,
    pub counters: *const c_void,
    pub arg: *mut c_void,
    pub stream: *const c_void,
}
/// C-ABI mirror of `SiftColRange` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColRangeC {
    pub is_str: bool,
    pub lo: i64,
    pub hi: i64,
    pub slo: *const c_char,
    pub shi: *const c_char,
    pub slolen: u32,
    pub shilen: u32,
    pub slo_excl: bool,
    pub shi_excl: bool,
    pub collid: u32,
}
/// C-ABI mirror of `SiftColZoneTest` (160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColZoneTestC {
    pub col: c_int,
    pub lo: i64,
    pub hi: i64,
    pub nvals: c_int,
    pub vals: [i64; 16],
}
sift_pg_base::from_zeros!(SiftColZoneTestC);
pub use sift_pg_col::host::types::{SiftColCountersFullC as SiftColCountersC, SiftColCountersFullC, SiftColGroupPredC};
/// C-ABI mirror of `GOrdPair` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct GOrdPairC {
    pub key: i64,
    pub tid: u64,
}
/// C-ABI mirror of `GFreeTok` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GFreeTokC {
    pub seg_gen: u64,
    pub live: u64,
}
pub(crate) use gorder::ColGOrdMemC;
pub(crate) use unit::ColUnit;
#[inline]
pub const fn sb_pages() -> u32 {
    SIFT_SB_PAGES as u32
}
#[cold]
#[inline(never)]
pub(crate) fn host_fail(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> sift_host::SiftError {
    match sift_pg_base::guard::call_host(f) {
        Err(e) => e,
        Ok(()) => sift_host::SiftError::invariant("host error callback returned Ok"),
    }
}
mod hooks;
pub(crate) use hooks::*;
pub(crate) use pg_filter::filter_inline_text;
pub(crate) use tid_visibility::filter_tids_pg_try;
