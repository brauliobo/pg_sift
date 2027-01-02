use super::ord_stream::COrdMark;
use crate::leaf::pg::CSiftLazyGranule;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::{MaybeUninit, offset_of, size_of};
use sift_abi::{HostMemCtx, HostPendingIndex, HostSnap};
use sift_f2_agg::scan::OrdWin;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::meta::adaptive::SiftAdaptiveFilter;
use sift_pg_f2_storage::storage::part::prune::CF2Spans;
use sift_pg_table::types::{CF2KeySet, CF2TimeWin};
#[repr(C)]
pub(crate) struct ScanState {
    pub hdr: Cell<*const c_void>,
    pub sink: Cell<*const c_void>,
    pub sink_arg: Cell<*mut c_void>,
    pub part_sink: Cell<*const c_void>,
    pub part_dict_sink: Cell<*const c_void>,
    pub zone_sink: Cell<*const c_void>,
    pub bound: Cell<*const super::frontier::CSiftF2Bound>,
    pub bound_sink_leaf: Cell<i32>,
    pub gran_arg: Cell<*mut c_void>,
    pub gran_sink: Cell<*const c_void>,
    pub part: Cell<*const sift_pg_agg_exec::f2_proj::CSiftPartDesc>,
    pub cands: Cell<*const c_void>,
    pub tids_unneeded: Cell<bool>,
    pub sink_leaves: Cell<*const i32>,
    pub nsink_leaves: Cell<i32>,
    pub sink_maybe: Cell<bool>,
    pub sink_deferred: Cell<bool>,
    pub sink_dict: Cell<*const bool>,
    pub cx: Cell<*mut HostMemCtx>,
    pub part_cx: Cell<*mut HostMemCtx>,
    pub caller_cx: Cell<*mut HostMemCtx>,
    pub preds: Cell<*const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred>,
    pub psets: Cell<*mut c_void>,
    pub npred: Cell<i32>,
    pub keys: Cell<CF2KeySet>,
    pub union_keys: Cell<*const c_void>,
    pub time: Cell<CF2TimeWin>,
    pub possible: Cell<bool>,
    pub prepared: Cell<bool>,
    pub collected: Cell<bool>,
    pub recheck_all: Cell<bool>,
    pub itupdesc: Cell<*mut c_void>,
    pub htup: Cell<*mut c_void>,
    pub want: Cell<*mut c_void>,
    pub project: Cell<bool>,
    pub nret: Cell<i32>,
    pub ret_att: [Cell<i32>; 32],
    pub ret_leaf: [Cell<i32>; 32],
    pub rowcx: Cell<*mut HostMemCtx>,
    pub stream: Cell<*mut c_void>,
    pub sort: Cell<*mut c_void>,
    pub put: Cell<*mut c_void>,
    pub get: Cell<*mut c_void>,
    pub ntids: Cell<i64>,
    pub tbm: Cell<*mut c_void>,
    pub cf: Cell<*mut c_void>,
    pub cf_ok: Cell<*mut bool>,
    pub order: Cell<SiftAdaptiveFilter>,
    pub keyplan: Cell<sift_pg_table::types::CSiftKeyPlan>,
    pub compiled: Cell<bool>,
    pub bridge: Cell<*const c_void>,
    pub bridge_seen: Cell<*mut u64>,
    pub bridge_skipped: Cell<*mut u64>,
    pub bridge_parts_skipped: Cell<*mut u64>,
    pub tid_range: Cell<bool>,
    pub tid_lo: Cell<u64>,
    pub tid_hi: Cell<u64>,
    pub router: Cell<*const c_void>,
    pub bscores: Cell<*mut f32>,
    pub ext_preds: Cell<*const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred>,
    pub n_ext_preds: Cell<i32>,
    pub ext_recheck: Cell<bool>,
    pub heap_decide: Cell<bool>,
    pub survey: Cell<bool>,
    pub survey_granules: Cell<u64>,
    pub cd: Cell<*mut c_void>,
    pub skip_gens: Cell<*const u64>,
    pub nskip_gens: Cell<i32>,
    pub row_mask: Cell<*const c_void>,
    pub pinned_plan: Cell<*const c_void>,
    pub morsel: Cell<*mut c_void>,
    pub rowcmp: [Cell<RowBound>; 4],
    pub nrowcmp: Cell<i32>,
    pub rowwin: Cell<super::verdict::CSiftF2RowWin>,
    pub ord: Cell<*mut c_void>,
    pub ord_off: Cell<bool>,
    pub rescans: Cell<u32>,
    pub rescan: Cell<*mut super::rescan::SiftRescanScan>,
    pub has_rescan_snap: Cell<bool>,
    pub rescan_keys_byval: Cell<bool>,
    pub replayed: Cell<bool>,
    pub last_snap: Cell<*const c_void>,
    pub last_curcid: Cell<u32>,
    pub last_cmdid: Cell<u32>,
    pub last_mver: Cell<u64>,
    pub zones: Cell<*const sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftColPrune>,
    pub nzones: Cell<i32>,
    pub dyn_preds: Cell<*const c_void>,
    pub ndyn_preds: Cell<i32>,
    pub grans: Cell<*mut sift_pg_table::types::CSiftF2GranCounts>,
    pub dirty_rows: Cell<u64>,
    pub pinwin: Cell<*const c_void>,
    pub preloaded: Cell<*const c_void>,
}
const _: () = {
    assert!(size_of::<ScanState>() == 5448);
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
    assert!(offset_of!(ScanState, keyplan) == 2480);
    assert!(offset_of!(ScanState, compiled) == 3848);
    assert!(offset_of!(ScanState, bridge) == 3856);
    assert!(offset_of!(ScanState, bridge_seen) == 3864);
    assert!(offset_of!(ScanState, bridge_skipped) == 3872);
    assert!(offset_of!(ScanState, tid_range) == 3888);
    assert!(offset_of!(ScanState, tid_lo) == 3896);
    assert!(offset_of!(ScanState, tid_hi) == 3904);
    assert!(offset_of!(ScanState, router) == 3912);
    assert!(offset_of!(ScanState, n_ext_preds) == 3936);
    assert!(offset_of!(ScanState, survey) == 3942);
    assert!(offset_of!(ScanState, survey_granules) == 3944);
    assert!(offset_of!(ScanState, skip_gens) == 3960);
    assert!(offset_of!(ScanState, nskip_gens) == 3968);
    assert!(offset_of!(ScanState, row_mask) == 3976);
    assert!(offset_of!(ScanState, pinned_plan) == 3984);
    assert!(offset_of!(ScanState, morsel) == 3992);
    assert!(offset_of!(ScanState, rowcmp) == 4000);
    assert!(offset_of!(ScanState, nrowcmp) == 5312);
    assert!(offset_of!(ScanState, rowwin) == 5316);
    assert!(offset_of!(ScanState, ord) == 5328);
    assert!(offset_of!(ScanState, ord_off) == 5336);
    assert!(offset_of!(ScanState, rescans) == 5340);
    assert!(offset_of!(ScanState, rescan) == 5344);
    assert!(offset_of!(ScanState, has_rescan_snap) == 5352);
    assert!(offset_of!(ScanState, rescan_keys_byval) == 5353);
    assert!(offset_of!(ScanState, replayed) == 5354);
    assert!(offset_of!(ScanState, last_snap) == 5360);
    assert!(offset_of!(ScanState, last_curcid) == 5368);
    assert!(offset_of!(ScanState, last_cmdid) == 5372);
    assert!(offset_of!(ScanState, last_mver) == 5376);
    assert!(offset_of!(ScanState, nzones) == 5392);
    assert!(offset_of!(ScanState, grans) == 5416);
    assert!(offset_of!(ScanState, dirty_rows) == 5424);
    assert!(offset_of!(ScanState, pinwin) == 5432);
};
impl ScanState {
    /// The state behind a pointer that C passes around.
    ///
    /// # Safety
    /// `s` is the state of an open scan.
    #[inline]
    pub(crate) fn of(s: &sift_abi::HostF2Scan) -> &Self {
        unsafe { &*s.as_ptr().cast::<Self>() }
    }

    /// The pointer C takes; it may write through it, because every field is a cell.
    #[inline]
    pub(crate) fn host(&self) -> &sift_abi::HostF2Scan {
        unsafe { &*core::ptr::from_ref(self).cast() }
    }
}
crate::scan::pg_safe_fns! {
    /// The state of an open scan of an index of this access method.
    ///
    /// # Safety
    /// `scan` is such a scan.
    pub(crate) scan_state(scan: &sift_abi::HostIndexScan) -> &ScanState => {
    { &*(*scan.as_ptr().cast::<sift_pg_sys::pg::IndexScanDescData>()).opaque.cast::<ScanState>() }
    };
}
#[repr(C)]
pub(crate) struct OrderedScan {
    pub s: *mut c_void,
    pub rel: *mut c_void,
    pub snap: *mut HostSnap,
    pub plan: *const sift_pg_table::types::CPlanSnapshot,
    pub f: *const CSiftF2Rel,
    pub schema: *const CSiftColSchema,
    pub staged_px: *const c_void,
    pub rc: Option<core::ptr::NonNull<super::rescan::SiftRescanScan>>,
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
    pub mat_v: sift_pg_col::host::types::CGranuleView,
    pub cur: *mut OrderedCursor,
    pub ncur: i32,
    pub heap: *mut i32,
    pub nheap: i32,
    pub last: i32,
    pub itup_ok: bool,
    pub itup: *mut c_void,
    pub mark: COrdMark,
}

impl OrderedScan {
    #[inline]
    pub(crate) fn cursors(&self) -> &[OrderedCursor] {
        // SAFETY: `cur` holds at least `ncur` initialized `OrderedCursor` entries in `pcx`.
        unsafe { sift_pg_base::guard::opt_slice(self.cur, self.ncur.max(0) as usize) }
    }

    #[inline]
    pub(crate) fn cursors_mut(&mut self) -> &mut [OrderedCursor] {
        // SAFETY: `cur` holds at least `ncur` initialized `OrderedCursor` entries in `pcx`.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.cur, self.ncur.max(0) as usize) }
    }

    #[inline]
    pub(crate) fn plan_nparts(&self, part_idx: i32) -> i32 {
        // SAFETY: `plan` is either null or a valid `CPlanSnapshot` owned by the scan context.
        let Some(plan) = (unsafe {
            crate::views::PlanView::from_optional(
                self.plan.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
            )
        }) else {
            return 0;
        };
        plan.partition_nparts(part_idx as usize) as i32
    }

    #[inline]
    pub(crate) fn max_inputs(&self) -> i32 {
        let mut best = 1i32;
        for i in self.plo..=self.phi {
            best = best.max(self.plan_nparts(i) + 1);
        }
        best
    }
}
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
#[repr(C)]
pub(crate) struct RowBound {
    pub op: u32,
    pub n: i32,
    pub vals: [sift_pg_f2_storage::storage::meta::key_enc::SiftKeyValC; 8],
}
const _: () = {
    assert!(size_of::<RowBound>() == 328);
    assert!(offset_of!(RowBound, vals) == 8);
};

const _: () = {
    use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
    assert!(offset_of!(CSiftAggSpec, keys) == 96);
    assert!(offset_of!(CSiftAggSpec, calls) == 112);
    assert!(offset_of!(CSiftAggSpec, sets) == 128);
    assert!(offset_of!(CSiftAggSpec, vqual) == 6880);
    assert!(offset_of!(CSiftAggSpec, vqual_prune_n) == 6888);
    assert!(offset_of!(CSiftAggSpec, nderive) == 6928);
    assert!(offset_of!(CSiftAggSpec, derive) == 6936);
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
    use sift_pg_table::types::CSiftStoreScanOpts;
    assert!(offset_of!(CSiftStoreScanOpts, plan) == 152);
    assert!(offset_of!(CSiftStoreScanOpts, emit_maybe) == 162);
    use sift_pg_agg_exec::abi::vec::CSiftBatchSel;
    assert!(offset_of!(CSiftBatchSel, n_raw) == 4368);
    assert!(offset_of!(CSiftBatchSel, n_active) == 4370);
    assert!(offset_of!(CSiftBatchSel, all_active) == 4372);
};

pub(crate) type PartPin = core::ptr::NonNull<CSiftF2PartPin>;
