//! "Sift Top-N": returns the first rows of an ordered relation by tournament or bounded sort.

use crate::abi::par::SIFT_TOURN_MAX_K;
use crate::abi::pg_leaves::{fast_phase, invariant_check, sift_agg_offset_value_try, sift_pwt_progress};
use crate::abi::win_topn::{CSiftAggGpu, CSiftAggTopNSpec, CSiftOrderOps};
use crate::gpu::query_api::sift_agg_gpu_topn;
use crate::host::{
    sift_agg_arm_used, sift_agg_collect_params, sift_agg_input_bind, sift_agg_source_close, sift_agg_source_enter,
    sift_agg_source_open, sift_agg_vexpr_quals, sift_errctx_pop, sift_errctx_push, sift_progress_finish,
    sift_progress_value, sift_store_order_ops, sift_tourn_fits,
};
use crate::pg::externs::work_mem;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::topn::batch::sift_agg_topn_table_open;
use crate::topn::explain::explain_node;
use crate::topn::plan::{leading_key_ordered, sift_agg_topn_spec_unpack, tournament_keys_ok};
use crate::topn::sorted::SortedRows;
use crate::topn::won::{TopNSource, WonRows};
use core::ffi::{CStr, c_void};
use core::ptr::{self, NonNull};
use sift_abi::{HostSlot, PgCustomScanState, PgExecutorState, PgExplainState, PgList};
use sift_agg_exec::agg_tail::topn_tournament_rows;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::custom_scan::{ChosenPath, CustomNode, NodeScanMethods, PathMethods, PlanPath};
use sift_pg_base::pg::executor::{Executor, ScanNode, Slot};
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel, PgError, RelFields, TableRel, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{self, CustomScan, ExprState, List};

const TOPN_NODE_NAME: &CStr = c"Sift Top-N";

#[unsafe(no_mangle)]
pub static sift_agg_topn_plan_methods: NodeScanMethods = NodeScanMethods::new::<TopNState>();
#[unsafe(no_mangle)]
pub static sift_agg_topn_path_methods: PathMethods = PathMethods::new::<TopNState>(TOPN_NODE_NAME);

/// The lists that the planner leaves in `custom_private`: the packed query, the columns to return and the filter.
struct PlanLists<'a> {
    query: PgListRef<'a, pg::Node>,
    columns: PgListRef<'a, pg::TargetEntry>,
    quals: PgListRef<'a, pg::Node>,
}

impl<'a> PlanLists<'a> {
    fn of(private: PgListRef<'a, List>) -> Self {
        let nth = |index| private.get(index).map_or(ptr::null_mut(), PgRef::as_ptr);
        unsafe {
            Self {
                query: PgListRef::from_raw(nth(0)),
                columns: PgListRef::from_raw(nth(1)),
                quals: PgListRef::from_raw(nth(2)),
            }
        }
    }
}

impl PlanPath for TopNState {
    fn plan<'a>(path: &ChosenPath<'a>) -> Result<&'a mut CustomScan, PgError> {
        let scan = path.scan(&sift_agg_topn_plan_methods)?;
        // SAFETY: the path has the private data of `topn_add_path`, the root is live, and the guard catches errors.
        unsafe {
            let lists = PlanLists::of(PgListRef::from_raw(path.path().custom_private));
            let spec = sift_agg_topn_spec_unpack(lists.query)?;
            scan.custom_scan_tlist = lists.columns.as_ptr();
            path.depends_on(spec.indexoid)?;
            guard(|| sift_agg_arm_used((*path.root()).query_level as i32, c"topn".as_ptr().cast_mut()))?;
            for expr in [spec.limit, spec.offset, lists.quals.as_ptr().cast()] {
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
        // SAFETY: `gpu` and `memory` belong solely to this run; end `gpu` and rows before deleting `memory`.
        unsafe {
            guard(|| self.gpu.end())?;
            match self.rows {
                Rows::Won(won) => won.end()?,
                Rows::Sorted(sorted) => sorted.end()?,
            }
            host_mcxt_delete(self.memory.as_ptr())
        }
    }
}

fn tournament_rows(executor: &PgExecutorState, spec: &CSiftAggTopNSpec, budget: u64) -> Result<Option<u64>, SiftError> {
    // SAFETY: the plan keeps both expressions and the query owns its parameters.
    let (Some(limit), offset) = (unsafe { spec.evaluated_counts(executor.parameters().as_ref())? }) else {
        return Ok(None);
    };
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
        let mut inp = CSiftAggInput::new_zeroed();
        let mut quals_buf = vec![0u8; 41616];
        // SAFETY: `self.spec`, `executor`, `exprs`, and `slot` live for this node; `memory` is deleted in `TopNRun::end`.
        unsafe {
            let spec = self.spec.as_mut();
            let source = guard(|| sift_agg_source_open(spec.indexoid, spec.is_table, 1, (&raw mut inp).cast()))?;
            let order = if spec.is_table {
                ptr::null()
            } else {
                sift_store_order_ops(spec.indexoid, false).cast::<CSiftOrderOps>()
            };
            let mut skip = sift_pg_base::guard::host_out(0i64, |out, eb| {
                sift_agg_offset_value_try(self.offset.cast(), exprs.as_ptr().cast(), out, eb)
            })?;
            spec.skip = skip as u64;
            guard(|| sift_agg_source_enter(source, spec.is_table, snap))?;
            let memory: McxtRef<'static> = McxtRef::from_raw(executor.memory().child(c"sift agg topn")?.as_ptr());
            sift_agg_input_bind(&raw mut inp, executor.as_ptr());
            let compiled = guard(|| {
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
            let quals = (!self.quals.is_null()).then(|| &*quals_buf.as_ptr().cast::<sift_abi::handles::SiftAggVexpr>());
            let open_fn = order.as_ref().and_then(|ops| ops.topn_open);
            let budget = (work_mem as u64) * 1024;
            let opened = if tournament_keys_ok(spec) && (spec.is_table || open_fn.is_some()) {
                if let Some(rows) = tournament_rows(executor, spec, budget / 4)? {
                    spec.rows = rows;
                    TopNSource::open(spec.indexoid, |dst| {
                        if spec.is_table {
                            sift_agg_topn_table_open(
                                executor,
                                spec,
                                &inp,
                                quals,
                                PgListRef::from_raw(self.quals.cast()),
                                dst,
                            )
                        } else {
                            let open = sift_pg_base::guard::require_cb(open_fn, "topn_open")?;
                            Ok(guard(|| {
                                open(
                                    executor.as_ptr(),
                                    spec,
                                    &inp,
                                    quals.map_or(ptr::null(), |q| ptr::from_ref(q).cast()),
                                    self.quals,
                                    dst,
                                )
                            })?)
                        }
                    })?
                } else {
                    None
                }
            } else {
                None
            };
            let Some(won_source) = opened else {
                guard(|| sift_agg_source_close(source, spec.is_table, 0))?;
                let mut sorted = SortedRows::read(memory, spec, executor, &inp, quals, &self.attnos, budget)?;
                sorted.skip(skip)?;
                return Ok(TopNRun {
                    memory,
                    skip,
                    rows: Rows::Sorted(sorted),
                    gpu: CSiftAggGpu::NONE,
                    resources: ptr::null_mut(),
                });
            };
            let mut gpu = CSiftAggGpu::NONE;
            if !spec.is_table && !spec.with_ties && won_source.takes_device() && spec.nkeys == 1 {
                let index = &*source;
                if let (Some(heap_oid), Some(snapshot)) = (index.indexed_table(), executor.snapshot()) {
                    let heap = OpenRel::<TableRel>::open(heap_oid, LockMode::ACCESS_SHARE)?.locked_to_commit();
                    let ordered = leading_key_ordered(spec)?;
                    let taken = sift_agg_gpu_topn(
                        spec,
                        &mut inp,
                        PgListRef::from_raw(self.quals.cast()),
                        &*heap.as_ptr(),
                        index,
                        &*snapshot.as_ptr(),
                        ordered,
                        memory,
                        &mut gpu,
                    );
                    drop(heap);
                    if let Some(rows) = taken? {
                        let dev = rows.device();
                        won_source.take_device(&dev)?;
                    }
                }
            }
            let report = won_source.unsorted() && !gpu.has_run();
            if report {
                guard(|| sift_pwt_progress(source, spec.rows))?;
            }
            guard(|| sift_agg_source_close(source, spec.is_table, 0))?;
            let static_slot: &'static HostSlot = &*slot.as_ptr();
            let mut won = WonRows::new(memory, spec, won_source, static_slot, budget / 4)?;
            let resources = if report {
                let phase = fast_phase(17) as i32;
                sift_progress_value(phase, 0);
                sift_progress_finish(if instr { Some(&mut *memory.as_ptr()) } else { None }).cast()
            } else {
                ptr::null_mut()
            };
            skip -= won.source().skipped() as i64;
            won.rewind(skip as u64)?;
            Ok(TopNRun { memory, skip, rows: Rows::Won(won), gpu, resources })
        }
    }
}

impl CustomNode for TopNState {
    const NODE_NAME: &'static CStr = TOPN_NODE_NAME;

    fn begin(node: &PgCustomScanState, _flags: i32) -> Result<Self, PgError> {
        // SAFETY: `node` is a live `CustomScanState` with `topn_add_path` private data.
        let (lists, spec, offset) = unsafe {
            #[cfg(feature = "testing")]
            guard(|| crate::abi::pg_leaves::sift_agg_test_wait())?;
            let lists = PlanLists::of(PgListRef::from_raw(node.plan().custom_private));
            let spec = NonNull::from(sift_agg_topn_spec_unpack(lists.query)?);
            let parent = &raw mut (*node.as_ptr().cast::<pg::CustomScanState>()).ss.ps;
            let offset = if spec.as_ref().skips_offset {
                guard(|| pg::ExecInitExpr(spec.as_ref().offset.cast(), parent))?
            } else {
                ptr::null_mut()
            };
            (lists, spec, offset)
        };
        let attnos = lists
            .columns
            .iter()
            .map(|entry| {
                entry
                    .and_then(|te| te.expr())
                    .and_then(PgRef::cast::<pg::Var>)
                    .map(|var| var.varattno())
                    .ok_or_else(|| sift_host::SiftError::invariant("a Top-N target has no column"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { spec, attnos, quals: lists.quals.as_ptr().cast(), offset, run: None })
    }

    fn next<'n>(&'n mut self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, PgError> {
        if self.run.is_none() {
            let mut ectx = [0u64; 25];
            // SAFETY: `spec` is owned by this state, and `ectx` lives until `sift_errctx_pop`.
            let started = unsafe {
                sift_errctx_push(&mut *ectx.as_mut_ptr().cast(), self.spec.as_ref().indexoid);
                let started = self.start(node);
                sift_errctx_pop(&mut *ectx.as_mut_ptr().cast());
                started
            };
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
