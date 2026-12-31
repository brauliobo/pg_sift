//! Stored cells of an unnest over Format 1: the sinks that answer a unit without reading its elements.
use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::src::SiftVecC;
use crate::abi::ws::{SiftF1ElemSpecC, SiftSrcUnitC};
use crate::core::ctest::SiftColPredC;
use crate::core::src_zone::SiftColPruneC;
use crate::engine::cube_abi::SiftF1UnitSinkC;
use crate::engine::pg::cube::unit_offer;
use crate::engine::pg::preagg_pred::preds_of;
use crate::engine::stored::UnitReader;
use crate::engine::unnest_driver::{
    ElementAggregate, UnCubeState, register_count, register_cube, sift_rs_f1_un_cnt_offer, sift_rs_f1_un_cube_offer,
};
use crate::engine::{
    ELEM_EACH, ELEM_EACH_TEXT, ELEM_MEMBERS, SAGG_C_F64, SAGG_COUNT_STAR, SAGG_E_ELEMS_TEXT, SAGG_E_RECORDSET,
    SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LT,
};
use crate::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggPipe, CSiftAggSpec};
use crate::execution_kernels::unnest_plan_ffi::CSiftUnEmit;
use crate::host::{sift_agg_class, sift_agg_elem_leaf_pred, sift_agg_ext_required_elems};
use crate::leaf::predicate_hooks::rd_layout_try;
use crate::root::pg_callbacks::{list_at, list_len, palloc_cur};
use crate::store_run::sift_f1_reader_of;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::acc::Acc;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;

/// The run that stored cells feed. The pointers live as long as the sink.
#[derive(Debug)]
pub struct CellSinkSpec<'a> {
    pub emitter: *mut c_void,
    pub elem_eval: *mut c_void,
    pub stats: *mut c_void,
    pub host: *mut HostRel,
    pub elems: &'a SiftF1ElemSpecC,
    pub elem_types: &'a [u32],
    pub counts: bool,
}

unsafe fn alloc_array<T>(n: usize) -> Result<*mut T, SiftError> {
    // SAFETY: allocates zeroed memory in the current context.
    Ok(unsafe { palloc_cur(n * size_of::<T>(), true)? }.cast())
}

/// The sink that answers units from their stored cells, or null when the query needs the rows.
///
/// # Safety
/// The pointers of `run` are live and `host` is an open Format 1 relation that stores `run.elems`.
pub unsafe fn cell_sink(run: &CellSinkSpec<'_>) -> Result<*const c_void, SiftError> {
    unsafe {
        let emitter = &*run.emitter.cast::<CSiftUnEmit>();
        let spec = &*emitter.spec.cast::<CSiftAggSpec>();
        let ext = &*spec.ext;
        let cells = cube_sink(run, spec, ext)?;
        if !run.counts {
            return Ok(cells.cast());
        }
        let pred = counted_element(spec, ext)?;
        if pred.is_null() {
            return Ok(cells.cast());
        }
        Ok(register_count(cells, emitter.pipe.cast(), run.stats, pred, un_count_offer)?.cast())
    }
}
unsafe fn cube_sink(
    run: &CellSinkSpec<'_>,
    spec: &CSiftAggSpec,
    ext: &CSiftAggExt,
) -> Result<*const SiftF1UnitSinkC, SiftError> {
    unsafe {
        let functions = [SAGG_E_RECORDSET, SAGG_E_ELEMS_TEXT, ELEM_MEMBERS, ELEM_EACH, ELEM_EACH_TEXT];
        if ext.ndims != 0 || run.elems.image != 0 || !functions.contains(&ext.elem.r#fn) {
            return Ok(ptr::null());
        }
        let served = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 10, p0: ptr::from_ref(spec).cast_mut(), p1: run.elem_eval, b1: false)
            .try_run()?;
        if !served.b0 {
            return Ok(ptr::null());
        }
        let row_preds = if ext.heap_where.is_null() {
            Some(Vec::new())
        } else {
            let layout = rd_layout_try(sift_f1_reader_of(spec.is_table), run.host)?;
            preds_of(
                &*run.host.cast(),
                &*layout.cast(),
                sift_pg_base::pg::borrow::PgListRef::from_raw(ext.heap_where.cast()),
            )?
        };
        let Some(row_preds) = row_preds else { return Ok(ptr::null()) };
        let aggregates = spec.calls.iter().map(|call| ElementAggregate {
            kind: call.kind as c_int,
            src: call.arg.src as c_int,
            slot: call.arg.slot,
            is_f64: sift_agg_class(call.arg.typid) as u32 == SAGG_C_F64,
        });
        let state = UnCubeState::new(run, ext, served.u64s_0, aggregates.collect(), row_preds)?;
        register_cube(state, un_cube_offer)
    }
}
unsafe fn counted_element(spec: &CSiftAggSpec, ext: &CSiftAggExt) -> Result<*const c_void, SiftError> {
    unsafe {
        let test = &ext.test[0];
        let plain = spec.keys.count() == 0
            && spec.calls.count() == 1
            && spec.calls[0].kind == SAGG_COUNT_STAR
            && spec.calls[0].fclause == 0
            && spec.sets.count() == 0
            && spec.nfilters == 0
            && spec.funcs.is_empty()
            && spec.text_queries.is_null()
            && spec.jsonqual.is_null()
            && spec.vqual.is_null()
            && spec.pgexpr.is_null()
            && spec.indexqual.is_null()
            && !(spec.rows || spec.is_table || spec.tid_range);
        let one_test = ext.row_tests
            && ext.ndims == 0
            && ext.nrcol == 0
            && ext.resid.is_null()
            && ext.nstreams == 0
            && ext.r#where.is_null()
            && ext.elem_where.is_null()
            && ext.ntests == 1
            && test.need == 1
            && test.ncmps == 0;
        if !plain || !one_test {
            return Ok(ptr::null());
        }
        let parts = list_at(list_at(ext.test_quals.cast(), 0).cast(), 0);
        if list_len(parts.cast()) != 1 || list_len(list_at(parts.cast(), 0).cast()) != 1 {
            return Ok(ptr::null());
        }
        let (preds, _) = required_elements(ext)?;
        Ok(if preds.len() == 1 { preds.as_ptr().cast() } else { ptr::null() })
    }
}
/// The element values that a row must have, and whether the query calls a function on every element.
unsafe fn required_elements(ext: &CSiftAggExt) -> Result<(&'static [SiftColPredC], bool), SiftError> {
    unsafe {
        let mut calls = false;
        let clauses = sift_agg_ext_required_elems(ext, 0, &mut calls);
        let most = list_len(clauses.cast()) as usize;
        let (preds, values) = (alloc_array::<SiftColPredC>(most.max(1))?, alloc_array::<SiftColValueC>(most.max(1))?);
        let mut n = 0;
        for clause in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(clauses.cast()) {
            n += usize::from(sift_agg_elem_leaf_pred(
                &ext.elem,
                clause.cast(),
                preds.add(n).cast(),
                values.add(n).cast(),
            ));
        }
        Ok((opt_slice(preds, n), calls))
    }
}
/// The test that a unit passes when one of its rows can have the required elements, or null for no test.
///
/// # Safety
/// `ext` points to the live unnest extension of an aggregate.
pub unsafe fn required_element_test(ext: *const c_void) -> Result<*const SiftColPruneC, SiftError> {
    unsafe {
        let ext = &*ext.cast::<CSiftAggExt>();
        let (preds, calls) = required_elements(ext)?;
        if preds.is_empty() {
            return Ok(ptr::null());
        }
        let held = alloc_array::<SiftColPredC>(2)?;
        *held = SiftColPredC {
            col: ext.elem.group_leaf,
            op: SIFT_COL_CMP_LT as _,
            nvals: 1,
            vals: alloc_array::<SiftColValueC>(1)?,
            ..FromZeros::new_zeroed()
        };
        *held.add(1) =
            SiftColPredC { col: ext.elem.group_leaf, op: SIFT_COL_CMP_ISNULL as _, ..FromZeros::new_zeroed() };
        let all_of = |preds: *const SiftColPredC, npreds: usize| SiftColPruneC {
            preds,
            npreds: npreds as c_int,
            ..FromZeros::new_zeroed()
        };
        let kids = alloc_array::<SiftColPruneC>(3)?;
        *kids = all_of(preds.as_ptr(), preds.len());
        *kids.add(1) = all_of(held, 1);
        *kids.add(2) = all_of(held.add(1), 1);
        let test = alloc_array::<SiftColPruneC>(1)?;
        *test = SiftColPruneC { any: true, nkids: if calls { 3 } else { 2 }, kids, ..FromZeros::new_zeroed() };
        Ok(test)
    }
}
pub(crate) unsafe fn sift_cpg_un_cube_has_rollup(rd: *const c_void) -> bool {
    let mut r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast_mut());
    let _ = unsafe { r.try_call() };
    r.b0
}
/// The way of element groups into the pipe of their aggregate, past the tests on the elements.
#[derive(Debug)]
pub(crate) struct ElementEmitter {
    emitter: *mut c_void,
    tests: *mut c_void,
    keep: [u64; SIFT_VEC_WORDS + 1],
}
impl ElementEmitter {
    /// # Safety
    /// `emitter` is an emitter, and `tests` null or the tests of its elements; both outlive the value.
    pub(crate) const unsafe fn new(emitter: *mut c_void, tests: *mut c_void) -> Self {
        Self { emitter, tests, keep: [0; SIFT_VEC_WORDS + 1] }
    }
    pub(crate) fn pipe(&self) -> *const CSiftAggPipe {
        unsafe { (*self.emitter.cast::<CSiftUnEmit>()).pipe.cast() }
    }
    pub(crate) fn emit(&mut self, columns: &mut [SiftVecC], states: &[Acc], n: usize) -> Result<(), SiftError> {
        self.keep.fill(0);
        let (ev, states) = (columns.as_mut_ptr(), states.as_ptr().cast_mut());
        if self.tests.is_null() {
            for i in 0..n {
                self.keep[i >> 6] |= 1u64 << (i & 63);
            }
        } else {
            let tests = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 6, p0: self.tests, p1: ev, u32s_0: n as u32, p3: self.keep.as_mut_ptr(), b1: true);
            unsafe { tests.try_run() }?;
        }
        let mut emit = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: self.emitter, p1: ev, p2: self.keep.as_mut_ptr(), p3: states, u32s_0: n as u32);
        unsafe { emit.try_call() }
    }
}
pub(crate) unsafe fn sift_cpg_f1rd_seg_elem_count(
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    pred: *const c_void,
) -> Result<Option<u64>, SiftError> {
    let r = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 12, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut(), p3: pred.cast_mut())
            .try_run()?
    };
    Ok(r.b0.then_some(r.u64s_0))
}
unit_offer!(un_cube_offer, sift_rs_f1_un_cube_offer);
unit_offer!(un_count_offer, sift_rs_f1_un_cnt_offer);
