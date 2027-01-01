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
    ElementAggregate, UnCubeState, register_count, register_sink, sift_rs_f1_un_cnt_offer, sift_rs_f1_un_cube_offer,
};
use crate::engine::{
    ELEM_EACH, ELEM_EACH_TEXT, ELEM_MEMBERS, SAGG_C_F64, SAGG_COUNT_STAR, SAGG_E_ELEMS_TEXT, SAGG_E_RECORDSET,
    SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LT,
};
use crate::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggPipe, CSiftAggSpec};
use crate::execution_kernels::unnest_plan_ffi::CSiftUnEmit;
use crate::host::{sift_agg_class, sift_agg_elem_leaf_pred, sift_agg_ext_required_elems};
use crate::leaf::predicate_hooks::rd_layout_try;
use crate::store_run::reader_for;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::acc::Acc;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::handles::SiftAggElemEval;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;

/// The run that stored cells feed. The pointers live as long as the sink.
#[derive(Debug)]
pub struct CellSinkSpec<'a> {
    pub emitter: &'a mut CSiftUnEmit,
    pub elem_eval: Option<&'a SiftAggElemEval>,
    pub stats: &'a mut crate::execution_kernels::agg_abi::CSiftAggScanStats,
    pub host: &'a HostRel,
    pub elems: &'a SiftF1ElemSpecC,
    pub elem_types: &'a [u32],
    pub counts: bool,
}

/// The sink that answers units from their stored cells, or null when the query needs the rows.
///
/// # Safety
/// The pointers of `run` are live and `host` is an open Format 1 relation that stores `run.elems`.
pub unsafe fn cell_sink<'a>(
    cx: McxtRef<'a>,
    run: &mut CellSinkSpec<'_>,
) -> Result<Option<&'a SiftF1UnitSinkC>, SiftError> {
    unsafe {
        let spec = &*run.emitter.spec.cast::<CSiftAggSpec>();
        let ext = &*spec.ext;
        let pipe = run.emitter.pipe;
        let cells = cube_sink(cx, run, spec, ext)?;
        if !run.counts {
            return Ok(cells);
        }
        let Some(pred) = counted_element(cx, spec, ext)? else { return Ok(cells) };
        Ok(Some(register_count(cx, cells, &*pipe.cast(), run.stats, pred, un_count_offer)?))
    }
}
unsafe fn cube_sink<'a>(
    cx: McxtRef<'a>,
    run: &mut CellSinkSpec<'_>,
    spec: &CSiftAggSpec,
    ext: &CSiftAggExt,
) -> Result<Option<&'a SiftF1UnitSinkC>, SiftError> {
    unsafe {
        let functions = [SAGG_E_RECORDSET, SAGG_E_ELEMS_TEXT, ELEM_MEMBERS, ELEM_EACH, ELEM_EACH_TEXT];
        if ext.ndims != 0 || run.elems.image != 0 || !functions.contains(&ext.elem.r#fn) {
            return Ok(None);
        }
        let served = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 10, p0: ptr::from_ref(spec).cast_mut(), p1: run.elem_eval.map_or(ptr::null_mut(),SiftAggElemEval::as_ptr), b1: false)
            .try_run()?;
        if !served.b0 {
            return Ok(None);
        }
        let row_preds = if ext.heap_where.is_null() {
            Some(Vec::new())
        } else {
            let layout = rd_layout_try(reader_for(spec.is_table), run.host.as_ptr())?;
            preds_of(run.host, &*layout.cast(), sift_pg_base::pg::borrow::PgListRef::from_raw(ext.heap_where.cast()))?
        };
        let Some(row_preds) = row_preds else { return Ok(None) };
        let aggregates = spec.calls.iter().map(|call| ElementAggregate {
            kind: call.kind as c_int,
            src: call.arg.src as c_int,
            slot: call.arg.slot,
            is_f64: sift_agg_class(call.arg.typid) as u32 == SAGG_C_F64,
        });
        let state = UnCubeState::new(run, ext, served.u64s_0, aggregates.collect(), row_preds)?;
        register_sink(cx, state, un_cube_offer).map(Some)
    }
}
unsafe fn counted_element<'a>(
    cx: McxtRef<'a>,
    spec: &CSiftAggSpec,
    ext: &CSiftAggExt,
) -> Result<Option<&'a SiftColPredC>, SiftError> {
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
            return Ok(None);
        }
        let parts = crate::pg::list_nth::<sift_abi::PgNode>(
            crate::pg::list_nth::<sift_abi::PgNode>(ext.test_quals.cast(), 0).unwrap_or(core::ptr::null_mut()).cast(),
            0,
        )
        .unwrap_or(core::ptr::null_mut());
        if crate::pg::list_len(parts.cast()) != 1
            || crate::pg::list_len(
                crate::pg::list_nth::<sift_abi::PgNode>(parts.cast(), 0).unwrap_or(core::ptr::null_mut()).cast(),
            ) != 1
        {
            return Ok(None);
        }
        let (preds, _) = required_elements(cx, ext)?;
        Ok(if let [pred] = preds { Some(pred) } else { None })
    }
}
/// The element values that a row must have, and whether the query calls a function on every element.
unsafe fn required_elements<'a>(cx: McxtRef<'a>, ext: &CSiftAggExt) -> Result<(&'a [SiftColPredC], bool), SiftError> {
    unsafe {
        let mut calls = false;
        let clauses = sift_agg_ext_required_elems(ext, 0, &mut calls);
        let most = (crate::pg::list_len(clauses.cast()) as i32) as usize;
        let (preds, values) =
            (cx.alloc_zeroed_slice::<SiftColPredC>(most)?, cx.alloc_zeroed_slice::<SiftColValueC>(most)?);
        let mut n = 0;
        for clause in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(clauses.cast()) {
            n += usize::from(sift_agg_elem_leaf_pred(
                &ext.elem,
                clause.cast(),
                ptr::from_mut(&mut preds[n]).cast(),
                ptr::from_mut(&mut values[n]).cast(),
            ));
        }
        Ok((&preds[..n], calls))
    }
}
/// The test that a unit passes when one of its rows can have the required elements, or null for no test.
///
/// # Safety
/// `ext` points to the live unnest extension of an aggregate.
pub unsafe fn required_element_test<'a>(
    cx: McxtRef<'a>,
    ext: &CSiftAggExt,
) -> Result<Option<&'a SiftColPruneC>, SiftError> {
    let (preds, calls) = unsafe { required_elements(cx, ext)? };
    if preds.is_empty() {
        return Ok(None);
    }
    let held = cx.alloc([
        SiftColPredC {
            col: ext.elem.group_leaf,
            op: SIFT_COL_CMP_LT as _,
            nvals: 1,
            vals: cx.alloc(SiftColValueC::new_zeroed())?,
            ..FromZeros::new_zeroed()
        },
        SiftColPredC { col: ext.elem.group_leaf, op: SIFT_COL_CMP_ISNULL as _, ..FromZeros::new_zeroed() },
    ])?;
    let all_of =
        |p: &[SiftColPredC]| SiftColPruneC { preds: p.as_ptr(), npreds: p.len() as c_int, ..FromZeros::new_zeroed() };
    let kids = cx.alloc([all_of(preds), all_of(&held[..1]), all_of(&held[1..])])?;
    Ok(Some(cx.alloc(SiftColPruneC {
        any: true,
        nkids: if calls { 3 } else { 2 },
        kids: kids.as_ptr(),
        ..FromZeros::new_zeroed()
    })?))
}
pub(crate) fn sift_cpg_un_cube_has_rollup(unit: &UnitReader<'_>) -> bool {
    let (rd, _, _) = unit.raw_parts();
    let mut r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast_mut());
    let _ = unsafe { r.try_call() };
    r.b0
}
/// The way of element groups into the pipe of their aggregate, past the tests on the elements.
#[derive(Debug)]
pub(crate) struct ElementEmitter {
    emitter: *mut CSiftUnEmit,
    tests: *mut SiftAggElemEval,
    keep: [u64; SIFT_VEC_WORDS + 1],
}
impl ElementEmitter {
    /// # Safety
    /// `emitter` is an emitter, and `tests` null or the tests of its elements; both outlive the value.
    pub(crate) unsafe fn new(emitter: &mut CSiftUnEmit, tests: Option<&SiftAggElemEval>) -> Self {
        Self { emitter, tests: tests.map_or(ptr::null_mut(), SiftAggElemEval::as_ptr), keep: [0; SIFT_VEC_WORDS + 1] }
    }
    pub(crate) fn pipe(&self) -> &CSiftAggPipe {
        unsafe { &*(*self.emitter).pipe.cast() }
    }
    pub(crate) fn emit(&mut self, columns: &mut [SiftVecC], states: &[Acc], n: usize) -> Result<(), SiftError> {
        self.keep.fill(0);
        let (ev, states) = (columns.as_mut_ptr(), states.as_ptr().cast_mut());
        if self.tests.is_null() {
            self.keep[..SIFT_VEC_WORDS].copy_from_slice(&crate::engine::misc_orch::first_rows(n));
        } else {
            let tests = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 6, p0: self.tests, p1: ev, u32s_0: n as u32, p3: self.keep.as_mut_ptr(), b1: true);
            unsafe { tests.try_run() }?;
        }
        let mut emit = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: self.emitter, p1: ev, p2: self.keep.as_mut_ptr(), p3: states, u32s_0: n as u32);
        unsafe { emit.try_call() }
    }
}
pub(crate) unsafe fn sift_cpg_f1rd_seg_elem_count(
    reader: &UnitReader<'_>,
    pred: &SiftColPredC,
) -> Result<Option<u64>, SiftError> {
    let (rd, src, unit) = reader.raw_parts();
    let r = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 12, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut(), p3: ptr::from_ref(pred).cast_mut())
            .try_run()?
    };
    Ok(r.b0.then_some(r.u64s_0))
}
unit_offer!(un_cube_offer, sift_rs_f1_un_cube_offer);
unit_offer!(un_count_offer, sift_rs_f1_un_cnt_offer);
