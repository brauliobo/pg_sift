use crate::map::abi::{CUnRun, budget_release, budget_try_reserve, pull_preds};
use crate::map::fold::SPILL_MEMORY_CLASS;
use crate::map::out_cols::OutCols;
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::HostRel;
use sift_abi::agg::SVEC_STRVIEW;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::abi::agg_types::{CSiftAggCall, CSiftAggExt, CSiftAggSpec};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::scope::unnest::run::abi::CUnCol;
use sift_pg_f2_scope::shared::CSiftAggPipe;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;

/// The aggregate run whose granules a map answers: the parts that stay the same once the run is open.
#[derive(Debug)]
pub struct MapRun<'r> {
    spec: &'r CSiftAggSpec,
    ext: &'r CSiftAggExt,
    cols: &'r [CUnCol],
    arg_slots: &'r [c_int],
    preds: &'r [SiftColPred],
    raw: *mut CUnRun,
    pipe: *mut CSiftAggPipe,
    out: OutCols<'r>,
    nel: c_int,
    scope_leaf: c_int,
    table: bool,
    host: *mut HostRel,
    heap: *mut HostRel,
}
impl<'r> MapRun<'r> {
    /// # Safety
    /// `raw` is an open run for `'r`, and nobody writes its spec, plan extension, columns, predicates or dimensions while a
    /// reference from this value is in use. Its emitter is set up, and nobody else uses the output vectors while
    /// [`Self::out`] is called.
    pub(crate) unsafe fn new(raw: *mut CUnRun) -> Self {
        unsafe {
            let spec = &*(*raw).spec;
            let cols = opt_slice((*raw).cols, (*raw).ncols.max(0) as usize);
            let scope_col = usize::try_from((*raw).scope_col).ok().and_then(|slot| cols.get(slot));
            Self {
                spec,
                arg_slots: opt_slice((*(*raw).pipe).arg_slot, spec.vectors()),
                ext: &*(*raw).x,
                cols,
                preds: opt_slice(pull_preds(&(*raw).ps), (*raw).ps.npred.max(0) as usize),
                raw,
                pipe: (*raw).pipe,
                out: OutCols::new(&*(&raw const (*raw).em).cast()),
                nel: (*raw).nel,
                scope_leaf: scope_col.map_or(-1, |col| col.leaf),
                table: (*raw).table,
                host: (*raw).host,
                heap: (*raw).vet.heap,
            }
        }
    }
    pub(crate) fn spec(&self) -> &'r CSiftAggSpec {
        self.spec
    }
    pub(crate) fn ext(&self) -> &'r CSiftAggExt {
        self.ext
    }
    pub(crate) fn preds(&self) -> &'r [SiftColPred] {
        self.preds
    }
    pub(crate) fn npred(&self) -> c_int {
        self.preds.len() as c_int
    }
    pub(crate) fn cols(&self) -> &'r [CUnCol] {
        self.cols
    }
    pub(crate) fn col(&self, slot: c_int) -> Option<&'r CUnCol> {
        self.cols.get(usize::try_from(slot).ok()?)
    }
    /// The run itself, for its state that changes and for the functions that take the whole run.
    pub(crate) fn raw(&self) -> *mut CUnRun {
        self.raw
    }
    pub(crate) fn pipe(&self) -> *mut CSiftAggPipe {
        self.pipe
    }
    pub(crate) fn out(&self) -> &OutCols<'r> {
        &self.out
    }
    /// The slot that the values of key `k` have among the output columns.
    pub(crate) fn key_slot(&self, k: c_int) -> c_int {
        // SAFETY: `new` promises an open pipe, which has a slot for each key.
        unsafe { opt_slice((*self.pipe).key_slot, self.nkeys())[k as usize] }
    }
    pub(crate) fn arg_col(&self, j: usize) -> Option<&'r CUnCol> {
        self.col(self.arg_slots[j])
    }
    /// Stored cells supply the measures. Only FILTER inputs come from the emitter,
    /// whose vectors end before the pipe's dimension and joined-expression slots.
    pub(crate) fn cell_filter_slots(&self) -> impl Iterator<Item = (usize, c_int)> + '_ {
        self.arg_slots.iter().copied().enumerate().skip(self.spec.filter_vec())
    }
    /// The slot of key `k` of dimension `d`.
    pub(crate) fn dim_key_slot(&self, d: usize, k: usize) -> c_int {
        // SAFETY: `new` promises an open pipe.
        unsafe { (&(*self.pipe).fslot)[d][k] }
    }
    pub(crate) fn group(&self) -> *mut c_void {
        // SAFETY: `new` promises an open pipe.
        unsafe { (*self.pipe).group }
    }
    pub(crate) fn nel(&self) -> c_int {
        self.nel
    }
    /// The column that names the scope of a row, or a negative number.
    pub(crate) fn scope_leaf(&self) -> c_int {
        self.scope_leaf
    }
    pub(crate) fn scope_is_text(&self) -> bool {
        // SAFETY: `new` promises an open pipe, which has a type for each column of the run.
        self.scope_leaf >= 0 && unsafe { self.out.vtype((*self.raw).scope_col) } == SVEC_STRVIEW
    }
    pub(crate) fn table(&self) -> bool {
        self.table
    }
    pub(crate) fn host(&self) -> *mut HostRel {
        self.host
    }
    pub(crate) fn heap(&self) -> *mut HostRel {
        self.heap
    }
    pub(crate) fn aggs(&self) -> &'r [CSiftAggCall] {
        // SAFETY: `new` promises an open run, whose spec has `naggs` aggregates.
        &*self.spec.calls
    }
    pub(crate) fn nkeys(&self) -> usize {
        self.keys().len()
    }
    pub(crate) fn keys(&self) -> &'r [CSiftAggCol] {
        // SAFETY: `new` promises an open run, whose spec has `nkeys` keys.
        &*self.spec.keys
    }
    /// The keys, by bit, that every grouping set has.
    pub(crate) fn common_keys(&self) -> u32 {
        // SAFETY: `new` promises an open run, whose spec has a mask for each grouping set.
        let sets = &*self.spec.sets;
        sets.iter().fold(!0, |common, set| common & set)
    }
    pub(crate) fn dim(&self, d: c_int) -> StarDimView<'r> {
        unsafe {
            // SAFETY: `new` promises an open pipe.
            let dim = ((&(*self.pipe).dim)[d as usize]).cast::<CSiftStarDim>();
            assert!(!dim.is_null(), "a dimension that the run does not have");
            // SAFETY: `new` promises that a dimension of the pipe is null or valid.
            StarDimView::new(&*dim)
        }
    }
    pub(crate) fn reserve(&self, bytes: u64) -> bool {
        // SAFETY: the budget of an open run is null or valid.
        unsafe {
            budget_try_reserve(
                (*self.raw).budget.cast::<sift_pg_agg_exec::shared::exec::CSiftAggBudget>().as_mut(),
                SPILL_MEMORY_CLASS as usize,
                bytes,
            )
        }
    }
    pub(crate) fn release(&self, bytes: u64) {
        // SAFETY: the budget of an open run is null or valid.
        unsafe {
            budget_release(
                (*self.raw).budget.cast::<sift_pg_agg_exec::shared::exec::CSiftAggBudget>().as_mut(),
                SPILL_MEMORY_CLASS as usize,
                bytes,
            )
        }
    }
    pub(crate) fn note_residual(&self) {
        // SAFETY: the statistics of an open run are valid, and no reference to them is kept.
        unsafe { (*(*self.raw).stats).coverage.residual += 1 }
    }
    /// Keeps the first reason why stored cells did not answer.
    pub(crate) fn note_reason(&self, why: &CStr) {
        // SAFETY: the statistics of an open run are valid, and no reference to them is kept.
        let reason = unsafe { &mut (*(*self.raw).stats).coverage.reason };
        if reason[0] == 0 {
            let why = why.to_bytes();
            let n = why.len().min(reason.len() - 1);
            reason.iter_mut().zip(&why[..n]).for_each(|(to, &from)| *to = from as c_char);
            reason[n] = 0;
        }
    }
}
