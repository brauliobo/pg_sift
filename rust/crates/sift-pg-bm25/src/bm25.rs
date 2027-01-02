#[cfg(feature = "host-pg")]
use crate::consts::SIFT_MAX_FIELDS;
#[cfg(feature = "host-pg")]
use crate::seg_abi::*;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::bytes::PageBytes;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::CSiftExtent;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::CSiftExtent as CExtent;
#[cfg(feature = "host-pg")]
use sift_abi::handles::{SiftDirSnapshot, SiftSpool};
#[cfg(feature = "host-pg")]
use sift_f1_store::lane::LaneCursor;
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::abi::engine::*;
#[cfg(feature = "host-pg")]
use sift_pg_base::abi::shared_types::CColView;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::McxtRef;
#[cfg(feature = "host-pg")]
use sift_pg_base::sys::pg::{IndexFetchTableData, ItemPointerData};
use std::sync::OnceLock;
/// Decides on a page still in its buffer whether to leave its records out.
#[cfg(feature = "host-pg")]
pub type LaneSkip<'a> = &'a mut dyn FnMut(&PageBytes) -> Result<bool, SiftError>;
/// Lists the live records of a page: where each one starts, and its row.
#[cfg(feature = "host-pg")]
pub type LaneRecords<'a> = &'a mut dyn FnMut(&PageBytes, &mut Vec<(usize, CItemPointerData)>) -> Result<(), SiftError>;
/// A stored column that a scan reads for the facets of a keyword index.
#[cfg(feature = "host-pg")]
#[derive(Clone, Copy, Debug)]
pub struct FacetStore {
    pub ops: *const c_void,
    pub quals: *mut c_void,
    pub leaf: c_int,
}
/// One column of a batch of rows. Its column has one entry per row.
#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct FacetBatch<'a> {
    pub rows: &'a [u64],
    pub live: Option<&'a [u64]>,
    pub column: &'a CColView,
}
#[cfg(feature = "host-pg")]
pub type FacetVisit<'a> = &'a mut dyn FnMut(&FacetBatch<'_>);
/// Where a table reads a row, among the others.
#[cfg(feature = "host-pg")]
pub type FetchOrder = unsafe extern "C" fn(*mut IndexFetchTableData, *const ItemPointerData) -> u64;
/// Checks a page and is told its block.
#[cfg(feature = "host-pg")]
pub type LaneCheck<'a> = &'a mut dyn FnMut(&PageBytes, u32) -> Result<(), SiftError>;
/// PostgreSQL's `IndexBulkDeleteCallback`: whether VACUUM removes the row.
#[cfg(feature = "host-pg")]
pub type RowIsDead = unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool;
/// How VACUUM asks whether a row is dead: its callback and the state it takes.
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct DeadRows(pub RowIsDead, pub *mut c_void);
/// The bytes of one bound of the slots of a liveness run.
pub const LIVE2_BOUND_ENTRY: usize = size_of::<crate::bmw128::SiftLive2BoundEntryC>();
static HOST: OnceLock<&'static Bm25Host> = OnceLock::new();
pub fn register_host(table: &'static Bm25Host) {
    HOST.get_or_init(|| table);
}
#[inline]
fn host() -> &'static Bm25Host {
    match HOST.get() {
        Some(table) => table,
        None => sift_pg_base::host_unregistered("Bm25Host"),
    }
}
sift_pg_base::host_table! {
Bm25Host;
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_asof_paths(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    joinrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    outerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    innerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    jointype: c_int,
    extra: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::JoinPathExtraData>>,
);
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_path_has_sift_op(root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>, p: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Path>>) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_adaptive_branch(r: *mut sift_abi::HostPlannerInfo) -> u32;
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_semi_paths(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    joinrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    outerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    innerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    jointype: c_int,
    extra: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::JoinPathExtraData>>,
);
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_refuse(arm:&str,w:u32,detail:Option<&str>,sc:f64,nm:f64);
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_rel_paths(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    joinrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    rte: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RangeTblEntry>,
);
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_subquery_ordered(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    joinrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    rti: u32,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_upper_paths(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    stage: u32,
    input_rel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    output_rel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    extra: *mut c_void,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_strip_relabel(n: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cwbuf_decoded(index: *mut sift_abi::HostRel, meta: *const sift_abi::handles::SiftMetaPageData, gen_id: u64) -> u64;
#[cfg(feature = "host-pg")]
rs_safe fn sift_maint_kind_backoff_ms(meta: Option<&sift_abi::handles::SiftMetaPageData>, p0: bool) -> i64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_init_page(page: *mut u8, hdrsize: usize);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_bounds_header(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC) -> Option<SiftLive2BoundsHdrC>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_bounds_read(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC) -> Vec<[u8; LIVE2_BOUND_ENTRY]>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_clear(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC, sbidx: u32, bits: &[u64], dead: &CSiftLive2Dead);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_dead(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC, slot: u32) -> u32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_dead_all(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC, out: &mut [u32]);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_dead_fields(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC) -> Option<[u64; SIFT_MAX_FIELDS]>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_dirty(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC, out: &mut [u8]);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_header(l: &CSiftLiveBridge) -> SiftLive2HeaderDataC;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_region(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC, sbidx: u32) -> core::ops::Range<u64>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_set_bounds(
    l: &CSiftLiveBridge,
    h: &SiftLive2HeaderDataC,
    entries: &[[u8; LIVE2_BOUND_ENTRY]],
    ndead: u32,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_set_dead(l: &CSiftLiveBridge, h: &SiftLive2HeaderDataC, slot: u32, dead: &[u32]);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live2_write(
    wt: *mut sift_abi::HostWriteTarget,
    generation: u64,
    nsb: u32,
    nslots: u32,
    regions: *mut SiftSpool,
    rows: *mut SiftSpool,
    fields: bool,
    first: *mut u32,
    npages: *mut u32,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live_clear(l: &CSiftLiveBridge, sbidx: u32, dead: &[u64]);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live_copy(l: &CSiftLiveBridge, b: u64, out: &mut [u8]);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live_dirty(l: &CSiftLiveBridge, out: &mut [u8]);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_live_ndead(l: &CSiftLiveBridge) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live_write(
    wt: *mut sift_abi::HostWriteTarget,
    generation: u64,
    nsb: u32,
    nbits: u64,
    first: *mut u32,
    npages: *mut u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_seg_mark_dirty(index: *mut sift_abi::HostRel, entry: *mut CSiftSegEntry);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_seg_read_header<'a>(index: &sift_abi::HostRel, entry: &CSiftSegEntry, cx: McxtRef<'a>) -> &'a mut [u8];
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_lane_link(
    index: &sift_abi::HostRel,
    generation: u64,
    hdr_blk: u32,
    lane: c_int,
    cur: i32,
    hdrsize: usize,
    limit: u32,
    fill: *const c_void,
    arg: *mut c_void,
    crossed: *mut bool,
) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_lock_tail(
    index: *mut sift_abi::HostRel,
    generation: u64,
    tail: *const u32,
    nlanes: c_int,
    lane: *mut c_int,
) -> i32;
#[cfg(feature = "host-pg")]
rs_safe fn raise_ereport(
    elevel: i64,
    sqlstate: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_copy(snap: *const CSiftDirSnapshot) -> *mut CSiftDirSnapshot;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_free(snap: *mut CSiftDirSnapshot);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_free_stats(index: *mut sift_abi::HostRel) -> CFreeStats;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_store_meta_has_flag(index: &sift_abi::HostRel, flag: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_read(index: *mut sift_abi::HostRel) -> *mut CSiftDirSnapshot;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_page_edit_end(index: *mut sift_abi::HostRel, e: *mut sift_abi::handles::SiftPageEdit, n: c_int);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_tbl_ops_raw(rel: *mut sift_abi::HostRel) -> *const u8;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_dir_version(index: &sift_abi::HostRel) -> u32;
#[cfg(feature = "host-pg")]
rs_safe fn sift_dir_corpus_stats(index: &sift_abi::HostRel) -> Result<Option<(u64,u64,u64)>,SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_read_memo(index: *mut sift_abi::HostRel) -> *mut SiftDirSnapshot;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_recycle(index: *mut sift_abi::HostRel) -> c_int;
#[cfg(feature = "host-pg")]
rs_safe fn sift_store_meta_upgrade_bm25_f21(index: &sift_abi::HostRel) -> Result<bool,SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_new_gen(index: *mut sift_abi::HostRel) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_extents(index: *mut sift_abi::HostRel, entry: *const CSiftSegEntry, n: *mut c_int) -> *mut CSiftExtent;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_lane_flag_sealed(index: &sift_abi::HostRel, entry: &CSiftSegEntry, whole: bool);
#[cfg(feature = "host-pg")]
rs_safe fn sift_lane_refresh(
    index: &sift_abi::HostRel,
    hash: u32,
    what: &str,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: &dyn Fn() -> Result<bool, SiftError>,
) -> Result<sift_f1_store::lane::OpenLanes, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_lane_rotate_ex(
    index: &sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
) -> Result<CSiftSegEntry, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_lane_seal_ex(
    index: &sift_abi::HostRel,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: &dyn Fn(&CSiftSegEntry) -> Result<bool, SiftError>,
) -> Result<CSiftSegEntry, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_lane_open(index: &sift_abi::HostRel, entry: &CSiftSegEntry) -> Result<LaneCursor, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_lane_next(
    index: &sift_abi::HostRel,
    generation: u64,
    cursor: &mut LaneCursor,
    page: &mut PageBytes,
    hdrsize: usize,
    skip: Option<LaneSkip<'_>>,
) -> Result<Option<bool>, SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_lane_bulkdelete(
    index: &sift_abi::HostRel,
    entry: &CSiftSegEntry,
    hdrsize: usize,
    records: LaneRecords<'_>,
    flag: fn(&mut PageBytes, usize),
    dead: DeadRows,
    stats: Option<&mut sift_abi::handles::SiftAggScanStats>,
) -> Result<i64, SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_lane_verify(
    index: &sift_abi::HostRel,
    entry: &CSiftSegEntry,
    hdrsize: usize,
    check: LaneCheck<'_>,
) -> Result<(), SiftError>;
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_fetch_cost(is_table: bool) -> f64;
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_refuse_enter_level(level: c_int) -> c_int;
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_refuse_leave_level(prev: c_int);
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_live_paths(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    stage: c_int,
    input_rel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    output_rel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    extra: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Node>>,
    outer: bool,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_facet_column_of_table(
    table: &sift_abi::HostRel,
    attribute: i16,
    cx: McxtRef<'_>,
) -> Option<FacetStore>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_facet_column_of_index(index: &sift_pg_base::pg::IndexRel, attribute: i16) -> Option<FacetStore>;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_facet_scan_column(
    table: &sift_abi::HostRel,
    index: Option<&sift_pg_base::pg::IndexRel>,
    store: &FacetStore,
    rows: &SiftTidBridge,
    visit: FacetVisit<'_>,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_tbl_read_rules(rel: &sift_abi::HostRel) -> (bool, Option<FetchOrder>);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_quarantined(index: *mut sift_abi::HostRel) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_inputs(index: *mut sift_abi::HostRel, segs: *const CSiftSegEntry, n: c_int) -> CSiftMaintInputs;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_cost(
    index: *mut sift_abi::HostRel,
    index_pages: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_stopped(index: *mut sift_abi::HostRel, kind: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_known_out(index: *mut sift_abi::HostRel) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_damage_caught(e: *const sift_abi::PgErrorData) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_net(index: *mut sift_abi::HostRel, meta_flags: u32);
#[cfg(feature = "host-pg")]
rs_safe fn sift_quarantine_require(index: &sift_abi::HostRel, what: &core::ffi::CStr);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_agg_window_finish_tlist(plan: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>);
#[cfg(feature = "host-pg")]
rs_safe fn sift_uniq_persist_stats() -> Result<(u64,u64),SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_register(kind: *const sift_pg_base::abi::shared_types::CCacheKind);
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_tick() -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
c_safe fn sift_xact_touch();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_errctx_pop(ctx: *mut CErrCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_errctx_push(ctx: *mut CErrCtx, relid: u32);
#[cfg(feature = "host-pg")]
#[cfg(feature = "host-pg")]
#[cfg(feature = "host-pg")]
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_adopt(cx: *mut sift_abi::HostMemCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_commit() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_create_context(name: *const c_char) -> *mut sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_create_context_in(parent: *mut sift_abi::HostMemCtx, name: *const c_char) -> *mut sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_free(ptr: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_room(need: usize) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_total_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_meta_peek_format(rel: *mut sift_abi::HostRel) -> CMetaPeek;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_verify(index: *mut sift_abi::HostRel);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_get(sr: *mut CStreamReader, off: u64, len: usize, scratch: *mut c_void) -> *const c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_init(
    sr: *mut CStreamReader,
    index: *mut sift_abi::HostRel,
    extents: *const CExtent,
    nextents: c_int,
    gen_id: u64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_prefetch_multi(ranges: *const CMultiRange, n: c_int) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_init_meta(wt: *mut sift_abi::HostWriteTarget, opts: *const sift_abi::handles::SiftOptions, hash: u32, cfg: *const c_char);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_begin(wt: *mut sift_abi::HostWriteTarget, gen_id: u64) -> *mut CStreamWriter;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sw_begin_emit(emit: CWriteBytesFn, arg: *mut u8) -> *mut CStreamWriter;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_sw_begin_spool(spool: *mut c_void) -> *mut CStreamWriter;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_finish(sw: *mut CStreamWriter, nextents: *mut c_int) -> *mut CExtent;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_write(sw: *mut CStreamWriter, data: *const u8, len: usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_abort(wt: *mut sift_abi::HostWriteTarget);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_begin(index: *mut sift_abi::HostRel, mode: c_int) -> *mut sift_abi::HostWriteTarget;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_bm25_f21(wt: *const sift_abi::HostWriteTarget) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_wt_bulk_pages(wt: &sift_abi::HostWriteTarget, bytes: usize);
#[cfg(feature = "host-pg")]
rs_safe fn sift_wt_charge(wt: &sift_abi::HostWriteTarget, pages: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_expect(wt: *mut sift_abi::HostWriteTarget, bytes: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_finish(wt: *mut sift_abi::HostWriteTarget);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_index(wt: *const sift_abi::HostWriteTarget) -> *mut sift_abi::HostRel;
#[cfg(feature = "host-pg")]
rs_safe fn sift_index_pages(index: &sift_abi::HostRel) -> sift_pg_base::pg::pages::PgPages<'_>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_target_expects(target: &sift_abi::HostWriteTarget) -> Option<u64>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_target_give_back(target: &sift_abi::HostWriteTarget, unused: sift_page::Extent) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_target_is_bulk(target: &sift_abi::HostWriteTarget) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_target_take(target: &sift_abi::HostWriteTarget, want: u32, min: u32) -> Result<sift_page::Extent, sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn sift_target_write(target: &sift_abi::HostWriteTarget, pages: &[(sift_host::BlockNo, Box<sift_page::PageBytes>)]) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_pace_worker(wt: *mut sift_abi::HostWriteTarget);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_explain_index(es: *mut sift_abi::PgExplainState, indexoid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_is_index(idx: *mut sift_abi::HostRel) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_db_has_extension() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_allocset_create(parent: *mut sift_abi::HostMemCtx, name: *const c_char) -> *mut sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_subxact_must_rethrow(e: *const sift_abi::PgErrorData) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_subxact_rethrow(e: *mut sift_abi::PgErrorData);
#[cfg(feature = "host-pg")]
rs_safe fn index_analyzer_options(index: u32) -> Result<crate::SiftAnalyzerConfig, sift_host::SiftError>;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_inspect_expect(relid: u32, want: *const c_char, use_fn: *const c_char);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_check_maintain(relid: u32);
#[cfg(feature = "host-pg")]
rs_unsafe fn require_inspect_access(relid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_check_inspect(relid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_inspect_require_ready(index: *mut sift_abi::HostRel);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_end(ldr: *mut sift_abi::HostParallelLeader);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_enter(concurrent: bool) -> *mut sift_abi::HostParallelLeader;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_launch(
    ldr: *mut sift_abi::HostParallelLeader,
    what: *const c_char,
    index: *mut sift_abi::HostRel,
    nworkers: c_int,
    phase: *mut CParMember,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_setup(
    ldr: *mut sift_abi::HostParallelLeader,
    worker: *const c_char,
    nworkers: c_int,
    shared_size: usize,
    parts_size: usize,
    snapshot: *mut sift_abi::HostSnap,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_par_stop(ldr: *mut sift_abi::HostParallelLeader);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_wait(ldr: *mut sift_abi::HostParallelLeader);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_worker_end(w: *mut sift_abi::handles::SiftParWorker);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_worker_ok(index: *mut sift_abi::HostRel, job: c_int, start: i64);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_init_sub(
    t: *mut CMemTracker,
    name: *const c_char,
    cx: *mut sift_abi::HostMemCtx,
    owns_cx: bool,
    slice_bytes: usize,
);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_maint_kb() -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_par_budget(cls: i32, nparticipants: i32, noperators: i32) -> usize;
#[cfg(feature = "host-pg")]
rs_safe fn sift_mem_sort_kb(want_kb: i32) -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_trim_if_free(min_free_bytes: usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_log_maint(index: *mut sift_abi::HostRel, what: *const c_char, start: i64, docs: i64, bytes: i64);
#[cfg(feature = "host-pg")]
c_safe fn sift_par_divisor(nworkers: i32) -> f64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_progress_build(rel: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, phase: *const c_char);
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_count(done: u64, total: u64);
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_end();
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_mem(mem_bytes: u64, mem_budget: u64, spills: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_progress_build_phase(phase: *const c_char, total: u64);
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_rows(rows: u32);
#[cfg(feature = "host-pg")]
rs_safe fn sift_progress_checkpoint();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_release(sr_ptr: *mut CStreamReader);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_unlock(sr: *mut CStreamReader);
#[cfg(all(feature = "host-pg", feature = "testing"))]
c_unsafe fn sift_mem_assert_within(t_ptr: *mut sift_abi::HostMemTracker);
#[cfg(all(feature = "host-pg", feature = "testing"))]
c_unsafe fn sift_mem_end(t: *mut CMemTracker);
#[cfg(all(feature = "host-pg", feature = "testing"))]
rs_unsafe fn sift_memtrack_note(t_ptr: *mut c_void, used: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_job_name(job: i32) -> *const c_char;
#[cfg(feature = "host-pg")]
c_safe fn sift_store_ops_any() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_end(v: *mut CSiftVis);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_begin(
    v: *mut CSiftVis,
    heap: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    index: *mut sift_abi::HostRel,
    dir_version: u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_fetch(v: *mut CSiftVis, tid: *mut c_void, slot: *mut sift_abi::HostSlot) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_filter_page(v: *mut CSiftVis, blk: u32, offmask: *mut u64) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_sb_mask(v: *mut CSiftVis, sb: u32, pagemask: *mut u64);
#[cfg(feature = "host-pg")]
rs_safe fn maint_lock_mode(index: &sift_abi::HostRel, wait: bool, mode: c_int) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn maint_unlock_mode(index: &sift_abi::HostRel, mode: c_int);
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_register_worker(index: Option<&sift_abi::HostRel>, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_replace(
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
    old: *const u64,
    nold: c_int,
    neu: *const CSiftSegEntry,
    release: *mut CSiftExtent,
    nrelease: c_int,
    what: *const c_char,
    start: i64,
    docs: i64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_request_worker(index: *mut sift_abi::HostRel, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_worker_stay(indexoid: u32, start: i64, step: *const c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_try_open_index(indexoid: u32, lock: c_int) -> *mut sift_abi::HostRel;
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_worker_options(rel: Option<&sift_abi::HostRel>) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_pacer_note_foreground(usecs: i64);
#[cfg(feature = "host-pg")]
rs_safe fn sift_snap_vis_bytes(snap: Option<&sift_abi::HostSnap>) -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_snap_vis_copy(snap: *const sift_abi::HostSnap, xids: *mut u32) -> SiftSnapVisKey;
#[cfg(feature = "host-pg")]
rs_safe fn sift_snap_vis_equal(k: Option<&SiftSnapVisKey>, snap: Option<&sift_abi::HostSnap>) -> bool;
c_unsafe fn sift_sw_write_spool(sw: *mut sift_pg_base::abi::engine::CStreamWriter, sp: *mut sift_abi::handles::SiftSpool);
c_unsafe fn sift_wt_write_seghdr(wt: *mut sift_abi::HostWriteTarget, h: *const sift_abi::handles::SiftSegHeaderData, ext: *const core::ffi::c_void, n: u32, extra: *const core::ffi::c_void, extralen: u32) -> u32;
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_join_paths(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    joinrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    outerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    innerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    jointype: c_int,
    extra: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::JoinPathExtraData>>,
);
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_materialize_inner(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    joinrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    outerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    innerrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    jointype: c_int,
    extra: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::JoinPathExtraData>>,
);
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_rels_have_index(root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>, relids: sift_pg_base::pg::borrow::PgSet<'_>) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_query_touches_sift(root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>) -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn sift_agg_unnest_apply_rel(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>,
    joinrel: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>,
    rte: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RangeTblEntry>,
);
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_union_semi_probe_paths(
    root: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostPlannerInfo>>,
    rel: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostRelOptInfo>>,
    outer: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostRelOptInfo>>,
    inner: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostRelOptInfo>>,
    kind: c_int,
    extra: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
);
#[cfg(feature = "host-pg")]
rs_safe fn sift_f1_verify_run(args: &mut sift_pg_base::abi::engine::CF1VerifyCall);
#[cfg(feature = "host-pg")]
rs_safe fn index_k1_b(index: &sift_abi::HostRel) -> (f32, f32);
}
