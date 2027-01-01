//! "Sift Top-N": returns the first rows of an ordered relation by tournament or bounded sort.

use crate::abi::par::SIFT_TOURN_MAX_K;
use crate::abi::pg_leaves::{fast_phase, invariant_check, sift_agg_offset_value_try, sift_pwt_progress};
use crate::abi::win_topn::{CSiftAggGpu, CSiftAggTopNDevice, CSiftAggTopNSpec, CSiftOrderOps};
use crate::gpu::query_api::{sift_agg_gpu_end, sift_agg_gpu_topn};
use crate::host::{
    sift_agg_arm_used, sift_agg_collect_params, sift_agg_input_bind, sift_agg_source_close, sift_agg_source_enter,
    sift_agg_source_open, sift_agg_vexpr_quals, sift_errctx_pop, sift_errctx_push, sift_progress_finish,
    sift_progress_value, sift_store_order_ops, sift_tourn_fits,
};
use crate::pg::externs::work_mem;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::topn::batch::sift_agg_topn_table_open;
use crate::topn::explain::explain_node;
use crate::topn::plan::{count_value, leading_key_ordered, sift_agg_topn_spec_unpack, tournament_keys_ok};
use crate::topn::sorted::SortedRows;
use crate::topn::won::{TopNSource, WonRows};
use core::ffi::{CStr, c_void};
use core::ptr::{self, NonNull};
use sift_abi::{HostSlot, PgCustomScanState, PgExecutorState, PgExplainState, PgList};
use sift_agg_exec::agg_tail::topn_tournament_rows;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::custom_scan::{ChosenPath, CustomNode, NodeScanMethods, PathMethods, PlanPath};
use sift_pg_base::pg::executor::{Executor, ScanNode, Slot};
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel, PgError, RelFields, TableRel, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{self, CustomScan, ExprState, List};

const PATH_NAME: &CStr = c"Sift Top-N";

#[unsafe(no_mangle)]
pub static sift_agg_topn_plan_methods: NodeScanMethods = NodeScanMethods::new::<TopNState>();
#[unsafe(no_mangle)]
pub static sift_agg_topn_path_methods: PathMethods = PathMethods::new::<TopNState>(PATH_NAME);

/// The lists that the planner leaves in `custom_private`: the packed query, the columns to return and the filter.
struct PlanLists {
    query: *mut List,
    columns: *mut List,
    quals: *mut List,
}

impl PlanLists {
    /// # Safety
    /// `private` must be the list that `topn_add_path` made.
    unsafe fn of(private: *mut List) -> Self {
        let nth = |index| unsafe { pg::lfirst::<List>(pg::list_nth_cell(private, index)) };
        Self { query: nth(0), columns: nth(1), quals: nth(2) }
    }

    fn unpack(&self) -> Result<NonNull<CSiftAggTopNSpec>, PgError> {
        // SAFETY: the planner packed the list, and the guard catches an error.
        let spec = guard(|| unsafe { sift_agg_topn_spec_unpack(self.query.cast()) })?;
        NonNull::new(spec).ok_or_else(|| SiftError::invariant("a Top-N plan without its query").into())
    }
}

impl PlanPath for TopNState {
    fn plan<'a>(path: &ChosenPath<'a>) -> Result<&'a mut CustomScan, PgError> {
        // SAFETY: the path has the private data of `topn_add_path`.
        let lists = unsafe { PlanLists::of(path.path().custom_private) };
        // SAFETY: a new copy that only this function uses.
        let spec = unsafe { lists.unpack()?.as_ref() };
        let scan = path.scan(&sift_agg_topn_plan_methods)?;
        scan.custom_scan_tlist = lists.columns;
        path.depends_on(spec.indexoid)?;
        // SAFETY: the planner passed a live root, and the guard catches an error.
        guard(|| unsafe { sift_agg_arm_used((*path.root()).query_level as i32, c"topn".as_ptr().cast_mut()) })?;
        for expr in [spec.limit, spec.offset, lists.quals.cast()] {
            // SAFETY: the chosen path owns the expressions and the scan list for this planner call.
            unsafe {
                sift_agg_collect_params(PgRef::from_raw(expr.cast()), &mut |param| {
                    scan.custom_exprs = guard(|| pg::lappend(scan.custom_exprs, param.as_ptr().cast()))?;
                    Ok(())
                })?;
            }
        }
        Ok(scan)
    }
}

#[derive(Debug)]
enum Rows {
    Won(WonRows),
    Sorted(SortedRows),
}

#[derive(Debug)]
pub(super) struct TopNRun {
    memory: McxtRef<'static>,
    skip: i64,
    rows: Rows,
    pub(super) gpu: CSiftAggGpu,
    pub(super) resources: *mut c_void,
}

impl TopNRun {
    pub(super) const fn won(&self) -> Option<&WonRows> {
        match &self.rows {
            Rows::Won(won) => Some(won),
            Rows::Sorted(_) => None,
        }
    }

    fn rescan(&mut self) -> Result<(), SiftError> {
        match &mut self.rows {
            Rows::Won(won) => won.rewind(self.skip as u64),
            Rows::Sorted(sorted) => {
                sorted.rescan()?;
                sorted.skip(self.skip)
            }
        }
    }

    fn end(mut self) -> Result<(), SiftError> {
        // SAFETY: `gpu` belongs to this run; end it before closing the source.
        guard(|| unsafe { sift_agg_gpu_end(&raw mut self.gpu) })?;
        match self.rows {
            Rows::Won(won) => won.end()?,
            Rows::Sorted(sorted) => sorted.end()?,
        }
        // SAFETY: this run was the only user of its memory.
        unsafe { host_mcxt_delete(self.memory.as_ptr()) }
    }
}

fn tournament_rows(executor: &PgExecutorState, spec: &CSiftAggTopNSpec, budget: u64) -> Result<Option<u64>, SiftError> {
    let params = executor.parameters();
    // SAFETY: the plan keeps `limit` and `offset`, and the query its parameters.
    let Some(limit) = (unsafe { count_value(params, spec.limit)? }) else {
        return Ok(None);
    };
    // SAFETY: as above.
    let offset = unsafe { count_value(params, spec.offset)? }.unwrap_or(0);
    let Some(rows) = topn_tournament_rows(limit, offset, SIFT_TOURN_MAX_K as i64) else {
        return Ok(None);
    };
    Ok(sift_tourn_fits(rows, budget).then_some(rows))
}

#[derive(Debug)]
pub struct TopNState {
    /// Fixed address in query memory: the C test source keeps a pointer to it.
    spec: NonNull<CSiftAggTopNSpec>,
    attnos: Vec<i16>,
    quals: *mut PgList,
    offset: *mut ExprState,
    run: Option<TopNRun>,
}

impl TopNState {
    fn start(&mut self, node: &PgCustomScanState) -> Result<TopNRun, SiftError> {
        fast_phase(16);
        let (executor, exprs, slot) = (node.executor()?, node.expressions()?, node.slot()?);
        let snap = executor.snapshot().map_or(ptr::null_mut(), |s| s.as_ptr());
        let (params, instr) = (executor.parameters(), executor.instrumented());
        // SAFETY: `self.spec` is owned by this state for the lifetime of the node.
        let spec = unsafe { self.spec.as_mut() };
        let mut inp = CSiftAggInput::new_zeroed();
        // SAFETY: `spec.indexoid` is locked by the plan.
        let source = guard(|| unsafe { sift_agg_source_open(spec.indexoid, spec.is_table, 1, (&raw mut inp).cast()) })?;
        let order = if spec.is_table {
            ptr::null()
        } else {
            // SAFETY: returns a static table or null.
            unsafe { sift_store_order_ops(spec.indexoid, false) }.cast::<CSiftOrderOps>()
        };
        let mut skip = sift_pg_base::guard::host_out(0i64, |out, eb| unsafe {
            sift_agg_offset_value_try(self.offset.cast(), exprs.as_ptr().cast(), out, eb)
        })?;
        spec.skip = skip as u64;
        // SAFETY: `source` is open and `snap` is the query's snapshot.
        guard(|| unsafe { sift_agg_source_enter(source, spec.is_table, snap) })?;
        let memory = executor.memory().child(c"sift agg topn")?;
        // SAFETY: `TopNRun::end` deletes `memory` before PostgreSQL frees the query memory.
        let memory: McxtRef<'static> = unsafe { McxtRef::from_raw(memory.as_ptr()) };
        // SAFETY: `inp` and `executor` are live.
        unsafe { sift_agg_input_bind(&raw mut inp, executor.as_ptr()) };
        let mut quals_buf = vec![0u8; 41616];
        // SAFETY: `quals_buf` has the size of `SiftAggVexpr`, and `inp` matches `spec.rti`.
        let compiled = guard(|| unsafe {
            sift_agg_vexpr_quals(
                memory.as_ptr(),
                self.quals,
                spec.rti,
                params.cast(),
                &raw mut inp,
                quals_buf.as_mut_ptr().cast(),
            )
        })?;
        invariant_check(
            compiled,
            &format!("the quals of the Top-N scan of relation {} are not compiled", spec.indexoid),
        )?;
        let qptr = if self.quals.is_null() { ptr::null() } else { quals_buf.as_ptr().cast::<c_void>() };
        let open_fn = if !tournament_keys_ok(spec) {
            None
        } else if spec.is_table {
            Some(sift_agg_topn_table_open as _)
        } else if !order.is_null() {
            // SAFETY: `order` is a static ops table.
            unsafe { (*order).topn_open }
        } else {
            None
        };
        // SAFETY: `work_mem` is a PostgreSQL GUC integer in KiB.
        let budget = unsafe { work_mem as u64 } * 1024;
        let opened = if let Some(open_fn) = open_fn {
            if let Some(rows) = tournament_rows(executor, spec, budget / 4)? {
                spec.rows = rows;
                // SAFETY: `open_fn` fills `CSiftAggTopNSource` with valid callbacks when it returns true.
                unsafe {
                    TopNSource::open(spec.indexoid, |dst| {
                        Ok(guard(|| {
                            open_fn(executor.as_ptr(), self.spec.as_ptr(), &raw const inp, qptr, self.quals, dst)
                        })?)
                    })?
                }
            } else {
                None
            }
        } else {
            None
        };
        let Some(won_source) = opened else {
            // SAFETY: `source` was opened above; close it with NoLock.
            guard(|| unsafe { sift_agg_source_close(source, spec.is_table, 0) })?;
            // SAFETY: `qptr` is null or the compiled filter for `inp`.
            let mut sorted =
                unsafe { SortedRows::read(memory, spec, executor, &inp, qptr.cast(), &self.attnos, budget)? };
            sorted.skip(skip)?;
            return Ok(TopNRun {
                memory,
                skip,
                rows: Rows::Sorted(sorted),
                gpu: CSiftAggGpu { run: ptr::null_mut(), skip: ptr::null_mut(), nskip: 0, cpu_rows: ptr::null() },
                resources: ptr::null_mut(),
            });
        };
        let mut gpu = CSiftAggGpu { run: ptr::null_mut(), skip: ptr::null_mut(), nskip: 0, cpu_rows: ptr::null() };
        if !spec.is_table && !spec.with_ties && won_source.takes_device() && spec.nkeys == 1 {
            // SAFETY: `source` is open for this call.
            let index = unsafe { &*source };
            if let Some(heap_oid) = index.indexed_table() {
                let heap = OpenRel::<TableRel>::open(heap_oid, LockMode::ACCESS_SHARE)?.locked_to_commit();
                let mut dev =
                    CSiftAggTopNDevice { cand: ptr::null(), ncand: 0, skip: ptr::null(), nskip: 0, plan: ptr::null() };
                let ordered = leading_key_ordered(spec)?;
                // SAFETY: `heap`, `source`, `snap`, `memory`, and `self.spec` are live.
                let taken = guard(|| unsafe {
                    sift_agg_gpu_topn(
                        self.spec.as_ptr().cast(),
                        &raw mut inp,
                        self.quals,
                        heap.as_ptr(),
                        source,
                        snap,
                        ordered,
                        memory.as_ptr(),
                        &raw mut gpu,
                        &mut dev,
                    )
                });
                drop(heap);
                if taken? {
                    // SAFETY: `dev` was filled in `memory` and lives until the source closes.
                    unsafe { won_source.take_device(&dev)? };
                }
            }
        }
        let report = won_source.unsorted() && gpu.run.is_null();
        if report {
            // SAFETY: `source` is open.
            guard(|| unsafe { sift_pwt_progress(source, spec.rows) })?;
        }
        // SAFETY: `source` was opened above; close it with NoLock.
        guard(|| unsafe { sift_agg_source_close(source, spec.is_table, 0) })?;
        // SAFETY: `TopNRun::end` drops `WonRows` before PostgreSQL frees the node's slot.
        let static_slot: &'static HostSlot = unsafe { &*slot.as_ptr() };
        let mut won = WonRows::new(memory, spec, won_source, static_slot, budget / 4)?;
        let resources = if report {
            let phase = fast_phase(17) as i32;
            // SAFETY: `sift_pwt_progress` started progress reporting above.
            unsafe {
                sift_progress_value(phase, 0);
                sift_progress_finish(if instr { memory.as_ptr() } else { ptr::null_mut() }).cast()
            }
        } else {
            ptr::null_mut()
        };
        skip -= won.source().skipped() as i64;
        won.rewind(skip as u64)?;
        Ok(TopNRun { memory, skip, rows: Rows::Won(won), gpu, resources })
    }
}

impl CustomNode for TopNState {
    const NODE_NAME: &'static CStr = PATH_NAME;

    fn begin(node: &PgCustomScanState, _flags: i32) -> Result<Self, PgError> {
        #[cfg(feature = "testing")]
        // SAFETY: test wait hook.
        guard(|| unsafe { crate::abi::pg_leaves::sift_agg_test_wait() })?;
        // SAFETY: the plan has the private data of `topn_add_path`.
        let lists = unsafe { PlanLists::of(node.plan().custom_private) };
        let spec = lists.unpack()?;
        // SAFETY: `node` is a live `CustomScanState`.
        let parent = unsafe { &raw mut (*node.as_ptr().cast::<pg::CustomScanState>()).ss.ps };
        // SAFETY: `spec` is live and `offset` is a planned expression or null.
        let offset = if unsafe { spec.as_ref().skips_offset } {
            guard(|| unsafe { pg::ExecInitExpr(spec.as_ref().offset.cast(), parent) })?
        } else {
            ptr::null_mut()
        };
        // SAFETY: the planner put one column of the relation in each entry.
        let attnos = unsafe {
            pg::foreach::<pg::TargetEntry>(lists.columns).map(|te| (*(*te).expr.cast::<pg::Var>()).varattno).collect()
        };
        Ok(Self { spec, attnos, quals: lists.quals.cast(), offset, run: None })
    }

    fn next<'n>(&'n mut self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, PgError> {
        if self.run.is_none() {
            let mut ectx = [0u64; 25];
            // SAFETY: `spec` is owned by this state, and `ectx` lives until `sift_errctx_pop`.
            unsafe { sift_errctx_push(ectx.as_mut_ptr().cast(), self.spec.as_ref().indexoid) };
            let started = self.start(node);
            // SAFETY: matches `sift_errctx_push`.
            unsafe { sift_errctx_pop(ectx.as_mut_ptr().cast()) };
            self.run = Some(started?);
        }
        let slot = node.slot()?;
        slot.clear()?;
        let Some(run) = &mut self.run else {
            return Ok(None);
        };
        let filled = match &mut run.rows {
            Rows::Won(won) => won.next(&self.attnos, slot)?,
            Rows::Sorted(sorted) => sorted.next(slot)?,
        };
        Ok(filled.then_some(slot))
    }

    fn rescan(&mut self, node: &PgCustomScanState) -> Result<(), PgError> {
        if node.parameters_changed() {
            if let Some(run) = self.run.take() {
                run.end()?;
            }
            return Ok(());
        }
        if let Some(run) = &mut self.run {
            run.rescan()?;
        }
        Ok(())
    }

    fn end(mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        if let Some(run) = self.run.take() {
            run.end()?;
        }
        Ok(())
    }

    fn explain(
        &mut self,
        _node: &PgCustomScanState,
        _ancestors: Option<&List>,
        out: &PgExplainState,
    ) -> Result<(), PgError> {
        // SAFETY: `spec` is owned by this state.
        explain_node(unsafe { self.spec.as_ref() }, self.run.as_ref(), out)
    }
}
