use crate::hooks;
use crate::plan::hybrid::bitmask::{CHybridParHdr, CHybridParTotals, CSiftMatchKeys};
use crate::plan::hybrid::exec::{HybridChunkBuf, POINT_BATCH};
use core::ffi::{c_char, c_int, c_void};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_derive::CColView;
pub use sift_pg_agg_exec::abi::spec::{CSiftAggFoldCol, CSiftHybridScan};
use sift_pg_bm25::eval_abi::CSiftPageMatch;
use sift_pg_core::sys::root::col::abi::{SiftColPred, SiftColValue};
use std::collections::HashSet;
pub const SIFT_NHYBE: usize = 8;
pub const SIFT_HYB_HOST_TABLE: u32 = 1;
pub use sift_planner::hybrid_scan::{SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25};
pub const SIFT_HYB_ADAPTIVE: u32 = 3;
pub const SIFT_HYB_OR: u32 = 4;
pub const HC_VAR: u8 = 0;
pub const HC_CTID: u8 = 1;
pub const HC_SCORE: u8 = 2;
pub use crate::abi::consts::INVALID_DSA_POINTER;
/// C-ABI mirror of `SiftHybridStats` (`src/agg/planning.h`).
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
pub use sift_pg_agg_abi::sys::hybrid_driver::CSiftHybridBatch;
/// C-ABI mirror of `SiftHybridScan` (`src/core/store/ops.h`).
/// C-ABI mirror of `SiftAggFoldCol` (`src/agg/engine.h`).
#[derive(Copy, Clone, Debug, Default)]
pub struct HybridCol {
    pub kind: u8,
    pub attno: i32,
    pub typid: u32,
    pub scale: i32,
    pub leaf: i32,
}
#[derive(Debug)]
pub struct RustHybExt {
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
#[derive(Debug)]
pub struct PointColBuf {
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
#[derive(Default, Debug)]
pub struct RustHybPar {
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
#[derive(Debug)]
pub struct RustHybState {
    pub cs: u64,
    pub estate: u64,
    pub snap: *mut sift_abi::PgNode,
    pub es_query_cxt: *mut sift_abi::PgNode,
    pub vis_ptr: *mut sift_abi::PgNode,
    pub par_ptr: u64,
    pub matches_ptr: *mut CSiftMatchKeys,
    pub pm_ptr: u64,
    pub out_tid_ptr: u64,
    pub scan_slot: *mut sift_abi::PgNode,
    pub tuple_cx: *mut sift_abi::PgNode,
    pub scanrelid: u32,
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
    pub heap: u64,
    pub text_index: u64,
    pub store_index: u64,
    pub ops: u64,
    pub tsch_att_first: *const c_int,
    pub queries: Vec<*mut sift_abi::PgNode>,
    pub pushed_quals: u64,
    pub priced_quals: *mut sift_abi::PgNode,
    pub scan_tlist: *mut sift_abi::PgNode,
    pub heap_quals: *mut sift_abi::PgNode,
    pub residual_state: u64,
    pub exists_state: u64,
    pub nexists: i32,
    pub hints_taken: i32,
    pub hints_exact: bool,
    pub qual_econtext: *mut sift_abi::PgNode,
    pub rt_econtext: *mut sift_abi::PgNode,
    pub heapslot: *mut sift_abi::PgNode,
    pub cxt: u64,
    pub chunk_cxt: *mut sift_abi::PgNode,
    pub table_quals: *mut sift_abi::PgNode,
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
    pub scan_keys: *mut sift_abi::PgNode,
    pub nscan: i32,
    pub key_scale: f64,
    pub exts: Vec<Box<RustHybExt>>,
    pub ext_preds: Vec<SiftColPred>,
    pub cols: Vec<HybridCol>,
    pub leaves: Vec<c_int>,
    pub scan_columns: bool,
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
    pub ist: *mut sift_abi::PgNode,
    pub bound_queries: Vec<*mut sift_abi::PgNode>,
    pub plan: u64,
    pub rank: u64,
    pub run: u64,
    pub fetched: bool,
    pub fetched_tid: u64,
    pub granules_seen: u64,
    pub granules_skipped: u64,
    pub parts_skipped: u64,
    pub point_verifies: u64,
    pub stats: CSiftHybridStats,
    pub or_rows: *mut sift_abi::PgNode,
    pub or_slot: *mut sift_abi::PgNode,
    pub or_taken: HashSet<u64>,
    pub or_taken_max: usize,
    pub or_overflow: bool,
    pub or_col_empty: bool,
    pub or_matches: bool,
    pub chunk_buf: HybridChunkBuf,
    pub spec: u64,
    pub group_desc: u64,
    pub ngroup: i32,
    pub gcx: *mut sift_abi::PgNode,
    pub batch_cx: *mut sift_abi::PgNode,
    pub group: *mut sift_abi::PgNode,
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
            snap: core::ptr::null_mut(),
            es_query_cxt: core::ptr::null_mut(),
            vis_ptr: core::ptr::null_mut(),
            par_ptr: 0,
            matches_ptr: core::ptr::null_mut(),
            pm_ptr: 0,
            out_tid_ptr: 0,
            scan_slot: core::ptr::null_mut(),
            tuple_cx: core::ptr::null_mut(),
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
            priced_quals: core::ptr::null_mut(),
            scan_tlist: core::ptr::null_mut(),
            heap_quals: core::ptr::null_mut(),
            residual_state: 0,
            exists_state: 0,
            nexists: 0,
            hints_taken: 0,
            hints_exact: false,
            qual_econtext: core::ptr::null_mut(),
            rt_econtext: core::ptr::null_mut(),
            heapslot: core::ptr::null_mut(),
            cxt: 0,
            chunk_cxt: core::ptr::null_mut(),
            table_quals: core::ptr::null_mut(),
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
            scan_keys: core::ptr::null_mut(),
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
            ist: core::ptr::null_mut(),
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
            or_rows: core::ptr::null_mut(),
            or_slot: core::ptr::null_mut(),
            or_taken: HashSet::new(),
            or_taken_max: 0,
            or_overflow: false,
            or_col_empty: false,
            or_matches: false,
            chunk_buf: HybridChunkBuf::default(),
            spec: 0,
            group_desc: 0,
            ngroup: 0,
            gcx: core::ptr::null_mut(),
            batch_cx: core::ptr::null_mut(),
            group: core::ptr::null_mut(),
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
pub unsafe extern "C" fn hyb_state_drop(ptr: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(ptr.cast::<RustHybState>()) };
}
pub fn hyb_shell_ptrs(
    sh: *mut sift_abi::PgNode,
) -> Result<(*mut RustHybState, [u64; 24]), SiftError> {
    let mut p = [0u64; 24];
    let rs = crate::plan::s1::hybrid::exec::shell_pointers(sh, p.as_mut_ptr().cast())?;
    Ok((rs.cast::<RustHybState>(), p))
}
pub fn hyb_state_ptr(sh: *mut sift_abi::PgNode) -> Result<*mut RustHybState, SiftError> {
    let (ptr, _) = hyb_shell_ptrs(sh)?;
    if ptr.is_null() {
        return Err(SiftError::invalid("sift: hybrid state not initialized"));
    }
    Ok(ptr)
}
pub fn hyb_state_attach(
    sh: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgNode,
) -> Result<(*mut RustHybState, [u64; 24]), SiftError> {
    let (_, p) = hyb_shell_ptrs(sh)?;
    let mut st = Box::new(RustHybState::default());
    st.cs = p[1];
    st.estate = p[3];
    st.es_query_cxt = p[7] as usize as *mut sift_abi::PgNode;
    st.vis_ptr = p[8] as usize as *mut sift_abi::PgNode;
    st.par_ptr = p[9];
    st.matches_ptr = p[10] as usize as *mut CSiftMatchKeys;
    st.pm_ptr = p[11];
    st.out_tid_ptr = p[13];
    st.scan_slot = p[14] as usize as *mut sift_abi::PgNode;
    st.tuple_cx = p[18] as usize as *mut sift_abi::PgNode;
    st.snap = p[22] as usize as *mut sift_abi::PgNode;
    st.scanrelid = (p[23] & 0xffff_ffff) as u32;
    let raw = Box::into_raw(st);
    let _ = crate::plan::s1::hybrid::exec::attach_state(
        sh,
        raw.cast(),
        estate,
        (hyb_state_drop as *const ()).cast_mut().cast(),
    )?;
    Ok((raw, p))
}
pub fn hyb_state_detach(sh: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let _ = crate::plan::s1::hybrid::exec::attach_state(
        sh,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    Ok(())
}
pub fn hyb_run_stats(run: u64) -> Result<CSiftHybridStats, SiftError> {
    let p = crate::plan::s1::hybrid::exec::hybrid_stats(run as usize as *mut sift_abi::PgNode)?
        .cast::<CSiftHybridStats>();
    Ok(unsafe { *p })
}
pub fn hyb_plan_recheck_needed(plan: u64) -> bool {
    if plan == 0 {
        return false;
    }
    unsafe { hooks::sift_plan_recheck_needed(plan as usize as *const _) }
}
pub fn hyb_explain_text(
    es: *mut sift_abi::PgNode,
    label: &core::ffi::CStr,
    val: *const c_char,
) -> Result<(), SiftError> {
    let _ = crate::plan::s1::hybrid::exec::explain_text(
        es,
        label.as_ptr().cast_mut().cast(),
        val.cast_mut().cast(),
    )?;
    Ok(())
}
pub fn hyb_explain_int(
    es: *mut sift_abi::PgNode,
    label: &core::ffi::CStr,
    unit: Option<&core::ffi::CStr>,
    val: i64,
) -> Result<(), SiftError> {
    let up = unit.map_or(core::ptr::null_mut::<sift_abi::PgNode>(), |u| {
        u.as_ptr().cast_mut().cast()
    });
    let _ = crate::plan::s1::hybrid::exec::join_exec(
        es,
        label.as_ptr().cast_mut().cast(),
        val as u64,
        up.cast(),
    )?;
    Ok(())
}
pub fn hyb_explain_bool(
    es: *mut sift_abi::PgNode,
    label: &core::ffi::CStr,
    val: bool,
) -> Result<(), SiftError> {
    let _ = crate::plan::s1::hybrid::exec::put_group_value(
        es,
        label.as_ptr().cast_mut().cast(),
        u64::from(val),
    )?;
    Ok(())
}
#[inline]
pub fn hyb_plan_docs(plan: *mut sift_abi::PgNode) -> Result<f64, SiftError> {
    if plan.is_null() {
        return Ok(0.0);
    }
    let mut io_f: [f64; 4] = [0.0; 4];
    crate::plan::s1::hybrid::exec::plan_docs(plan, &mut io_f)?;
    Ok(io_f[0])
}
#[inline]
pub fn hyb_set_host_quals(
    sh: *mut sift_abi::PgNode,
    host: u32,
    is_table: bool,
    exact_quals: bool,
) -> Result<(), SiftError> {
    let _ = crate::plan::s1::hybrid::exec::bind_store_host(
        sh,
        u64::from(host),
        u64::from(is_table),
        u64::from(exact_quals),
    )?;
    Ok(())
}
#[inline]
pub fn hyb_or_taken_max(work_mem_kb: i64) -> usize {
    let bytes = (work_mem_kb.max(1) as u64) * 1024 / 4;
    (bytes / 16).clamp(1024, 1 << 24) as usize
}
pub fn hyb_start_or_tail(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    or_col_empty: bool,
    for_agg: bool,
) -> Result<(), SiftError> {
    unsafe {
        if !or_col_empty {
            let _ = crate::plan::s1::hybrid::exec::scan_store_quals(sh, u64::from(for_agg))?;
        }
        crate::plan::hybrid::store::hybrid_unscored_plan(sh)?;
        let plan2 = (*ptr).plan;
        if hyb_plan_recheck_needed(plan2) {
            let rk = crate::plan::s1::hybrid::exec::rank_begin(sh, plan2, 0, 3, 0)?;
            (*ptr).rank = rk;
        } else {
            let it = crate::plan::s1::hybrid::exec::iter_begin(sh, plan2, 0)?;
            if for_agg {
                (*ptr).agg_it = (it) as usize as u64;
                (*ptr).agg_pm_word = sift_planner::hybrid_scan::SIFT_OFFMASK_WORDS as i32;
            } else {
                (*hyb_matches_ptr(&*ptr)).it = it.cast();
            }
        }
        Ok(())
    }
}
pub fn hyb_matches_ptr(ptr: &RustHybState) -> *mut CSiftMatchKeys {
    ptr.matches_ptr
}
pub fn hyb_pm_ptr(ptr: &RustHybState) -> *mut CSiftPageMatch {
    ptr.pm_ptr as usize as *mut CSiftPageMatch
}
