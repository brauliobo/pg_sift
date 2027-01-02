use crate::hooks;
use crate::pg::NodeOpt;
use crate::plan::hybrid::bitmask::{CHybridParHdr, CHybridParTotals, CSiftMatchKeys};
use crate::plan::hybrid::exec::{HybridChunkBuf, POINT_BATCH};
use crate::plan::s1::hybrid::exec;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostSlot, HostSnap, PgList, PgNode, handles};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_derive::CColView;
pub use sift_pg_agg_exec::abi::spec::{CSiftAggFoldCol, CSiftHybridScan};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::zero::FromZeros;
use sift_pg_bm25::eval_abi::CSiftPageMatch;
use sift_pg_core::sys::root::col::abi::{SiftColPred, SiftColValue};
use sift_pg_sys::pg;
pub use sift_plan_ir::hybrid_state_abi_types::{
    CSiftHybridStats, HC_CTID, HC_SCORE, HC_VAR, HybridCol, SIFT_HYB_HOST_TABLE, SIFT_HYB_OR, SIFT_NHYBE,
};
#[repr(C)]
pub(crate) struct HybridRun {
    pub direction: i32,
    pub hybrid_store: *const sift_pg_agg_exec::abi::spec::CSiftHybridStore,
    pub memory: *mut HostMemCtx,
    pub budget_bytes: usize,
    pub bridge: *mut (),
    pub stats: CSiftHybridStats,
    pub vis_exact: bool,
    pub quals_exact: bool,
    pub heap_zero: bool,
    pub keep_scores: bool,
    pub hits_per_chunk: u64,
    pub row_limit: i64,
    pub heap: Option<sift_pg_agg_abi::sys::hybrid_driver::SiftHybridHeapCheck>,
    pub batch: Option<sift_pg_agg_abi::sys::hybrid_driver::SiftHybridBatchCheck>,
    pub check: *mut (),
}
use sift_planner::hybrid_scan::{INVALID_BLOCK_NUMBER, SIFT_OFFMASK_WORDS, hybrid_match_page_next};
pub use sift_planner::hybrid_scan::{SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25};
use std::collections::HashSet;
use std::rc::Rc;
pub const SIFT_HYB_ADAPTIVE: u32 = 3;
pub use crate::abi::consts::INVALID_DSA_POINTER;
pub use sift_pg_agg_abi::sys::hybrid_driver::CSiftHybridBatch;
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
    pub s: Box<[Option<NonNull<u8>>; POINT_BATCH]>,
    pub slen: Box<[u32; POINT_BATCH]>,
    pub isnull: Box<[u8; POINT_BATCH]>,
    pub tag: Box<[u8; POINT_BATCH]>,
}
#[derive(Default, Debug)]
pub struct RustHybPar {
    pub hdr: Option<NonNull<CHybridParHdr>>,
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
    pub snap: Option<NonNull<HostSnap>>,
    pub es_query_cxt: Option<NonNull<HostMemCtx>>,
    pub vis_ptr: Option<NonNull<handles::SiftVis>>,
    pub par_ptr: u64,
    matches: Option<NonNull<CSiftMatchKeys>>,
    pub out_tid_ptr: u64,
    pub scan_slot: Option<NonNull<HostSlot>>,
    pub tuple_cx: Option<NonNull<HostMemCtx>>,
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
    pub tsch_att_first: Option<NonNull<c_int>>,
    pub queries: Vec<Option<NonNull<pg::ExprState>>>,
    pub pushed_quals: u64,
    pub priced_quals: Option<NonNull<PgList>>,
    pub scan_tlist: Option<NonNull<PgList>>,
    pub heap_quals: Option<NonNull<pg::ExprState>>,
    pub residual_state: u64,
    pub exists_state: u64,
    pub nexists: i32,
    pub hints_taken: i32,
    pub hints_exact: bool,
    pub qual_econtext: Option<NonNull<pg::ExprContext>>,
    pub rt_econtext: Option<NonNull<pg::ExprContext>>,
    pub heapslot: Option<NonNull<HostSlot>>,
    pub cxt: u64,
    pub chunk_cxt: Option<NonNull<HostMemCtx>>,
    pub table_quals: Option<NonNull<handles::SiftStoreQuals>>,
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
    pub scan_keys: Option<NonNull<pg::ScanKeyData>>,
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
    pub ist: Option<NonNull<handles::SiftIndexState>>,
    pub bound_queries: Vec<Option<NonNull<handles::SiftQuery>>>,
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
    pub or_rows: Option<NonNull<pg::Tuplestorestate>>,
    pub or_slot: Option<NonNull<HostSlot>>,
    pub or_taken: HashSet<u64>,
    pub or_taken_max: usize,
    pub or_overflow: bool,
    pub or_col_empty: bool,
    pub or_matches: bool,
    pub chunk_buf: HybridChunkBuf,
    pub spec: u64,
    pub group_desc: u64,
    pub ngroup: i32,
    pub gcx: Option<NonNull<HostMemCtx>>,
    pub batch_cx: Option<NonNull<HostMemCtx>>,
    pub group: Option<NonNull<sift_pg_agg_abi::group::CSiftAggGroup>>,
    pub fold: u64,
    pub ran: bool,
    pub reads_score: bool,
    pub point_rows: bool,
    pub recheck_all: bool,
    pub point_cols: Vec<PointColBuf>,
    pub point_views: Vec<CColView>,
    pub a_stats: CSiftHybridStats,
    pages: Option<AggregatePages>,
    pub agg_par: Option<RustHybPar>,
    pub par_bound: bool,
    pub par_empty: bool,
    pub par_blk_lo: u32,
    pub par_blk_hi: u32,
}
impl Default for RustHybState {
    fn default() -> Self {
        Self {
            cs: 0,
            estate: 0,
            snap: None,
            es_query_cxt: None,
            vis_ptr: None,
            par_ptr: 0,
            matches: None,
            out_tid_ptr: 0,
            scan_slot: None,
            tuple_cx: None,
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
            tsch_att_first: None,
            queries: Vec::new(),
            pushed_quals: 0,
            priced_quals: None,
            scan_tlist: None,
            heap_quals: None,
            residual_state: 0,
            exists_state: 0,
            nexists: 0,
            hints_taken: 0,
            hints_exact: false,
            qual_econtext: None,
            rt_econtext: None,
            heapslot: None,
            cxt: 0,
            chunk_cxt: None,
            table_quals: None,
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
            scan_keys: None,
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
            ist: None,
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
            or_rows: None,
            or_slot: None,
            or_taken: HashSet::new(),
            or_taken_max: 0,
            or_overflow: false,
            or_col_empty: false,
            or_matches: false,
            chunk_buf: HybridChunkBuf::default(),
            spec: 0,
            group_desc: 0,
            ngroup: 0,
            gcx: None,
            batch_cx: None,
            group: None,
            fold: 0,
            ran: false,
            reads_score: false,
            point_rows: false,
            recheck_all: false,
            point_cols: Vec::new(),
            point_views: Vec::new(),
            a_stats: CSiftHybridStats::default(),
            pages: None,
            agg_par: None,
            par_bound: false,
            par_empty: false,
            par_blk_lo: 0,
            par_blk_hi: 0,
        }
    }
}
use core::ptr::NonNull;
use sift_pg_base::pg::borrow::PgRef;

// PostgreSQL can release its owner while a scan operation is running.
struct HybridScanState {
    state: Cell<Option<Rc<RustHybState>>>,
    // Read by the iterator's range callback while the state is being updated.
    range: Cell<Option<(u32, u32)>>,
}

struct StateUpdate {
    slot: Rc<HybridScanState>,
    value: Option<Rc<RustHybState>>,
}

impl Drop for StateUpdate {
    fn drop(&mut self) {
        self.slot.state.set(self.value.take());
    }
}

impl HybridScanState {
    fn read<R>(&self, f: impl FnOnce(&RustHybState) -> R) -> Result<R, SiftError> {
        let state = self.state.take().ok_or_else(|| SiftError::invariant("hybrid state is being updated"))?;
        self.state.set(Some(Rc::clone(&state)));
        Ok(f(&state))
    }

    fn update<R>(self: Rc<Self>, f: impl FnOnce(&mut RustHybState) -> R) -> Result<R, SiftError> {
        let value = self.state.take().ok_or_else(|| SiftError::invariant("hybrid state is being updated"))?;
        let mut update = StateUpdate { slot: self, value: Some(value) };
        let state = update
            .value
            .as_mut()
            .and_then(Rc::get_mut)
            .ok_or_else(|| SiftError::invariant("hybrid state is being read"))?;
        Ok(f(state))
    }
}

#[derive(Copy, Clone, Debug)]
pub struct HybShell<'pg>(PgRef<'pg, PgNode>);

/// One BM25 iterator and its current page, from iter_begin until iter_end.
#[derive(Debug)]
struct AggregatePages {
    iter: NonNull<PgNode>,
    page: CSiftPageMatch,
    word: c_int,
}

impl AggregatePages {
    fn advance(&mut self) -> Result<bool, SiftError> {
        let out = core::ptr::from_mut(&mut self.page);
        Ok(exec::iter_next(crate::plan::join::pg::u64_p(self.iter.as_ptr()), crate::plan::join::pg::u64_p(out))? != 0)
    }

    fn next_hit(&mut self, lo: u32, hi: u32) -> Result<Option<(u64, bool)>, SiftError> {
        loop {
            if let Some(key) = hybrid_match_page_next(&mut self.page.offmask, self.page.blk, &mut self.word) {
                let off = (key & 0xffff) as usize;
                let sure =
                    !self.page.recheck || (off > 0 && self.page.sure[(off - 1) >> 6] & (1 << ((off - 1) & 63)) != 0);
                return Ok(Some((key, sure)));
            }
            if !self.advance()? || (hi != INVALID_BLOCK_NUMBER && self.page.blk >= hi) {
                return Ok(None);
            }
            if self.page.blk >= lo {
                self.word = 0;
            }
        }
    }
}

impl<'pg> HybShell<'pg> {
    pub(super) fn begin_pages(self, mode: u64) -> Result<(), SiftError> {
        let plan = self.with_state(|st| st.plan)?;
        let iter = NonNull::new(exec::iter_begin(&self, plan, mode)?.as_ptr())
            .ok_or_else(|| SiftError::invalid("sift: null aggregate iterator"))?;
        self.with_state_mut(|st| {
            st.pages = Some(AggregatePages { iter, page: FromZeros::new_zeroed(), word: SIFT_OFFMASK_WORDS as c_int })
        })
    }

    pub(super) fn end_pages(self) -> Result<(), SiftError> {
        if let Some(pages) = self.with_state_mut(|st| st.pages.take())? {
            exec::iter_end(unsafe { PgRef::from_raw(pages.iter.as_ptr()) })?;
        }
        Ok(())
    }

    pub(super) fn next_page(self) -> Result<Option<CSiftPageMatch>, SiftError> {
        self.with_state_mut(|st| {
            let Some(pages) = &mut st.pages else { return Ok(None) };
            Ok(pages.advance()?.then_some(pages.page))
        })?
    }

    pub(super) fn offer_range(self, lo: u32, hi: u32) -> Result<(), SiftError> {
        self.state()?.range.set(Some((lo, hi)));
        Ok(())
    }

    pub(super) fn claim_range(self) -> Result<Option<(u32, u32)>, SiftError> {
        Ok(self.state()?.range.take())
    }

    pub(super) fn next_hit(self, parallel: bool) -> Result<Option<(u64, bool)>, SiftError> {
        self.with_state_mut(|st| {
            let Some(pages) = &mut st.pages else { return Ok(None) };
            let (lo, hi) = if parallel { (st.par_blk_lo, st.par_blk_hi) } else { (0, INVALID_BLOCK_NUMBER) };
            pages.next_hit(lo, hi)
        })?
    }

    /// # Safety
    /// `io.subject` must identify a live PostgreSQL `HybShell` custom scan state for the duration of use.
    #[inline]
    pub(super) fn from_callback(io: &'pg crate::plan::s1::host::S1Io) -> Result<Self, SiftError> {
        unsafe { PgRef::from_raw(crate::pg::node_ptr(io.subject)) }
            .map(Self)
            .ok_or_else(|| SiftError::invalid("sift: null hybrid shell"))
    }

    #[inline]
    pub fn node(self) -> PgRef<'pg, PgNode> {
        self.0
    }

    pub fn shell_fields(self) -> Result<[u64; 24], SiftError> {
        let mut fields = [0u64; 24];
        crate::plan::s1::hybrid::exec::shell_pointers(&self, ref_node_mut(&mut fields))?;
        Ok(fields)
    }
    pub fn work_mem_kb(self) -> Result<i64, SiftError> {
        Ok(self.shell_fields()?[19] as i64)
    }
    fn state(self) -> Result<Rc<HybridScanState>, SiftError> {
        let mut fields = [0u64; 24];
        let rs = crate::plan::s1::hybrid::exec::shell_pointers(&self, ref_node_mut(&mut fields))?;
        // SAFETY: clone the registered owner before any call that can close the scan.
        unsafe { rs.as_ptr().cast::<Rc<HybridScanState>>().as_ref() }
            .cloned()
            .ok_or_else(|| SiftError::invalid("sift: hybrid state not initialized"))
    }
    pub fn with_state<R>(self, f: impl FnOnce(&RustHybState) -> R) -> Result<R, SiftError> {
        self.state()?.read(f)
    }
    pub fn with_state_mut<R>(self, f: impl FnOnce(&mut RustHybState) -> R) -> Result<R, SiftError> {
        self.state()?.update(f)
    }
    pub fn attach_state(self, estate: Option<PgRef<'_, PgNode>>) -> Result<[u64; 24], SiftError> {
        let p = self.shell_fields()?;
        let mut st = RustHybState::default();
        st.cs = p[1];
        st.estate = p[3];
        st.es_query_cxt = core::ptr::NonNull::new(crate::pg::node_ptr(p[7]).cast());
        st.vis_ptr = core::ptr::NonNull::new(crate::pg::node_ptr(p[8]).cast());
        st.par_ptr = p[9];
        st.matches = NonNull::new(crate::pg::u64_ptr::<CSiftMatchKeys>(p[10]));
        st.out_tid_ptr = p[13];
        st.scan_slot = core::ptr::NonNull::new(crate::pg::node_ptr(p[14]).cast());
        st.tuple_cx = core::ptr::NonNull::new(crate::pg::node_ptr(p[18]).cast());
        st.snap = core::ptr::NonNull::new(crate::pg::node_ptr(p[22]).cast());
        st.scanrelid = (p[23] & 0xffff_ffff) as u32;
        let raw = Box::into_raw(Box::new(Rc::new(HybridScanState {
            state: Cell::new(Some(Rc::new(st))),
            range: Cell::new(None),
        })));
        let _ = crate::plan::s1::hybrid::exec::attach_state(
            self,
            unsafe { PgRef::from_raw(raw.cast()) },
            estate,
            Some(hyb_state_drop),
        )?;
        Ok(p)
    }

    pub fn detach_state(self) -> Result<(), SiftError> {
        let _ = crate::plan::s1::hybrid::exec::attach_state(self, None, None, None)?;
        Ok(())
    }

    #[inline]
    pub fn set_host_quals(self, host: u32, is_table: bool, exact_quals: bool) -> Result<(), SiftError> {
        let _ = crate::plan::s1::hybrid::exec::bind_store_host(
            self,
            u64::from(host),
            u64::from(is_table),
            u64::from(exact_quals),
        )?;
        Ok(())
    }
}

impl RustHybState {
    // The C shell owns these keys and also passes them to the chunk callback.
    pub(super) fn matches_mut(&mut self) -> Result<&mut CSiftMatchKeys, SiftError> {
        let keys = self.matches.as_mut().ok_or_else(|| SiftError::invalid("sift: missing scan match keys"))?;
        // SAFETY: the shell outlives the attached state and the executor advances one scan at a time.
        Ok(unsafe { keys.as_mut() })
    }

    pub(super) fn match_iter(&self) -> Option<NonNull<sift_abi::handles::SiftMatchIter>> {
        // SAFETY: these keys are embedded in the live shell and are read only during this call.
        unsafe { self.matches?.as_ref().it }
    }

    pub(super) fn has_matches(&self) -> bool {
        self.match_iter().is_some()
    }

    pub fn remember_or(&mut self, key: u64) {
        if self.or_taken.len() < self.or_taken_max {
            self.or_taken.insert(key);
        } else {
            self.or_overflow = true;
        }
    }
}
pub unsafe extern "C" fn hyb_state_drop(ptr: *mut c_void) {
    // SAFETY: `ptr` was created by `Box::into_raw` in `HybShell::attach_state`.
    unsafe { sift_pg_base::guard::drop_raw_box(ptr.cast::<Rc<HybridScanState>>()) };
}
pub fn hyb_run_stats(run: u64) -> Result<CSiftHybridStats, SiftError> {
    Ok(crate::plan::s1::hybrid::exec::hybrid_run_stats(unsafe { crate::pg::borrow_node(crate::pg::node_ptr(run)) }))
}
pub fn hyb_plan_recheck_needed(plan: u64) -> bool {
    if plan == 0 {
        return false;
    }
    // SAFETY: `plan` is a live BM25 plan handle from `HybShell` state.
    unsafe { hooks::sift_plan_recheck_needed(crate::pg::u64_const(plan)) }
}
macro_rules! nn_ptr {
    ($p:expr) => {
        ($p).map_or(core::ptr::null_mut(), |p| p.as_ptr().cast())
    };
    ($p:expr, $ty:ty) => {
        ($p).map_or(core::ptr::null_mut::<$ty>(), |p| p.as_ptr().cast::<$ty>())
    };
}
pub(super) use nn_ptr;
#[inline]
pub(super) fn ref_node<T>(r: &T) -> NodeOpt<'_> {
    // SAFETY: `r` is a valid live reference for `'_`; `PgNode` is an opaque handle.
    Some(unsafe { PgRef::from_non_null(NonNull::from(r).cast()) })
}
#[inline]
pub(super) fn ref_node_mut<T>(r: &mut T) -> NodeOpt<'_> {
    // SAFETY: `r` is a valid live mutable reference for `'_`; `PgNode` is an opaque handle.
    Some(unsafe { PgRef::from_non_null(NonNull::from(r).cast()) })
}
#[inline]
pub(super) fn slice_node<T>(s: &[T]) -> NodeOpt<'_> {
    // SAFETY: a non-empty slice pointer is valid and live for `'_`; empty maps to `None`.
    if s.is_empty() { None } else { unsafe { PgRef::from_raw(s.as_ptr().cast()) } }
}
#[inline]
pub(super) fn cstr_node(s: &core::ffi::CStr) -> NodeOpt<'_> {
    // SAFETY: a `&CStr` pointer is non-null and NUL-terminated for `'_`.
    unsafe { PgRef::from_raw(s.as_ptr().cast_mut().cast()) }
}
pub fn hyb_explain_cstr(
    es: PgRef<'_, PgNode>,
    label: &core::ffi::CStr,
    val: &core::ffi::CStr,
) -> Result<(), SiftError> {
    crate::plan::s1::hybrid::exec::explain_text(Some(es), cstr_node(label), cstr_node(val))
}
pub fn hyb_explain_int(
    es: PgRef<'_, PgNode>,
    label: &core::ffi::CStr,
    unit: Option<&core::ffi::CStr>,
    val: i64,
) -> Result<(), SiftError> {
    crate::plan::host::join::explain_integer(Some(es), label, unit, val)
}
pub fn hyb_explain_bool(es: PgRef<'_, PgNode>, label: &core::ffi::CStr, val: bool) -> Result<(), SiftError> {
    crate::plan::host::join::explain_bool(Some(es), label, val)
}
#[inline]
pub fn hyb_plan_docs(plan: NodeOpt<'_>) -> Result<f64, SiftError> {
    let Some(plan) = plan else {
        return Ok(0.0);
    };
    let mut io_f: [f64; 4] = [0.0; 4];
    crate::plan::s1::hybrid::exec::plan_docs(Some(plan), &mut io_f)?;
    Ok(io_f[0])
}
#[inline]
pub fn hyb_or_taken_max(work_mem_kb: i64) -> usize {
    let bytes = (work_mem_kb.max(1) as u64) * 1024 / 4;
    (bytes / 16).clamp(1024, 1 << 24) as usize
}
pub fn hyb_start_or_tail(sh: HybShell<'_>, or_col_empty: bool, for_agg: bool) -> Result<(), SiftError> {
    if !or_col_empty {
        let _ = crate::plan::s1::hybrid::exec::scan_store_quals(sh, u64::from(for_agg))?;
    }
    crate::plan::hybrid::store::hybrid_unscored_plan(sh)?;
    let plan2 = sh.with_state(|st| st.plan)?;
    if hyb_plan_recheck_needed(plan2) {
        let rk = crate::plan::s1::hybrid::exec::rank_begin(sh, plan2, 0, 3, 0)?;
        sh.with_state_mut(|st| st.rank = rk)?;
    } else {
        if for_agg {
            sh.begin_pages(0)?;
        } else {
            let it = exec::iter_begin(&sh, plan2, 0)?;
            sh.with_state_mut(|st| st.matches_mut().map(|mk| mk.it = core::ptr::NonNull::new(it.as_ptr().cast())))??;
        }
    }
    Ok(())
}
