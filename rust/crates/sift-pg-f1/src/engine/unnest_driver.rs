use crate::abi::src::SiftVecC;
use crate::abi::ws::SiftSrcUnitC;
use crate::engine::cube_abi::{
    SiftF1UnitSinkC, register_box, sift_cpg_f1_agg_takes_cells, sift_cpg_f1_stats_add, sift_cpg_f1rd_unit_agg,
    sift_cpg_f1rd_unit_except, sift_cpg_f1rd_unit_rollup, sift_cpg_f1rd_unit_rows, zero_rollup, zero_unit_agg,
    zero_vec,
};
use crate::engine::cube_sinks::{
    GroupRef, SegCountState, sift_rs_f1_zone_tests_keep_except, sift_rs_f1_zone_tests_net,
};
use crate::engine::preagg_orch::{SiftF1PredC, SiftStrViewC};
use crate::engine::unnest_orch::{sift_rs_eng_un_cube_bind, sift_rs_eng_un_cube_run_tuples};
use crate::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggPipe};
use crate::execution_kernels::unnest_plan_ffi::CSiftUnEmit;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_reset;
use crate::root::pg_callbacks::cur_mcxt;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::SIFT_AGG_XELEM_COLS;
use sift_pg_base::guard::opt_slice;
const SIFT_F1_ZONE_READ: c_int = -2;
type OfferFn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *const SiftSrcUnitC) -> bool;
#[derive(Copy, Clone, Debug)]
pub(crate) struct CubeAggregate {
    pub kind: c_int,
    pub src: c_int,
    pub slot: c_int,
    pub is_f64: bool,
}
use crate::engine::pg::unnest::{
    CellSinkSpec, sift_cpg_f1rd_seg_elem_count, sift_cpg_un_cube_emit, sift_cpg_un_cube_has_rollup,
};
#[repr(C)]
#[allow(missing_debug_implementations)]
pub(crate) struct UnCubeState {
    sink: SiftF1UnitSinkC,
    emitter: *mut c_void,
    elem_eval: *mut c_void,
    pipe: *const CSiftAggPipe,
    stats: *mut c_void,
    list: c_int,
    nel: usize,
    dims: u64,
    col_leaf: [c_int; SIFT_AGG_XELEM_COLS],
    evtype: [c_int; SIFT_AGG_XELEM_COLS],
    cdim: [c_int; SIFT_AGG_XELEM_COLS],
    agg_kind: Vec<c_int>,
    agg_src: Vec<c_int>,
    agg_slot: Vec<c_int>,
    agg_is_f64: Vec<bool>,
    meas: Vec<c_int>,
    row_preds: Vec<SiftF1PredC>,
    cx: *mut HostMemCtx,
    acc: Vec<Acc>,
    ev_data: Vec<Vec<SiftStrViewC>>,
    ev_valid: Vec<Vec<u64>>,
    ev: [SiftVecC; SIFT_AGG_XELEM_COLS],
    keep: [u64; SIFT_VEC_WORDS + 1],
}
struct UnCubeRunCtx {
    c: *mut UnCubeState,
    err: Option<SiftError>,
}
unsafe fn un_cube_strview_cb(cp: *mut c_void, e: c_int, row: u32, dict: *const c_void, code: u32) {
    let ctx = unsafe { &mut *cp.cast::<UnCubeRunCtx>() };
    if ctx.err.is_some() {
        return;
    }
    let c = unsafe { &mut *ctx.c };
    let sv = &mut c.ev_data[e as usize][row as usize] as *mut SiftStrViewC;
    if let Err(err) = unsafe {
        crate::store_run::elem::f1_strview_impl(c.cx, &mut *sv, &*dict.cast::<crate::abi::ws::SiftSrcDictC>(), code)
    } {
        ctx.err = Some(err);
    }
}
unsafe extern "C" fn un_cube_emit_cb(cp: *mut c_void, n: u32) {
    let ctx = unsafe { &mut *cp.cast::<UnCubeRunCtx>() };
    if ctx.err.is_some() {
        return;
    }
    let c = unsafe { &mut *ctx.c };
    let ev = &mut c.ev[..c.nel];
    if let Err(err) = unsafe { sift_cpg_un_cube_emit(c.emitter, c.elem_eval, ev, &mut c.keep, c.acc.as_ptr(), n) } {
        ctx.err = Some(err);
    }
}
impl UnCubeState {
    pub(crate) unsafe fn new(
        run: &CellSinkSpec<'_>,
        ext: &CSiftAggExt,
        dims: u64,
        aggregates: Vec<CubeAggregate>,
        row_preds: Vec<SiftF1PredC>,
    ) -> Result<Self, SiftError> {
        let nel = ext.elem.ncols.max(0) as usize;
        let cx = unsafe { create_context(cur_mcxt(), c"sift f1 unnest rollup", false)? };
        let mut ev = [zero_vec(); SIFT_AGG_XELEM_COLS];
        let mut evtype = [0; SIFT_AGG_XELEM_COLS];
        for ((v, t), &elem_type) in ev.iter_mut().zip(&mut evtype).zip(&run.elem_types[..nel]) {
            *t = elem_type as c_int;
            v.dense = true;
            v.r#type = *t;
        }
        let slots = aggregates.len().max(1);
        Ok(Self {
            sink: SiftF1UnitSinkC { offer: None, arg: ptr::null_mut() },
            emitter: run.emitter,
            elem_eval: run.elem_eval,
            pipe: unsafe { (*run.emitter.cast::<CSiftUnEmit>()).pipe.cast() },
            stats: run.stats,
            list: run.elems.group_leaf,
            nel,
            dims,
            col_leaf: ext.elem.col_leaf,
            evtype,
            cdim: [0; SIFT_AGG_XELEM_COLS],
            agg_kind: aggregates.iter().map(|a| a.kind).collect(),
            agg_src: aggregates.iter().map(|a| a.src).collect(),
            agg_slot: aggregates.iter().map(|a| a.slot).collect(),
            agg_is_f64: aggregates.iter().map(|a| a.is_f64).collect(),
            meas: vec![0; slots],
            row_preds,
            cx,
            acc: vec![Acc::default(); SIFT_VEC_LEN * slots],
            ev_data: vec![vec![SiftStrViewC::default(); SIFT_VEC_LEN + 4]; nel],
            ev_valid: vec![vec![0u64; SIFT_VEC_WORDS + 1]; nel],
            ev,
            keep: [0; SIFT_VEC_WORDS + 1],
        })
    }
    fn offer(&mut self, rd: *const c_void, src: *mut u8, unit: &SiftSrcUnitC) -> Result<bool, SiftError> {
        unsafe {
            let mut except: c_int = -1;
            let mut cols_ok = true;
            for col in 0..self.nel {
                let mut z = zero_unit_agg();
                if !sift_cpg_f1rd_unit_agg(rd, src.cast(), unit, self.col_leaf[col], &mut z)? {
                    cols_ok = false;
                    break;
                }
            }
            let mut done = unit.nsu == 0
                && sift_cpg_un_cube_has_rollup(rd)
                && sift_cpg_f1_agg_takes_cells((*self.pipe).group)
                && cols_ok;
            if done {
                done = sift_cpg_f1rd_unit_rows(rd, src.cast(), unit)? >= 0;
            }
            if done && !self.row_preds.is_empty() {
                let mut net = SIFT_F1_ZONE_READ;
                sift_rs_f1_zone_tests_net(
                    self.row_preds.as_ptr(),
                    self.row_preds.len() as c_int,
                    rd,
                    src.cast(),
                    unit,
                    &mut net,
                )?;
                except = net;
                done = except != SIFT_F1_ZONE_READ;
            }
            if done && except >= 0 {
                done = sift_cpg_f1rd_unit_except(rd, src.cast(), unit, except)?;
            }
            if done {
                let mut r = zero_rollup();
                let rok = sift_cpg_f1rd_unit_rollup(rd, src.cast(), unit, self.list, ptr::null(), &mut r)?;
                let bound = rok
                    && sift_rs_eng_un_cube_bind(
                        &r,
                        self.nel as c_int,
                        self.dims,
                        self.col_leaf.as_ptr(),
                        self.evtype.as_ptr(),
                        self.cdim.as_mut_ptr(),
                        self.agg_kind.len() as c_int,
                        self.agg_kind.as_ptr(),
                        self.agg_src.as_ptr(),
                        self.agg_slot.as_ptr(),
                        self.agg_is_f64.as_ptr(),
                        self.meas.as_mut_ptr(),
                    );
                if !bound {
                    done = false;
                } else {
                    host_mcxt_reset(self.cx)?;
                    let mut ev_data: [*mut c_void; SIFT_AGG_XELEM_COLS] = [ptr::null_mut(); SIFT_AGG_XELEM_COLS];
                    let mut ev_valid: [*mut u64; SIFT_AGG_XELEM_COLS] = [ptr::null_mut(); SIFT_AGG_XELEM_COLS];
                    for e in 0..self.nel {
                        ev_data[e] = self.ev_data[e].as_mut_ptr().cast();
                        ev_valid[e] = self.ev_valid[e].as_mut_ptr();
                        self.ev[e].data = ev_data[e].cast();
                        self.ev[e].valid = ev_valid[e];
                    }
                    let mut rctx = UnCubeRunCtx { c: self as *mut UnCubeState, err: None };
                    sift_rs_eng_un_cube_run_tuples(
                        &r,
                        self.nel as c_int,
                        self.dims,
                        self.cdim.as_ptr(),
                        ev_data.as_ptr(),
                        ev_valid.as_ptr(),
                        SIFT_VEC_LEN as u32,
                        SIFT_VEC_WORDS,
                        self.agg_kind.len() as c_int,
                        self.agg_kind.as_ptr(),
                        self.agg_is_f64.as_ptr(),
                        self.meas.as_ptr(),
                        self.acc.as_mut_ptr(),
                        un_cube_strview_cb,
                        un_cube_emit_cb,
                        (&raw mut rctx).cast(),
                    );
                    if let Some(err) = rctx.err {
                        if except >= 0 {
                            let _ = sift_cpg_f1rd_unit_except(rd, src.cast(), unit, -1);
                        }
                        return Err(err);
                    }
                    if except >= 0 {
                        sift_cpg_f1_stats_add(self.stats.cast(), 0, 0, 0, 0, 1, 0);
                    }
                }
                if except >= 0 {
                    sift_cpg_f1rd_unit_except(rd, src.cast(), unit, -1)?;
                }
            }
            let mut ke = false;
            if !done && !self.row_preds.is_empty() {
                sift_rs_f1_zone_tests_keep_except(
                    opt_slice(self.row_preds.as_ptr(), (self.row_preds.len() as c_int).max(0) as usize),
                    rd,
                    src.cast(),
                    unit,
                    &mut ke,
                )?;
            }
            sift_cpg_f1_stats_add(self.stats.cast(), 0, u64::from(done), 0, 0, 0, u64::from(ke));
            Ok(done)
        }
    }
}
#[repr(C)]
#[allow(missing_debug_implementations)]
pub(crate) struct UnCountState {
    sink: SiftF1UnitSinkC,
    seg: SegCountState,
    pred_ptr: *const c_void,
}
pub(crate) fn register_cube(state: UnCubeState, offer: OfferFn) -> Result<*const c_void, SiftError> {
    // SAFETY: the current context owns the boxed state, which nothing else has seen yet.
    let raw = unsafe {
        let raw = register_box(cur_mcxt(), state)?;
        (*raw).sink = SiftF1UnitSinkC { offer: Some(offer), arg: raw.cast() };
        raw
    };
    Ok(raw.cast())
}
pub(crate) unsafe fn sift_rs_f1_un_cube_offer(
    arg: *mut UnCubeState,
    rd: *const c_void,
    src: *mut u8,
    unit: &SiftSrcUnitC,
) -> Result<bool, SiftError> {
    unsafe { &mut *arg }.offer(rd, src, unit)
}
pub(crate) fn register_count(
    next: *const SiftF1UnitSinkC,
    pipe: *const CSiftAggPipe,
    stats: *mut c_void,
    pred_ptr: *const c_void,
    offer: OfferFn,
) -> Result<*const c_void, SiftError> {
    let state = UnCountState {
        sink: SiftF1UnitSinkC { offer: Some(offer), arg: ptr::null_mut() },
        seg: SegCountState::new(next, GroupRef::Pipe(pipe), stats),
        pred_ptr,
    };
    // SAFETY: the current context owns the boxed state, which nothing else has seen yet.
    let raw = unsafe {
        let raw = register_box(cur_mcxt(), state)?;
        (*raw).sink.arg = raw.cast();
        raw
    };
    Ok(raw.cast())
}
pub(crate) unsafe fn sift_rs_f1_un_cnt_offer(
    arg: *mut UnCountState,
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
) -> Result<bool, SiftError> {
    let c = unsafe { &mut *arg };
    let pred = c.pred_ptr;
    c.seg.offer(rd, src.cast(), unit, || unsafe { sift_cpg_f1rd_seg_elem_count(rd, src, unit, pred) })
}
