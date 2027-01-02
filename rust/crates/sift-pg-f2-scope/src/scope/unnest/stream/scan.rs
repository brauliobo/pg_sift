//! Scans the rows of the widest arm once and folds them for all arms.

use super::codes::Codes;
use super::covered::StreamCoverage;
use super::outer_shape::{ArmOutput, OuterBuilder, SpineTable};
use super::target::FoldTarget;
use crate::f2::scope::common::check_interrupts_rs;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::sift_f2_unnest_close;
use crate::f2::scope::unnest::run::rows::xtest_open_inner;
use crate::f2::scope::unnest::run::{unnest_batch_inner, unnest_open_run_inner, unnest_pull_end_inner};
use crate::f2::scope::unnest::two_plan::{StreamPlan, t_pg_ast_meta};
use crate::host::{
    sift_clause_eval, sift_par_pool_threads, sift_r3_rs_pull_begin, sift_r3_rs_pull_next,
    sift_two_fold_set_stream_parallel_batches,
};
use crate::shared::{CSiftAggExt, CSiftAggSpec, CSiftBatchSel, CSiftVec, TwoDirectInput, TwoFold};
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_SUM, SVEC_BOOL, SVEC_DICT32, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_STRVIEW,
};
use sift_abi::{HostMemCtx, HostSlot};
use sift_f2_agg::unnest::stream::crew::Limits;
use sift_f2_agg::unnest::stream::fold::{Halt, StreamFold};
use sift_f2_agg::unnest::stream::slice::StreamSlice;
use sift_f2_agg::unnest::stream::{ArmKeys, Folding, MAX_AGGS, StreamShape};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_sys::pg::get_typbyval;
use sift_vec::{ColData, ColVec, VEC_WORDS, Validity};
use std::sync::Arc;

/// The memory of the session's settings.
struct Memory {
    work: u64,
    hash: u64,
    exact_floats: bool,
}

impl Memory {
    fn of_session() -> Self {
        let (mut work, mut hash, mut exact_floats) = (0, 0, false);
        u_pg_globals(&mut work, &mut hash, &mut exact_floats);
        Self { work: work * 1024, hash, exact_floats }
    }
}

/// What the scan of a stream reads and where its groups go.
pub(crate) struct StreamScan<'a> {
    pub(crate) plan: &'a StreamPlan,
    pub(crate) fold: *mut TwoFold,
    pub(crate) inputs: &'a [TwoDirectInput],
    pub(crate) spine: Option<(SpineTable, *mut HostSlot)>,
    pub(crate) covered: Option<StreamCoverage<'a>>,
    /// The stream delivers all rows of the outer query.
    pub(crate) complete: bool,
}

crate::scope::leaf::pg_safe_impl! {
impl StreamPlan {
    fn shape(&self) -> StreamShape {
        let spec = self.base_spec();
        let aggs = &*spec.calls;
        let averages = aggs.iter().enumerate().filter(|(_, agg)| agg.kind == SAGG_AVG);
        let children = self.children[..self.nchildren].iter().map(|&child| usize::from(child));
        StreamShape {
            nkeys: spec.keys.len(),
            id: self.base().id as usize,
            arms: self.arms.iter().map(|arm| ArmKeys { keys: arm.key_mask, not_null: arm.notnull }).collect(),
            roots: self.roots[..self.nroots].iter().map(|&root| usize::from(root)).collect(),
            children: children.map(|child| (child, self.rollup_parent[child] as usize)).collect(),
            folding: Folding {
                count: aggs.len(),
                averages: averages.fold(0, |averages, (at, _)| averages | 1 << at),
                max_rows: { crate::c::sift_host_limit_get(c"float_sum_rows".as_ptr(), 137_438_953_472) },
            },
        }
    }

    /// The threads can only fold aggregates that merge.
    fn merges(&self) -> bool {
        let outer = { &*self.outer };
        let merges = [SAGG_AVG, SAGG_SUM, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_COUNT_DISTINCT];
        outer.calls.iter().all(|agg| merges.contains(&agg.kind))
    }
}
}

crate::scope::leaf::pg_safe_fns! {
/// Equal words of the join keys always are the same datum.
fn stable_keys(table: &SpineTable, outputs: &[Vec<ArmOutput>], codes: Codes<'_>) -> bool {
    table.keys.iter().all(|&(column, typid)| {
        let stable = |output| match output {
            ArmOutput::Constant { .. } => true,
            ArmOutput::Key(key) => codes.has(usize::from(key)),
            ArmOutput::Agg(_) => false,
        };
        let by_value = { get_typbyval(typid) };
        by_value || outputs.iter().all(|outputs| stable(outputs[column]))
    })
}

/// # Safety
/// The buffers of the vector hold `rows` rows.
fn column(vec: &CSiftVec, rows: usize) -> Result<ColVec<'_>, SiftError> {
    let data = {
        match vec.ty() {
            SVEC_BOOL => ColData::Bool(opt_slice(vec.data_mut_ptr(), rows)),
            SVEC_I32 => ColData::I32(opt_slice(vec.data_mut_ptr().cast(), rows)),
            SVEC_I64 => ColData::I64(opt_slice(vec.data_mut_ptr().cast(), rows)),
            SVEC_F64 => ColData::F64(opt_slice(vec.data_mut_ptr().cast(), rows)),
            other => return Err(SiftError::invariant(format!("a stream cannot read vectors of type {other}"))),
        }
    };
    ColVec::new(data, { validity(vec, rows) }, rows)
}

/// # Safety
/// The bitmap of the vector holds `rows` rows.
fn validity(vec: &CSiftVec, rows: usize) -> Validity<'_> {
    if vec.all_valid || vec.valid_mut_ptr().is_null() {
        Validity::AllValid
    } else {
        Validity::Bitmap({ opt_slice(vec.valid_mut_ptr(), rows.div_ceil(64)) })
    }
}
}

/// Takes the slices of the scan.
struct Sink<'a> {
    plan: &'a StreamPlan,
    shape: Arc<StreamShape>,
    codes: Codes<'a>,
    code_bytes: u64,
    fold: StreamFold<FoldTarget<'a>>,
}

impl Sink<'_> {
    /// # Safety
    /// The slice has a column for every key and argument of the widest arm, then the columns of its filters.
    unsafe fn push(
        &mut self,
        rows: &CSiftBatchSel,
        keys: *const *mut CSiftVec,
        args: *const *mut CSiftVec,
    ) -> Result<(), Halt> {
        let (nkeys, naggs, len) = (self.shape.nkeys, self.shape.folding.count, usize::from(rows.n_raw));
        let (keys, args_of) = unsafe {
            let keys = self.codes.apply(rows, opt_slice(keys, nkeys), self.code_bytes)?.ok_or(Halt::Rejected)?;
            let keys = keys.iter().map(|&key| column(&*key, len)).collect::<Result<Vec<_>, _>>()?;
            (keys, opt_slice(args, naggs))
        };
        let mut active = [0; VEC_WORDS];
        active[..len.div_ceil(64)].copy_from_slice(&rows.mask[..len.div_ceil(64)]);
        let (mut takes, mut scores) = ([[0; VEC_WORDS]; MAX_AGGS], vec![[].as_slice(); naggs]);
        for (agg, (takes, arg)) in takes.iter_mut().zip(args_of).enumerate() {
            let filter = &self.plan.filter[agg];
            let arg = unsafe {
                if filter.npred > 0 {
                    sift_clause_eval(filter, args.add(2 * naggs), len as u32, active.as_ptr(), takes.as_mut_ptr());
                } else {
                    *takes = active;
                }
                arg.as_ref()
            };
            let Some(arg) = arg else {
                continue;
            };
            if let Validity::Bitmap(valid) = validity(arg, len) {
                takes.iter_mut().zip(valid).for_each(|(takes, valid)| *takes &= valid);
            }
            if self.shape.folding.is_average(agg) {
                let ColData::F64(values) = *column(arg, len)?.data() else {
                    return Err(SiftError::invariant("a stream averages only float8").into());
                };
                scores[agg] = values;
            }
        }
        self.fold.push(&StreamSlice::new(&self.shape, &active, keys, scores, takes))
    }
}

/// What the callback of the scan can reach.
struct ScanShared<'a> {
    sink: RefCell<Option<Sink<'a>>>,
    error: Cell<Option<SiftError>>,
    /// The scan ends early when this is set.
    rejected: Cell<bool>,
}

impl ScanShared<'_> {
    fn halt(&self, halt: Halt) {
        self.rejected.set(true);
        if let Halt::Failed(error) = halt {
            self.error.set(Some(error));
        }
    }
}

unsafe extern "C" fn push_slice(
    shared: *mut c_void,
    rows: *const c_void,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
) {
    // SAFETY: the scan passes the `ScanShared` it was given, and the columns that the plan of the widest arm asks for.
    unsafe {
        let (shared, rows) = (&*shared.cast::<ScanShared<'_>>(), &*rows.cast::<CSiftBatchSel>());
        if shared.rejected.get() {
            return;
        }
        if let Some(sink) = shared.sink.borrow_mut().as_mut()
            && let Err(halt) = sink.push(rows, keys, args)
        {
            shared.halt(halt);
        }
    }
}

crate::scope::leaf::pg_safe_impl! {
impl<'a> StreamScan<'a> {
    /// Folds all rows. `false` when the rows do not fit this plan, so that the fold of the outer query is not usable.
    ///
    /// # Safety
    /// The nodes, the fold and the spine of the scan are alive, and `cx` is a memory context for it.
    pub(crate) fn run(&self, cx: Option<&HostMemCtx>) -> Result<bool, SiftError> {
        let cx_p = cx.map_or(ptr::null_mut(), |p| p.as_ptr());
        {
            let scan_cx = u_pg_mcxt_create_rs(cx_p, c"sift two streaming scan")?;
            let current = sift_pg_base::pg::PgMcxtGuard::switch(scan_cx);
            let result = self.run_in(&*scan_cx);
            drop(current);
            MemoryContextDelete(scan_cx);
            result
        }
    }

    fn run_in(&self, cx: &HostMemCtx) -> Result<bool, SiftError> {
                    let state = &mut *self.plan.base().state;
            let source = &*state.sources;
            let mut spec: CSiftAggSpec = *source.spec;
            let mut ext: CSiftAggExt = *spec.ext;
            ext.resid = self.plan.resid.cast();
            spec.ext = &raw mut ext;
            let (mut keys, mut nkeys, mut in_keys) = (source.keys, source.nkeys, 0);
            let snapshot = t_pg_ast_meta(state, None, None, Some(&mut in_keys));
            if !state.star.is_null() && !source.index.is_null() {
                u_pg_star_scan_keys(
                    &mut *state.star,
                    &*source.index,
                    keys.as_mut(),
                    0,
                    in_keys,
                    &mut keys,
                    &mut nkeys,
                )?;
            }
            let run =
                &mut *pg_alloc_rs(cx.as_ptr(), ptr::null_mut(), 0, size_of::<CUnRun>(), 64, true)?.cast::<CUnRun>();
            let null = ptr::null_mut();
            let (heap, index, stats) = (source.heap, source.index, &mut state.stats);
            unnest_open_run_inner(
                run, &spec, null, null, heap, index, keys, nkeys, snapshot, stats, state.star, false,
            )?;
            let covers = self.covered.as_ref().is_none_or(|covered| covered.bind(run));
            let result = if !covers {
                Ok(false)
            } else if run.where_empty {
                Ok(true)
            } else {
                self.pull(cx, run)
            };
            sift_f2_unnest_close(ptr::from_mut(run).cast());
            result

    }

    fn pull(&self, cx: &HostMemCtx, run: &mut CUnRun) -> Result<bool, SiftError> {
                    let first = &run.st[0];
            let (group, elem) = (&mut *run.ps.group, &*first.el);
            for (child, &slot) in group.child.iter_mut().zip(&first.child_slot).take(group.nchild as usize) {
                if child.vec_type == SVEC_STRVIEW && elem.col_valid_type[slot as usize] == 0 {
                    child.vec_type = SVEC_DICT32;
                }
            }
            let source = &*(*self.plan.base().state).sources;
            let outputs: Vec<_> = self.plan.arms.iter().map(|arm| arm.outputs()).collect();
            let spec = self.plan.base_spec();
            let types: Vec<_> = spec.keys.iter().map(|key| key.typid).collect();
            let shared = ScanShared { sink: RefCell::new(None), error: Cell::new(None), rejected: Cell::new(false) };
            run.stream_rejected = shared.rejected.as_ptr();
            let pipe = &mut *run.pipe;
            pipe.sink = push_slice as *const c_void;
            pipe.sink_arg = ptr::from_ref(&shared).cast_mut().cast();
            run.ps.router = source.router.cast();
            xtest_open_inner(run)?;
            run.pull = sift_r3_rs_pull_begin(&*run.host.cast(), run.snap, &run.ps)?;
            let whole = self.complete && source.router.is_null();
            let result = self.sink(cx, &outputs, &types, whole).and_then(|sink| {
                shared.sink.replace(sink);
                self.batches(run, &shared)
            });
            let sink = shared.sink.take();
            let result = result.and_then(|()| match (shared.error.take(), sink) {
                (Some(error), _) => Err(error),
                (None, Some(sink)) if !shared.rejected.get() => self.finish(sink),
                _ => Ok(false),
            });
            let ended = unnest_pull_end_inner(run);
            result.and_then(|done| ended.map(|()| done))

    }

    /// The sink for the slices, or `None` when there is not enough memory for one.
    fn sink<'s>(
        &'s self,
        cx: &HostMemCtx,
        outputs: &'s [Vec<ArmOutput>],
        types: &'s [u32],
        whole: bool,
    ) -> Result<Option<Sink<'s>>, SiftError> {
                    let (plan, memory, shape) = (self.plan, Memory::of_session(), Arc::new(self.plan.shape()));
            let codes = Codes::new(cx, plan.base_spec())?;
            let table = self.spine.as_ref().map(|(table, _)| table);
            let outer = OuterBuilder::new(plan, outputs, self.inputs, self.fold, codes).build(table, whole)?;
            let partly = self.covered.as_ref().is_some_and(StreamCoverage::partly);
            let threads = sift_par_pool_threads();
            let crew = threads >= 2 && !memory.exact_floats && plan.merges() && !partly;
            #[cfg(feature = "testing")]
            let leader_folds = !super::target::workers_fail();
            #[cfg(not(feature = "testing"))]
            let leader_folds = true;
            let limits = Limits { threads, batch_bytes: memory.work, hash_bytes: memory.hash, leader_folds };
            let spine = self.spine.as_ref().map(|(table, slot)| {
                let reuse = stable_keys(table, outputs, codes);
                (table.clone(), *slot, reuse)
            });
            let spec = &*plan.outer;
            let key_types: Vec<_> = spec.keys.iter().map(|key| key.typid).collect();
            let agg_types: Vec<_> = spec.calls.iter().map(|agg| agg.arg.typid).collect();
            let outer_shape = outer.as_ref().map(|outer| Arc::clone(&outer.shape));
            let outer = outer.map(|outer| (outer, key_types.as_slice(), agg_types.as_slice()));
            let target = FoldTarget::new(self.fold, self.inputs.as_ptr(), outputs, types, codes, spine, outer);
            let fold = StreamFold::new(Arc::clone(&shape), outer_shape, memory.hash, crew.then_some(limits), target);
            Ok(fold.map(|fold| Sink { plan, shape, codes, code_bytes: memory.hash, fold }))

    }

    fn batches(&self, run: &mut CUnRun, shared: &ScanShared<'_>) -> Result<(), SiftError> {
        while !shared.rejected.get() && shared.sink.borrow().is_some() {
            let Some(batch) = ({ sift_r3_rs_pull_next(run.pull)?.as_ref() }) else {
                break;
            };
            check_interrupts_rs()?;
            if let Some(covered) = self.covered.as_ref().filter(|covered| covered.partly()) {
                let arms = covered.open_arms(batch);
                if arms == 0 {
                    continue;
                }
                if let Some(Err(halt)) = shared.sink.borrow_mut().as_mut().map(|sink| sink.fold.set_active_arms(arms)) {
                    shared.halt(halt);
                    break;
                }
            }
            { unnest_batch_inner(run, batch) }?;
        }
        Ok(())
    }

    fn finish(&self, sink: Sink<'_>) -> Result<bool, SiftError> {
        match sink.fold.finish() {
            Ok(batches) => {
                { sift_two_fold_set_stream_parallel_batches(&mut *self.fold, batches) };
                Ok(true)
            }
            Err(Halt::Rejected) => Ok(false),
            Err(Halt::Failed(error)) => Err(error),
        }
    }
}
}
