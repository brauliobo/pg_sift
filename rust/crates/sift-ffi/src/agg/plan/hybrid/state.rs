//! Rust-owned execution state and C-ABI mirrors for Sift Hybrid Scan & Aggregate,
//! attached to `HybShell.rs` in `src/host_pg/agg_plan_leaf_hybrid.c`.

use core::ffi::{c_char, c_int, c_void};
use std::collections::HashSet;

use sift_host::SiftError;

use crate::agg::plan::hybrid::sel::SiftGranuleSelC;
use crate::agg::plan::s1::host::{S1Io, s1_exec, s1_exec_6};
use crate::agg1_exec_ffi::par_derive::CColView;
use crate::flip7_core_root::col_abi::{SiftColPred, SiftColValue};

use crate::agg::plan::hybrid::bitmask::{
    CHybridParHdr, CHybridParTotals, CSiftMatchKeys, CSiftPageMatch,
};
use crate::agg::plan::hybrid::exec::{HybridChunkBuf, POINT_BATCH};

pub(crate) const SIFT_NHYBE: usize = 8;
pub(crate) const SIFT_HYB_HOST_TABLE: u32 = 1;
pub(crate) const SIFT_HYB_COL_TO_BM25: u32 = 1;
pub(crate) const SIFT_HYB_BM25_TO_COL: u32 = 2;
pub(crate) const SIFT_HYB_ADAPTIVE: u32 = 3;
pub(crate) const SIFT_HYB_OR: u32 = 4;

pub(crate) const HC_VAR: u8 = 0;
pub(crate) const HC_CTID: u8 = 1;
pub(crate) const HC_SCORE: u8 = 2;

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::INVALID_DSA_POINTER;

/// C-ABI mirror of `SiftHybridStats` (`src/agg/hybrid/hybrid.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftHybridStats {
    pub dir: u32,
    pub host: u32,
    pub chunks: u64,
    pub bridge_tids: u64,
    pub pages_exact: u64,
    pub pages_lossy: u64,
    pub granules_seen: u64,
    pub granules_skipped: u64,
    pub granules_empty: u64,
    pub granules_all: u64,
    pub granules_sparse_sel: u64,
    pub granules_sparse_excl: u64,
    pub granules_dense: u64,
    pub rows_probed: u64,
    pub rows_emitted: u64,
    pub bridge_rejects: u64,
    pub lossy_rechecks: u64,
    pub zero_heap_rows: u64,
    pub heap_verifies: u64,
    pub peak_bytes: usize,
    pub point: bool,
    pub empty: bool,
}

/// C-ABI mirror of `SiftHybridBatch` (`src/agg/hybrid/hybrid.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridBatch {
    pub tid: *const u64,
    pub live: *const u64,
    pub score: *const f32,
    pub maybe: *const u64,
    pub n: c_int,
    pub part_slot: u16,
    pub local_g: u32,
    pub exact_vis: bool,
    pub vm_trusted: *const c_void,
    pub vm_arg: *mut c_void,
    pub cols: *const c_void,
    pub sel: *const SiftGranuleSelC,
}

/// C-ABI mirror of `SiftHybridScan` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridScan {
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub snap: *mut c_void,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub ext_preds: *const SiftColPred,
    pub n_ext_preds: c_int,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub bridge: *const c_void,
    pub granules_seen: *mut u64,
    pub granules_skipped: *mut u64,
    pub parts_skipped: *mut u64,
    pub heap_decide: bool,
    pub quals: *const c_void,
}

/// C-ABI mirror of `SiftAggFoldCol` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFoldCol {
    pub attno: c_int,
    pub leaf: c_int,
    pub cls: u32,
    pub scale: c_int,
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct HybridCol {
    pub kind: u8,
    pub attno: i32,
    pub typid: u32,
    pub scale: i32,
    pub leaf: i32,
}

pub(crate) struct RustHybExt {
    pub kind: i32,
    pub fold: bool,
    pub leaf: i32,
    pub has_arrlen: bool,
    pub collid: u32,
    pub akind: u64,
    pub op: i32,
    pub rhs_state: u64,
    pub rhs_typid: u32,
    pub preds: Vec<SiftColPred>,
    pub vals: Box<[[SiftColValue; 2]; 2]>,
    pub iin_vals: Vec<SiftColValue>,
}

pub(crate) struct PointColBuf {
    pub attno: i32,
    pub scale: i32,
    pub typid: u32,
    pub i: Box<[i64; POINT_BATCH]>,
    pub f: Box<[f64; POINT_BATCH]>,
    pub s: Box<[*const u8; POINT_BATCH]>,
    pub slen: Box<[u32; POINT_BATCH]>,
    pub isnull: Box<[u8; POINT_BATCH]>,
    pub tag: Box<[u8; POINT_BATCH]>,
}

#[derive(Default)]
pub(crate) struct RustHybPar {
    pub hdr: *mut CHybridParHdr,
    pub agg_hdr: u64,
    pub run: u64,
    pub dir_buf: u64,
    pub dir_len: usize,
    pub dir_dp: u64,
    pub n_units: u32,
    pub blk_step: u32,
    pub nblocks: u32,
    pub published: bool,
    pub have_total: bool,
    pub escalated: bool,
    pub totals: CHybridParTotals,
    pub strategy: u32,
    pub par_workers: i32,
    pub mcx: u64,
}

/// Complete Rust-owned execution state for both `Sift Hybrid Scan` and `Sift Hybrid Aggregate`.
pub(crate) struct RustHybState {
    // Shell pointers refreshed from `HybShell`
    pub cs: u64,
    pub estate: u64,
    pub snap: u64,
    pub es_query_cxt: u64,
    pub vis_ptr: u64,
    pub par_ptr: u64,
    pub matches_ptr: u64,
    pub pm_ptr: u64,
    pub out_tid_ptr: u64,
    pub scan_slot: u64,
    pub tuple_cx: u64,
    pub scanrelid: u32,

    // Plan metadata
    pub dir: u32,
    pub host: u32,
    pub text_oid: u32,
    pub store_oid: u32,
    pub k: i64,
    pub ranked: bool,
    pub plan_ranked: bool,
    pub ties: bool,
    pub scored: bool,
    pub covered: bool,
    pub residual: bool,
    pub adaptive: bool,
    pub is_table: bool,
    pub est: [f64; SIFT_NHYBE],

    // Opened PG handles & compiled expressions
    pub heap: u64,
    pub text_index: u64,
    pub store_index: u64,
    pub ops: u64,
    pub tsch_att_first: *const c_int,
    pub queries: Vec<u64>,
    pub pushed_quals: u64,
    pub priced_quals: u64,
    pub scan_tlist: u64,
    pub heap_quals: u64,
    pub residual_state: u64,
    pub exists_state: u64,
    pub nexists: i32,
    pub hints_taken: i32,
    pub hints_exact: bool,
    pub qual_econtext: u64,
    pub rt_econtext: u64,
    pub heapslot: u64,
    pub cxt: u64,
    pub chunk_cxt: u64,
    pub table_quals: u64,

    // Scan keys & extended quals
    pub keys: u64,
    pub rtkeys: u64,
    pub nkeys: i32,
    pub nrt: i32,
    pub sizeof_scankey: usize,
    pub hint_keys: u64,
    pub hint_rtkeys: u64,
    pub nhint: i32,
    pub nhrt: i32,
    pub hint_caps: Vec<i32>,
    pub scan_keys: u64,
    pub nscan: i32,
    pub key_scale: f64,
    pub exts: Vec<Box<RustHybExt>>,
    pub ext_preds: Vec<SiftColPred>,

    // Output / store column mapping
    pub cols: Vec<HybridCol>,
    pub leaves: Vec<c_int>,
    pub scan_columns: bool,

    // Runtime execution state
    pub started: bool,
    pub exact_quals: bool,
    pub resolved: bool,
    pub heap_decide: bool,
    pub fetch_heap: bool,
    pub empty: bool,
    pub point: bool,
    pub vis_open: bool,
    pub has_par_scan: bool,
    pub par_b_only: bool,
    pub shared_dir: u64,

    pub ist: u64,
    pub bound_queries: Vec<u64>,
    pub plan: u64,
    pub rank: u64,
    pub run: u64,
    pub fetched: bool,
    pub fetched_tid: u64,

    // Stats & OR state
    pub granules_seen: u64,
    pub granules_skipped: u64,
    pub parts_skipped: u64,
    pub point_verifies: u64,
    pub stats: CSiftHybridStats,
    pub or_rows: u64,
    pub or_slot: u64,
    pub or_taken: HashSet<u64>,
    pub or_taken_max: usize,
    pub or_overflow: bool,
    pub or_col_empty: bool,
    pub or_matches: bool,

    // Hybrid Scan chunk buffer
    pub chunk_buf: HybridChunkBuf,

    // Hybrid Aggregate state
    pub spec: u64,
    pub group_desc: u64,
    pub ngroup: i32,
    pub gcx: u64,
    pub batch_cx: u64,
    pub group: u64,
    pub fold: u64,
    pub ran: bool,
    pub reads_score: bool,
    pub point_rows: bool,
    pub recheck_all: bool,
    pub point_cols: Vec<PointColBuf>,
    pub point_views: Vec<CColView>,
    pub a_stats: CSiftHybridStats,
    pub agg_it: u64,
    pub agg_pm_word: c_int,
    pub agg_par: Option<RustHybPar>,
    pub par_bound: bool,
    pub par_empty: bool,
    pub par_range_done: bool,
    pub par_blk_lo: u32,
    pub par_blk_hi: u32,
}

impl Default for RustHybState {
    fn default() -> Self {
        Self {
            cs: 0,
            estate: 0,
            snap: 0,
            es_query_cxt: 0,
            vis_ptr: 0,
            par_ptr: 0,
            matches_ptr: 0,
            pm_ptr: 0,
            out_tid_ptr: 0,
            scan_slot: 0,
            tuple_cx: 0,
            scanrelid: 0,
            dir: 0,
            host: 0,
            text_oid: 0,
            store_oid: 0,
            k: 0,
            ranked: false,
            plan_ranked: false,
            ties: false,
            scored: false,
            covered: false,
            residual: false,
            adaptive: false,
            is_table: false,
            est: [0.0; SIFT_NHYBE],
            heap: 0,
            text_index: 0,
            store_index: 0,
            ops: 0,
            tsch_att_first: core::ptr::null(),
            queries: Vec::new(),
            pushed_quals: 0,
            priced_quals: 0,
            scan_tlist: 0,
            heap_quals: 0,
            residual_state: 0,
            exists_state: 0,
            nexists: 0,
            hints_taken: 0,
            hints_exact: false,
            qual_econtext: 0,
            rt_econtext: 0,
            heapslot: 0,
            cxt: 0,
            chunk_cxt: 0,
            table_quals: 0,
            keys: 0,
            rtkeys: 0,
            nkeys: 0,
            nrt: 0,
            sizeof_scankey: 0,
            hint_keys: 0,
            hint_rtkeys: 0,
            nhint: 0,
            nhrt: 0,
            hint_caps: Vec::new(),
            scan_keys: 0,
            nscan: 0,
            key_scale: 1.0,
            exts: Vec::new(),
            ext_preds: Vec::new(),
            cols: Vec::new(),
            leaves: Vec::new(),
            scan_columns: false,
            started: false,
            exact_quals: true,
            resolved: false,
            heap_decide: true,
            fetch_heap: false,
            empty: false,
            point: false,
            vis_open: false,
            has_par_scan: false,
            par_b_only: false,
            shared_dir: 0,
            ist: 0,
            bound_queries: Vec::new(),
            plan: 0,
            rank: 0,
            run: 0,
            fetched: false,
            fetched_tid: 0,
            granules_seen: 0,
            granules_skipped: 0,
            parts_skipped: 0,
            point_verifies: 0,
            stats: CSiftHybridStats::default(),
            or_rows: 0,
            or_slot: 0,
            or_taken: HashSet::new(),
            or_taken_max: 0,
            or_overflow: false,
            or_col_empty: false,
            or_matches: false,
            chunk_buf: HybridChunkBuf::default(),
            spec: 0,
            group_desc: 0,
            ngroup: 0,
            gcx: 0,
            batch_cx: 0,
            group: 0,
            fold: 0,
            ran: false,
            reads_score: false,
            point_rows: false,
            recheck_all: false,
            point_cols: Vec::new(),
            point_views: Vec::new(),
            a_stats: CSiftHybridStats::default(),
            agg_it: 0,
            agg_pm_word: 0,
            agg_par: None,
            par_bound: false,
            par_empty: false,
            par_range_done: false,
            par_blk_lo: 0,
            par_blk_hi: 0,
        }
    }
}

/// Drops a boxed `RustHybState` (invoked by PG `MemoryContextCallback`).
///
/// # Safety
/// `ptr` must be null or returned by `Box::into_raw(Box::new(RustHybState::default()))`.
pub(crate) unsafe extern "C" fn hyb_state_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: reclaims `Box<RustHybState>` owned by `HybShell`.
        let _ = unsafe { Box::from_raw(ptr.cast::<RustHybState>()) };
    }
}

/// Fetches the 24-word snapshot of `HybShell` pointers and returns `(sh->rs, p)`.
pub(crate) fn hyb_shell_ptrs(sh: u64) -> Result<(*mut RustHybState, [u64; 24]), SiftError> {
    let mut p = [0u64; 24];
    let rs = s1_exec_6(50, [sh, p.as_mut_ptr() as usize as u64, 0, 0, 0, 0], 0, 0)?[0];
    Ok((rs as usize as *mut RustHybState, p))
}

/// Returns the `*mut RustHybState` attached to `HybShell`.
pub(crate) fn hyb_state_ptr(sh: u64) -> Result<*mut RustHybState, SiftError> {
    let (ptr, _) = hyb_shell_ptrs(sh)?;
    if ptr.is_null() {
        return Err(SiftError::InvalidParam {
            msg: "sift: hybrid state not initialized".into(),
        });
    }
    Ok(ptr)
}

/// Allocates and attaches a fresh `RustHybState` to `HybShell`.
pub(crate) fn hyb_state_attach(
    sh: u64,
    estate: u64,
) -> Result<(*mut RustHybState, [u64; 24]), SiftError> {
    let (_, p) = hyb_shell_ptrs(sh)?;
    let mut st = Box::new(RustHybState::default());
    st.cs = p[1];
    st.estate = p[3];
    st.es_query_cxt = p[7];
    st.vis_ptr = p[8];
    st.par_ptr = p[9];
    st.matches_ptr = p[10];
    st.pm_ptr = p[11];
    st.out_tid_ptr = p[13];
    st.scan_slot = p[14];
    st.tuple_cx = p[18];
    st.snap = p[22];
    st.scanrelid = (p[23] & 0xffff_ffff) as u32;
    let raw = Box::into_raw(st);
    let _ = s1_exec_6(
        50,
        [
            sh,
            raw as usize as u64,
            estate,
            hyb_state_drop as *const () as usize as u64,
            0,
            0,
        ],
        1,
        0,
    )?;
    Ok((raw, p))
}

/// Detaches and drops `RustHybState` on `HybShell`.
pub(crate) fn hyb_state_detach(sh: u64) -> Result<(), SiftError> {
    let _ = s1_exec_6(50, [sh, 0, 0, 0, 0, 0], 1, 0)?;
    Ok(())
}

/// Returns `*mut CSiftMatchKeys` from `HybShell` (`sh->matches`).
///
/// # Safety
/// `ptr` must be valid.
#[inline]
pub(crate) unsafe fn hyb_matches_ptr(ptr: *mut RustHybState) -> *mut CSiftMatchKeys {
    // SAFETY: `ptr` is valid and `matches_ptr` points to `sh->matches`.
    unsafe { (*ptr).matches_ptr as usize as *mut CSiftMatchKeys }
}

/// Returns `*mut CSiftPageMatch` from `HybShell` (`sh->pm`).
///
/// # Safety
/// `ptr` must be valid.
#[inline]
pub(crate) unsafe fn hyb_pm_ptr(ptr: *mut RustHybState) -> *mut CSiftPageMatch {
    // SAFETY: `ptr` is valid and `pm_ptr` points to `sh->pm`.
    unsafe { (*ptr).pm_ptr as usize as *mut CSiftPageMatch }
}

/// Reads current `SiftHybridStats` from a live `SiftHybridRun *`.
pub(crate) fn hyb_run_stats(sh: u64, run: u64) -> Result<CSiftHybridStats, SiftError> {
    let p = s1_exec_6(50, [sh, 21, run, 0, 0, 0], 29, 0)?[0] as usize as *const CSiftHybridStats;
    // SAFETY: `p` points to `&run->stats`.
    Ok(unsafe { *p })
}

/// Returns whether `plan` needs heap recheck (`sift_plan_recheck_needed`).
pub(crate) fn hyb_plan_recheck_needed(plan: u64) -> bool {
    if plan == 0 {
        return false;
    }
    // SAFETY: `plan` is a valid `SiftPlan *`.
    unsafe { crate::bm25::phrase_api::sift_plan_recheck_needed(plan as usize as *const _) }
}

/// Helper to emit `ExplainPropertyText`.
pub(crate) fn hyb_explain_text(
    es: u64,
    label: &core::ffi::CStr,
    val: *const c_char,
) -> Result<(), SiftError> {
    let _ = s1_exec_6(
        50,
        [
            es,
            30,
            0,
            label.as_ptr() as usize as u64,
            val as usize as u64,
            0,
        ],
        28,
        0,
    )?;
    Ok(())
}

/// Helper to emit `ExplainPropertyInteger`.
pub(crate) fn hyb_explain_int(
    es: u64,
    label: &core::ffi::CStr,
    unit: Option<&core::ffi::CStr>,
    val: i64,
) -> Result<(), SiftError> {
    let up = unit.map_or(0, |u| u.as_ptr() as usize as u64);
    let _ = s1_exec_6(
        50,
        [es, 30, 1, label.as_ptr() as usize as u64, val as u64, up],
        28,
        0,
    )?;
    Ok(())
}

/// Helper to emit `ExplainPropertyBool`.
pub(crate) fn hyb_explain_bool(
    es: u64,
    label: &core::ffi::CStr,
    val: bool,
) -> Result<(), SiftError> {
    let _ = s1_exec_6(
        50,
        [es, 30, 2, label.as_ptr() as usize as u64, u64::from(val), 0],
        28,
        0,
    )?;
    Ok(())
}

/// Queries the estimated document count for a hybrid BM25 plan.
#[inline]
pub(crate) fn hyb_plan_docs(sh: u64, plan: u64) -> Result<f64, SiftError> {
    if plan == 0 {
        return Ok(0.0);
    }
    let mut io = S1Io {
        a: [sh, 17, plan, 0, 0, 0],
        i: [29, 0, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut io)?;
    Ok(io.f[0])
}

/// Applies host/table/exact-quals flags on a hybrid scan shell.
#[inline]
pub(crate) fn hyb_set_host_quals(
    sh: u64,
    host: u32,
    is_table: bool,
    exact_quals: bool,
) -> Result<(), SiftError> {
    let _ = s1_exec_6(
        50,
        [
            sh,
            7,
            u64::from(host),
            u64::from(is_table),
            u64::from(exact_quals),
            0,
        ],
        28,
        0,
    )?;
    Ok(())
}

/// Computes `sift_u64set_cap_from_work_mem(4, 1024)`.
#[inline]
pub(crate) fn hyb_or_taken_max(work_mem_kb: i64) -> usize {
    let bytes = (work_mem_kb.max(1) as u64) * 1024 / 4;
    (bytes / 16).clamp(1024, 1 << 24) as usize
}

/// Runs the shared OR-mode store scan and opens the BM25 rest iterator/ranker.
pub(crate) fn hyb_start_or_tail(
    sh: u64,
    ptr: *mut RustHybState,
    or_col_empty: bool,
    for_agg: bool,
) -> Result<(), SiftError> {
    if !or_col_empty {
        let _ = s1_exec_6(50, [sh, 0, 0, 3, u64::from(for_agg), 0], 16, 0)?;
    }
    crate::agg::plan::hybrid::store::hybrid_unscored_plan(sh)?;
    // SAFETY: short-lived read.
    let plan2 = unsafe { (*ptr).plan };
    if hyb_plan_recheck_needed(plan2) {
        let rk = s1_exec_6(50, [sh, plan2, 0, 3, 0, 0], 11, 0)?[0];
        // SAFETY: short-lived write.
        unsafe { (*ptr).rank = rk };
    } else {
        let it = s1_exec_6(50, [sh, plan2, 0, 0, 0, 0], 12, 0)?[0];
        // SAFETY: short-lived write.
        unsafe {
            if for_agg {
                (*ptr).agg_it = it;
                (*ptr).agg_pm_word = sift_planner::r3_hybrid::SIFT_OFFMASK_WORDS as c_int;
            } else {
                (*hyb_matches_ptr(ptr)).it = it as usize as *mut c_void;
            }
        }
    }
    Ok(())
}
