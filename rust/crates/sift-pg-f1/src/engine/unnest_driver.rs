use crate::abi::src::SiftVecC;
use crate::engine::cube_abi::{SiftF1UnitSinkC, UnitOffer, register_box, zero_vec};
use crate::engine::cube_sinks::{GroupRef, SegCountState};
use crate::engine::pg::unnest::{CellSinkSpec, ElementEmitter};
use crate::engine::pred::{Pred, could_leave_out, zone_tests_net};
use crate::engine::stored::{Rollup, ScanStats, Scratch, UnitReader, Value, VectorBatch};
use crate::engine::unnest_orch::{RollupBinding, TupleSink, bind_rollup, fold_tuples};
use crate::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggPipe};
use crate::root::pg_callbacks::cur_mcxt;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::agg::{SIFT_VEC_LEN, SVEC_I64};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::SIFT_AGG_XELEM_COLS;
use sift_pg_base::pg::{McxtOps, McxtRef};
const SIFT_F1_ZONE_READ: c_int = -2;
#[derive(Copy, Clone, Debug)]
pub(crate) struct ElementAggregate {
    pub kind: c_int,
    pub src: c_int,
    pub slot: c_int,
    pub is_f64: bool,
}
#[allow(missing_debug_implementations)]
pub(crate) struct UnCubeState {
    sink: SiftF1UnitSinkC,
    emitter: ElementEmitter,
    group: GroupRef,
    stats: ScanStats,
    list: c_int,
    dims: u64,
    leaves: Vec<c_int>,
    types: Vec<c_int>,
    aggregates: Vec<ElementAggregate>,
    row_preds: Vec<Pred>,
    scratch: Scratch,
    states: Vec<Acc>,
    columns: Vec<VectorBatch>,
}
struct ElementSink<'s, 'a> {
    rollup: &'s Rollup<'a>,
    types: &'s [c_int],
    scratch: &'s Scratch,
    columns: &'s mut [VectorBatch],
    emitter: &'s mut ElementEmitter,
}
impl TupleSink for ElementSink<'_, '_> {
    fn put(&mut self, column: usize, row: usize, dim: usize, code: i64) -> Result<(), SiftError> {
        let batch = &mut self.columns[column];
        let Some(dict) = &self.rollup.dims[dim].dict else {
            batch.put(row, Some(Value::Int(code)));
            return Ok(());
        };
        let slot = batch.text_slot(row);
        unsafe {
            crate::store_run::elem::f1_strview_impl(
                McxtRef::from_raw(self.scratch.as_ptr()),
                slot,
                dict.raw(),
                code as u32,
            )
        }
    }
    fn flush(&mut self, states: &[Acc], n: usize) -> Result<(), SiftError> {
        let mut vectors = [zero_vec(); SIFT_AGG_XELEM_COLS];
        for ((vector, batch), &kind) in vectors.iter_mut().zip(self.columns.iter_mut()).zip(self.types) {
            *vector = SiftVecC { r#type: kind, ..batch.column(n, false).vector };
        }
        self.emitter.emit(&mut vectors[..self.types.len()], states, n)?;
        self.columns.iter_mut().for_each(VectorBatch::clear);
        Ok(())
    }
}
impl UnCubeState {
    /// # Safety
    /// The pointers of `run` outlive the value, and so does the current context.
    pub(crate) unsafe fn new(
        run: &CellSinkSpec<'_>,
        ext: &CSiftAggExt,
        dims: u64,
        aggregates: Vec<ElementAggregate>,
        row_preds: Vec<Pred>,
    ) -> Result<Self, SiftError> {
        let columns = ext.elem.ncols.max(0) as usize;
        let emitter = unsafe { ElementEmitter::new(run.emitter, run.elem_eval) };
        Ok(Self {
            sink: SiftF1UnitSinkC { offer: None, arg: ptr::null_mut() },
            group: GroupRef::Pipe(emitter.pipe()),
            emitter,
            stats: unsafe { ScanStats::new(run.stats) },
            list: run.elems.group_leaf,
            dims,
            leaves: ext.elem.col_leaf[..columns].to_vec(),
            types: run.elem_types[..columns].iter().map(|&kind| kind as c_int).collect(),
            states: vec![Acc::default(); SIFT_VEC_LEN * aggregates.len().max(1)],
            aggregates,
            row_preds,
            scratch: unsafe { Scratch::new(cur_mcxt(), c"sift f1 unnest rollup") }?,
            columns: (0..columns).map(|_| VectorBatch::new()).collect(),
        })
    }
    fn takes(&self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        for &leaf in &self.leaves {
            if unit.aggregate(leaf)?.is_none() {
                return Ok(false);
            }
        }
        Ok(unit.summaries() == 0 && unit.stores_rollups() && self.group.get().takes_cells() && unit.rows()? >= 0)
    }
    fn bind(&self, rollup: &Rollup<'_>) -> Option<RollupBinding> {
        bind_rollup(rollup, self.dims, &self.leaves, &self.types, &self.aggregates)
    }
    fn fold(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        let Some(rollup) = unit.rollup(self.list, None)? else { return Ok(false) };
        let Some(bound) = self.bind(&rollup) else { return Ok(false) };
        self.scratch.reset()?;
        for (batch, &kind) in self.columns.iter_mut().zip(&self.types) {
            batch.start(kind as u32 != SVEC_I64);
        }
        let mut sink = ElementSink {
            rollup: &rollup,
            types: &self.types,
            scratch: &self.scratch,
            columns: &mut self.columns,
            emitter: &mut self.emitter,
        };
        fold_tuples(&rollup, &bound, &self.aggregates, &mut self.states, &mut sink)?;
        Ok(true)
    }
    fn answer(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        if !self.takes(unit)? {
            return Ok(false);
        }
        let except = if self.row_preds.is_empty() { -1 } else { zone_tests_net(&self.row_preds, unit)? };
        if except == SIFT_F1_ZONE_READ {
            return Ok(false);
        }
        if except < 0 {
            return self.fold(unit);
        }
        if !unit.leave_out(except)? {
            return Ok(false);
        }
        let folded = self.fold(unit);
        let restored = unit.leave_out(-1);
        let done = folded?;
        restored?;
        self.stats.add(|s| s.grans_preagg_net += u64::from(done));
        Ok(done)
    }
    fn offer(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
        let done = self.answer(unit)?;
        let missed = !done && could_leave_out(&self.row_preds, unit)?;
        self.stats.add(|s| {
            s.grans_preagg += u64::from(done);
            s.grans_except_read += u64::from(missed);
        });
        Ok(done)
    }
}
#[allow(missing_debug_implementations)]
pub(crate) struct UnCountState {
    sink: SiftF1UnitSinkC,
    seg: SegCountState,
    test: *const c_void,
}
pub(crate) fn register_cube(state: UnCubeState, offer: UnitOffer) -> Result<*const SiftF1UnitSinkC, SiftError> {
    // SAFETY: the current context owns the boxed state, which nothing else has seen yet.
    unsafe {
        let raw = register_box(cur_mcxt(), state)?;
        (*raw).sink = SiftF1UnitSinkC { offer: Some(offer), arg: raw.cast() };
        Ok(&raw const (*raw).sink)
    }
}
/// # Safety
/// `arg` is the state of a live sink of `register_cube`.
pub(crate) unsafe fn sift_rs_f1_un_cube_offer(arg: *mut c_void, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
    unsafe { &mut *arg.cast::<UnCubeState>() }.offer(unit)
}
/// # Safety
/// `next` is null or a sink, `pipe` a pipe and `test` an element test; they and the counters outlive the current context.
pub(crate) unsafe fn register_count(
    next: *const SiftF1UnitSinkC,
    pipe: *const CSiftAggPipe,
    stats: *mut c_void,
    test: *const c_void,
    offer: UnitOffer,
) -> Result<*const SiftF1UnitSinkC, SiftError> {
    unsafe {
        let sink = SiftF1UnitSinkC { offer: Some(offer), arg: ptr::null_mut() };
        let seg = SegCountState::new(next, GroupRef::Pipe(pipe), ScanStats::new(stats));
        let raw = register_box(cur_mcxt(), UnCountState { sink, seg, test })?;
        (*raw).sink.arg = raw.cast();
        Ok(&raw const (*raw).sink)
    }
}
/// # Safety
/// `arg` is the state of a live sink of `register_count`.
pub(crate) unsafe fn sift_rs_f1_un_cnt_offer(arg: *mut c_void, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
    let UnCountState { seg, test, .. } = unsafe { &mut *arg.cast::<UnCountState>() };
    seg.offer(unit, || unsafe { unit.segment_elements(*test) })
}
