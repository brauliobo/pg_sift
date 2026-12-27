use super::ord_stream::COrdMark;
use crate::leaf::pg::CSiftLazyGranule;
use core::ffi::c_void;
use core::mem::{MaybeUninit, offset_of, size_of};
use sift_abi::{HostMemCtx, HostPendingIndex, HostSnap};
use sift_f2_agg::scan::OrdWin;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::part::prune::CF2Spans;
use sift_pg_table::types::{CF2KeySet, CF2TimeWin};
#[repr(C)]
pub(crate) struct ScanState {
    pub hdr: *const c_void,
    pub sink: *const c_void,
    pub sink_arg: *mut c_void,
    pub part_sink: *const c_void,
    pub part_dict_sink: *const c_void,
    pub zone_sink: *const c_void,
    pub bound: *const super::frontier::CSiftF2Bound,
    pub bound_sink_leaf: i32,
    pub gran_arg: *mut c_void,
    pub gran_sink: *const c_void,
    pub part: *const sift_pg_agg_exec::f2_proj::CSiftPartDesc,
    pub cands: *const c_void,
    pub tids_unneeded: bool,
    pub sink_leaves: *const i32,
    pub nsink_leaves: i32,
    pub sink_maybe: bool,
    pub sink_deferred: bool,
    pub sink_dict: *const bool,
    pub cx: *mut HostMemCtx,
    pub part_cx: *mut HostMemCtx,
    pub caller_cx: *mut HostMemCtx,
    pub preds: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred,
    pub psets: *mut c_void,
    pub npred: i32,
    pub keys: CF2KeySet,
    pub union_keys: *const c_void,
    pub time: CF2TimeWin,
    pub possible: bool,
    pub prepared: bool,
    pub collected: bool,
    pub recheck_all: bool,
    pub itupdesc: *mut c_void,
    pub htup: *mut c_void,
    pub want: *mut c_void,
    pub project: bool,
    pub nret: i32,
    pub ret_att: [i32; 32],
    pub ret_leaf: [i32; 32],
    pub rowcx: *mut HostMemCtx,
    pub stream: *mut c_void,
    pub sort: *mut c_void,
    pub put: *mut c_void,
    pub get: *mut c_void,
    pub ntids: i64,
    pub tbm: *mut c_void,
    pub cf: *mut c_void,
    pub cf_ok: *mut bool,
    pub lazy_filter: [MaybeUninit<u64>; 21],
    pub keyplan: sift_pg_table::types::CSiftKeyPlan,
    pub compiled: bool,
    pub bridge: *const c_void,
    pub bridge_seen: *mut u64,
    pub bridge_skipped: *mut u64,
    pub bridge_parts_skipped: *mut u64,
    pub tid_range: bool,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub router: *const c_void,
    pub bscores: *mut f32,
    pub ext_preds: *const c_void,
    pub n_ext_preds: i32,
    pub ext_recheck: bool,
    pub heap_decide: bool,
    pub survey: bool,
    pub survey_granules: u64,
    pub cd: *mut c_void,
    pub skip_gens: *const u64,
    pub nskip_gens: i32,
    pub row_mask: *const c_void,
    pub pinned_plan: *const c_void,
    pub morsel: *mut c_void,
    pub rowcmp: [RowBound; 4],
    pub nrowcmp: i32,
    pub rowwin_lo: u16,
    pub rowwin_hi: u16,
    pub rowwin_keep: u16,
    pub rowwin_fwd: bool,
    pub rowwin_end: u16,
    pub ord: *mut c_void,
    pub ord_off: bool,
    pub rescans: u32,
    pub rescan: *mut super::rescan::SiftRescanScan,
    pub has_rescan_snap: bool,
    pub rescan_keys_byval: bool,
    pub replayed: bool,
    pub last_snap: *const c_void,
    pub last_curcid: u32,
    pub last_cmdid: u32,
    pub last_mver: u64,
    pub zones: *const c_void,
    pub nzones: i32,
    pub dyn_preds: *const c_void,
    pub ndyn_preds: i32,
    pub grans: *mut sift_pg_table::types::CSiftF2GranCounts,
    pub dirty_rows: u64,
    pub pinwin: *const c_void,
    pub preloaded: *const c_void,
}
const _: () = {
    assert!(size_of::<ScanState>() == 5544);
    assert!(offset_of!(ScanState, hdr) == 0);
    assert!(offset_of!(ScanState, sink) == 8);
    assert!(offset_of!(ScanState, sink_arg) == 16);
    assert!(offset_of!(ScanState, part_sink) == 24);
    assert!(offset_of!(ScanState, part_dict_sink) == 32);
    assert!(offset_of!(ScanState, zone_sink) == 40);
    assert!(offset_of!(ScanState, bound) == 48);
    assert!(offset_of!(ScanState, bound_sink_leaf) == 56);
    assert!(offset_of!(ScanState, gran_arg) == 64);
    assert!(offset_of!(ScanState, gran_sink) == 72);
    assert!(offset_of!(ScanState, part) == 80);
    assert!(offset_of!(ScanState, cands) == 88);
    assert!(offset_of!(ScanState, tids_unneeded) == 96);
    assert!(offset_of!(ScanState, sink_leaves) == 104);
    assert!(offset_of!(ScanState, nsink_leaves) == 112);
    assert!(offset_of!(ScanState, sink_maybe) == 116);
    assert!(offset_of!(ScanState, sink_deferred) == 117);
    assert!(offset_of!(ScanState, sink_dict) == 120);
    assert!(offset_of!(ScanState, cx) == 128);
    assert!(offset_of!(ScanState, caller_cx) == 144);
    assert!(offset_of!(ScanState, preds) == 152);
    assert!(offset_of!(ScanState, psets) == 160);
    assert!(offset_of!(ScanState, npred) == 168);
    assert!(offset_of!(ScanState, keys) == 176);
    assert!(offset_of!(ScanState, union_keys) == 1992);
    assert!(offset_of!(ScanState, time) == 2000);
    assert!(offset_of!(ScanState, possible) == 2040);
    assert!(offset_of!(ScanState, prepared) == 2041);
    assert!(offset_of!(ScanState, collected) == 2042);
    assert!(offset_of!(ScanState, recheck_all) == 2043);
    assert!(offset_of!(ScanState, itupdesc) == 2048);
    assert!(offset_of!(ScanState, want) == 2064);
    assert!(offset_of!(ScanState, project) == 2072);
    assert!(offset_of!(ScanState, nret) == 2076);
    assert!(offset_of!(ScanState, ret_att) == 2080);
    assert!(offset_of!(ScanState, ret_leaf) == 2208);
    assert!(offset_of!(ScanState, stream) == 2344);
    assert!(offset_of!(ScanState, sort) == 2352);
    assert!(offset_of!(ScanState, get) == 2368);
    assert!(offset_of!(ScanState, ntids) == 2376);
    assert!(offset_of!(ScanState, tbm) == 2384);
    assert!(offset_of!(ScanState, keyplan) == 2576);
    assert!(offset_of!(ScanState, compiled) == 3944);
    assert!(offset_of!(ScanState, bridge) == 3952);
    assert!(offset_of!(ScanState, bridge_seen) == 3960);
    assert!(offset_of!(ScanState, bridge_skipped) == 3968);
    assert!(offset_of!(ScanState, tid_range) == 3984);
    assert!(offset_of!(ScanState, tid_lo) == 3992);
    assert!(offset_of!(ScanState, tid_hi) == 4000);
    assert!(offset_of!(ScanState, router) == 4008);
    assert!(offset_of!(ScanState, n_ext_preds) == 4032);
    assert!(offset_of!(ScanState, survey) == 4038);
    assert!(offset_of!(ScanState, survey_granules) == 4040);
    assert!(offset_of!(ScanState, skip_gens) == 4056);
    assert!(offset_of!(ScanState, nskip_gens) == 4064);
    assert!(offset_of!(ScanState, row_mask) == 4072);
    assert!(offset_of!(ScanState, pinned_plan) == 4080);
    assert!(offset_of!(ScanState, morsel) == 4088);
    assert!(offset_of!(ScanState, rowcmp) == 4096);
    assert!(offset_of!(ScanState, nrowcmp) == 5408);
    assert!(offset_of!(ScanState, rowwin_lo) == 5412);
    assert!(offset_of!(ScanState, rowwin_hi) == 5414);
    assert!(offset_of!(ScanState, rowwin_keep) == 5416);
    assert!(offset_of!(ScanState, rowwin_fwd) == 5418);
    assert!(offset_of!(ScanState, rowwin_end) == 5420);
    assert!(offset_of!(ScanState, ord) == 5424);
    assert!(offset_of!(ScanState, ord_off) == 5432);
    assert!(offset_of!(ScanState, rescans) == 5436);
    assert!(offset_of!(ScanState, rescan) == 5440);
    assert!(offset_of!(ScanState, has_rescan_snap) == 5448);
    assert!(offset_of!(ScanState, rescan_keys_byval) == 5449);
    assert!(offset_of!(ScanState, replayed) == 5450);
    assert!(offset_of!(ScanState, last_snap) == 5456);
    assert!(offset_of!(ScanState, last_curcid) == 5464);
    assert!(offset_of!(ScanState, last_cmdid) == 5468);
    assert!(offset_of!(ScanState, last_mver) == 5472);
    assert!(offset_of!(ScanState, nzones) == 5488);
    assert!(offset_of!(ScanState, grans) == 5512);
    assert!(offset_of!(ScanState, dirty_rows) == 5520);
    assert!(offset_of!(ScanState, pinwin) == 5528);
};
#[repr(C)]
pub(crate) struct OrderedScan {
    pub s: *mut c_void,
    pub rel: *mut c_void,
    pub snap: *mut HostSnap,
    pub plan: *const sift_pg_table::types::CPlanSnapshot,
    pub f: *const CSiftF2Rel,
    pub schema: *const CSiftColSchema,
    pub staged_px: *const c_void,
    pub rc: *mut super::rescan::SiftRescanScan,
    pub nkey: i32,
    pub key_leaf: [i32; 3],
    pub nulls_first: [bool; 3],
    pub desc: [bool; 3],
    pub leaves: [i32; 35],
    pub nleaves: i32,
    pub all_leaves: [i32; 35],
    pub nall_leaves: i32,
    pub byref_leaves: [i32; 32],
    pub nbyref_leaves: i32,
    pub ret_slot: [i32; 32],
    pub nret_byval: i32,
    pub stride: usize,
    pub window_rows: i32,
    pub sort_forward: bool,
    pub plo: i32,
    pub phi: i32,
    pub part: i32,
    pub fwd: bool,
    pub ended: bool,
    pub pcx: *mut HostMemCtx,
    pub rowcx: *mut HostMemCtx,
    pub mat_cx: *mut HostMemCtx,
    pub mat_part_gen: u64,
    pub mat_g: u32,
    pub mat_valid: bool,
    pub mat_lg: CSiftLazyGranule,
    pub mat_v: [MaybeUninit<u64>; 8],
    pub cur: *mut OrderedCursor,
    pub ncur: i32,
    pub heap: *mut i32,
    pub nheap: i32,
    pub last: i32,
    pub itup_ok: bool,
    pub itup: *mut c_void,
    pub mark: COrdMark,
}
const _: () = {
    assert!(size_of::<OrderedScan>() == 952);
    assert!(offset_of!(OrderedScan, s) == 0);
    assert!(offset_of!(OrderedScan, rel) == 8);
    assert!(offset_of!(OrderedScan, snap) == 16);
    assert!(offset_of!(OrderedScan, plan) == 24);
    assert!(offset_of!(OrderedScan, f) == 32);
    assert!(offset_of!(OrderedScan, schema) == 40);
    assert!(offset_of!(OrderedScan, staged_px) == 48);
    assert!(offset_of!(OrderedScan, rc) == 56);
    assert!(offset_of!(OrderedScan, nkey) == 64);
    assert!(offset_of!(OrderedScan, key_leaf) == 68);
    assert!(offset_of!(OrderedScan, nulls_first) == 80);
    assert!(offset_of!(OrderedScan, desc) == 83);
    assert!(offset_of!(OrderedScan, leaves) == 88);
    assert!(offset_of!(OrderedScan, nleaves) == 228);
    assert!(offset_of!(OrderedScan, all_leaves) == 232);
    assert!(offset_of!(OrderedScan, nall_leaves) == 372);
    assert!(offset_of!(OrderedScan, byref_leaves) == 376);
    assert!(offset_of!(OrderedScan, nbyref_leaves) == 504);
    assert!(offset_of!(OrderedScan, ret_slot) == 508);
    assert!(offset_of!(OrderedScan, nret_byval) == 636);
    assert!(offset_of!(OrderedScan, stride) == 640);
    assert!(offset_of!(OrderedScan, window_rows) == 648);
    assert!(offset_of!(OrderedScan, sort_forward) == 652);
    assert!(offset_of!(OrderedScan, plo) == 656);
    assert!(offset_of!(OrderedScan, phi) == 660);
    assert!(offset_of!(OrderedScan, part) == 664);
    assert!(offset_of!(OrderedScan, fwd) == 668);
    assert!(offset_of!(OrderedScan, ended) == 669);
    assert!(offset_of!(OrderedScan, pcx) == 672);
    assert!(offset_of!(OrderedScan, rowcx) == 680);
    assert!(offset_of!(OrderedScan, mat_cx) == 688);
    assert!(offset_of!(OrderedScan, mat_part_gen) == 696);
    assert!(offset_of!(OrderedScan, mat_g) == 704);
    assert!(offset_of!(OrderedScan, mat_valid) == 708);
    assert!(offset_of!(OrderedScan, mat_lg) == 712);
    assert!(offset_of!(OrderedScan, mat_v) == 816);
    assert!(offset_of!(OrderedScan, cur) == 880);
    assert!(offset_of!(OrderedScan, ncur) == 888);
    assert!(offset_of!(OrderedScan, heap) == 896);
    assert!(offset_of!(OrderedScan, nheap) == 904);
    assert!(offset_of!(OrderedScan, last) == 908);
    assert!(offset_of!(OrderedScan, itup_ok) == 912);
    assert!(offset_of!(OrderedScan, itup) == 920);
    assert!(offset_of!(OrderedScan, mark) == 928);
};
#[repr(C)]
pub(crate) struct OrderedCursor {
    pub os: *mut c_void,
    pub pin: *mut CSiftF2PartPin,
    pub pin_slot: [MaybeUninit<u64>; 4],
    pub remote_pf: *mut c_void,
    pub pcx_pp: sift_pg_f2_storage::storage::build::scan::types::CPartPreds,
    _part: [MaybeUninit<u64>; 6],
    pub cands: *const c_void,
    pub e: *const CSiftPartitionEntry,
    pub d: *const sift_pg_agg_exec::f2_proj::CSiftPartDesc,
    pub px: *const HostPendingIndex,
    pub tv: *const CSiftPartTailView,
    pub manifest_ver: u64,
    pub l0_head: u32,
    pub cached: bool,
    pub spans: CF2Spans,
    pub span_ends: *const u32,
    pub nspans: i32,
    pub ngran: u32,
    pub loaded: bool,
    pub win: OrdWin,
    pub nwin: i32,
    pub rows: *mut u8,
    pub nrows: i32,
    pub cap: i32,
    pub pos: i32,
    pub head: i32,
    pub slab_sort: *mut c_void,
    pub slab_put: *mut c_void,
    pub slab_get: *mut c_void,
    pub slab_nrows: i64,
    pub slab_pos: i64,
    pub slab_cursor: i64,
    pub slab_fwd: bool,
    pub slab_sorting: bool,
    pub slab_slot_valid: bool,
    pub _slab: [MaybeUninit<u8>; 5],
    pub slot: [MaybeUninit<u64>; 4],
    pub cdmap_cx: *mut HostMemCtx,
}
const _: () = {
    assert!(size_of::<OrderedCursor>() == 608);
    assert!(offset_of!(OrderedCursor, os) == 0);
    assert!(offset_of!(OrderedCursor, pin) == 8);
    assert!(offset_of!(OrderedCursor, pin_slot) == 16);
    assert!(offset_of!(OrderedCursor, remote_pf) == 48);
    assert!(offset_of!(OrderedCursor, slot) == 568);
    assert!(offset_of!(OrderedCursor, pcx_pp) == 56);
    assert!(offset_of!(OrderedCursor, cands) == 264);
    assert!(offset_of!(OrderedCursor, e) == 272);
    assert!(offset_of!(OrderedCursor, d) == 280);
    assert!(offset_of!(OrderedCursor, px) == 288);
    assert!(offset_of!(OrderedCursor, tv) == 296);
    assert!(offset_of!(OrderedCursor, manifest_ver) == 304);
    assert!(offset_of!(OrderedCursor, l0_head) == 312);
    assert!(offset_of!(OrderedCursor, cached) == 316);
    assert!(offset_of!(OrderedCursor, spans) == 320);
    assert!(offset_of!(OrderedCursor, span_ends) == 456);
    assert!(offset_of!(OrderedCursor, nspans) == 464);
    assert!(offset_of!(OrderedCursor, ngran) == 468);
    assert!(offset_of!(OrderedCursor, loaded) == 472);
    assert!(offset_of!(OrderedCursor, win) == 476);
    assert!(offset_of!(OrderedCursor, nwin) == 484);
    assert!(offset_of!(OrderedCursor, rows) == 488);
    assert!(offset_of!(OrderedCursor, nrows) == 496);
    assert!(offset_of!(OrderedCursor, cap) == 500);
    assert!(offset_of!(OrderedCursor, pos) == 504);
    assert!(offset_of!(OrderedCursor, head) == 508);
    assert!(offset_of!(OrderedCursor, slab_sort) == 512);
    assert!(offset_of!(OrderedCursor, slab_put) == 520);
    assert!(offset_of!(OrderedCursor, slab_get) == 528);
    assert!(offset_of!(OrderedCursor, slab_nrows) == 536);
    assert!(offset_of!(OrderedCursor, slab_pos) == 544);
    assert!(offset_of!(OrderedCursor, slab_cursor) == 552);
    assert!(offset_of!(OrderedCursor, slab_fwd) == 560);
    assert!(offset_of!(OrderedCursor, slab_sorting) == 561);
    assert!(offset_of!(OrderedCursor, slab_slot_valid) == 562);
    assert!(offset_of!(OrderedCursor, cdmap_cx) == 600);
};
#[repr(C)]
pub(crate) struct RowBound {
    pub op: u32,
    pub n: i32,
    pub vals: [sift_pg_f2_storage::storage::meta::key_enc::SiftKeyValC; 8],
}
#[repr(C)]
pub(crate) struct IndexScanPrefix {
    heap_rel: *mut c_void,
    pub index_rel: *mut c_void,
    pub snapshot: *mut c_void,
    pub nkeys: i32,
    pub norderbys: i32,
    pub keys: *mut u8,
    orderbys: *mut c_void,
    pub want_itup: bool,
    flags: [u8; 4],
    pub opaque: *mut c_void,
}
const _: () = {
    assert!(size_of::<RowBound>() == 328);
    assert!(offset_of!(RowBound, vals) == 8);
    assert!(offset_of!(IndexScanPrefix, index_rel) == 8);
    assert!(offset_of!(IndexScanPrefix, snapshot) == 16);
    assert!(offset_of!(IndexScanPrefix, nkeys) == 24);
    assert!(offset_of!(IndexScanPrefix, norderbys) == 28);
    assert!(offset_of!(IndexScanPrefix, keys) == 32);
    assert!(offset_of!(IndexScanPrefix, want_itup) == 48);
    assert!(offset_of!(IndexScanPrefix, opaque) == 56);
};

const _: () = {
    use crate::two::core::abi::CTwoUnRun;
    assert!(offset_of!(CTwoUnRun, pcol) == 43488);
    use crate::two::core::abi::CTwoPreaggCtx;
    assert!(offset_of!(CTwoPreaggCtx, u) == 8);
    assert!(offset_of!(CTwoPreaggCtx, stored_shared) == 20752);
    use crate::map::abi::CMapUnEmit;
    assert!(offset_of!(CMapUnEmit, obs) == 32);
    assert!(offset_of!(CMapUnEmit, ncols) == 40);
    assert!(offset_of!(CMapUnEmit, out) == 144);
    assert!(offset_of!(CMapUnEmit, out_valid) == 152);
    assert!(offset_of!(CMapUnEmit, out_data) == 168);
    assert!(offset_of!(CMapUnEmit, outv) == 176);
    use crate::map::abi::CMapPreagg;
    assert!(offset_of!(CMapPreagg, ev) == 3208);
    assert!(offset_of!(CMapPreagg, dim_ctx) == 15296);
    use crate::map::abi::CMapAggPipe;
    assert!(offset_of!(CMapAggPipe, key_slot) == 2336);
    use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
    assert!(offset_of!(CSiftAggSpec, nkeys) == 104);
    assert!(offset_of!(CSiftAggSpec, key) == 112);
    assert!(offset_of!(CSiftAggSpec, nsets) == 136);
    assert!(offset_of!(CSiftAggSpec, set_mask) == 144);
    assert!(offset_of!(CSiftAggSpec, vqual) == 6888);
    assert!(offset_of!(CSiftAggSpec, vqual_prune_n) == 6896);
    assert!(offset_of!(CSiftAggSpec, nderive) == 6936);
    assert!(offset_of!(CSiftAggSpec, derive) == 6944);
    use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
    assert!(offset_of!(CSiftAggPgExpr, vals) == 6248);
    assert!(offset_of!(CSiftAggPgExpr, isnull) == 22632);
    use sift_pg_table::types::CSiftF2Store;
    assert!(offset_of!(CSiftF2Store, schema) == 136);
    assert!(offset_of!(CSiftF2Store, ncols) == 180);
    assert!(offset_of!(CSiftF2Store, att_first) == 192);
    assert!(offset_of!(CSiftF2Store, leaf_attno) == 200);
    assert!(offset_of!(CSiftF2Store, key_cols) == 276);
    assert!(offset_of!(CSiftF2Store, nkey) == 292);
    assert!(offset_of!(CSiftF2Store, spec) == 408);
    assert!(offset_of!(CSiftF2Store, spec.sort_flags) == 440);
    assert!(offset_of!(CSiftF2Store, spec.time_cols) == 500);
    assert!(offset_of!(CSiftF2Store, spec.compress_alg) == 508);
    use sift_pg_table::types::CSiftPlanSnapshot;
    assert!(offset_of!(CSiftPlanSnapshot, manifest_version) == 16);
    assert!(offset_of!(CSiftPlanSnapshot, npartitions) == 84);
    assert!(offset_of!(CSiftPlanSnapshot, partitions) == 88);
    assert!(offset_of!(CSiftPlanSnapshot, partlists) == 96);
    assert!(offset_of!(CSiftPlanSnapshot, tails) == 104);
    assert!(offset_of!(CSiftPlanSnapshot, slabs_in_memory) == 512);
    use sift_pg_col::am::index_options::CSiftColRel;
    assert!(offset_of!(CSiftColRel, meta.cols) == 40);
    assert!(offset_of!(CSiftColRel, natts) == 132);
    assert!(offset_of!(CSiftColRel, first) == 704);
    assert!(offset_of!(CSiftColRel, nleaves) == 712);
    assert!(offset_of!(CSiftColRel, ret) == 736);
    use sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftF2PullPrune;
    assert!(offset_of!(CSiftF2PullPrune, npred) == 8);
    assert!(offset_of!(CSiftF2PullPrune, pred) == 16);
    assert!(offset_of!(CSiftF2PullPrune, zones) == 3504);
    assert!(offset_of!(CSiftF2PullPrune, exc) == 3552);
    assert!(offset_of!(CSiftF2PullPrune, nexc) == 3560);
    assert!(offset_of!(CSiftF2PullPrune, patch) == 3568);
    assert!(offset_of!(CSiftF2PullPrune, npatch) == 3576);
    use sift_pg_f2_storage::host::SiftDerivedListPart;
    assert!(offset_of!(SiftDerivedListPart, hdr) == 24);
    assert!(offset_of!(SiftDerivedListPart, where_str) == 288);
    assert!(offset_of!(SiftDerivedListPart, mvcc_cached) == 402);
    use sift_pg_f2_scope::scope::store::abi::CDerivedLedger;
    assert!(offset_of!(CDerivedLedger, records) == 48);
    assert!(offset_of!(CDerivedLedger, n) == 264);
    use sift_pg_table::types::CSiftStoreScanOpts;
    assert!(offset_of!(CSiftStoreScanOpts, plan) == 152);
    assert!(offset_of!(CSiftStoreScanOpts, emit_maybe) == 162);
    use sift_pg_agg_exec::abi::vec::CSiftBatchSel;
    assert!(offset_of!(CSiftBatchSel, n_raw) == 4368);
    assert!(offset_of!(CSiftBatchSel, n_active) == 4370);
    assert!(offset_of!(CSiftBatchSel, all_active) == 4372);
};
