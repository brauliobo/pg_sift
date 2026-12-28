use crate::abi::src::SiftVecC;
use crate::abi::ws::SiftSrcUnitC;
use crate::common::host_out;
use crate::engine::cube_abi::{
    SiftCpgF1rdUnitRollupArgs, SiftF1UnitSinkC, copy_slice, register_box,
    sift_cpg_f1_agg_takes_cells, sift_cpg_f1_stats_add, sift_cpg_f1rd_unit_agg,
    sift_cpg_f1rd_unit_except, sift_cpg_f1rd_unit_rollup, sift_cpg_f1rd_unit_rows, zero_rollup,
    zero_unit_agg, zero_vec,
};
use crate::engine::cube_sinks::{
    GroupRef, SegCountState, sift_rs_f1_zone_tests_keep_except, sift_rs_f1_zone_tests_net,
};
use crate::engine::preagg_orch::{AggAccC, SiftF1PredC, SiftStrViewC};
use crate::engine::unnest_orch::{
    SiftRsEngUnCubeBindArgs, SiftRsEngUnCubeRunTuplesArgs, sift_rs_eng_un_cube_bind,
    sift_rs_eng_un_cube_run_tuples,
};
use crate::execution_kernels::agg_abi::CSiftAggPipe;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_reset;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::SIFT_AGG_XELEM_COLS;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
const SIFT_F1_ZONE_READ: c_int = -2;
#[derive(Debug)]
pub struct UnCubeBindInC {
    pub u: *mut c_void,
    pub pipe: *const CSiftAggPipe,
    pub stats: *mut c_void,
    pub list: c_int,
    pub nel: c_int,
    pub dims: u64,
    pub col_leaf: [c_int; SIFT_AGG_XELEM_COLS],
    pub etype: [c_int; SIFT_AGG_XELEM_COLS],
    pub naggs: c_int,
    pub agg_kind: *const c_int,
    pub agg_src: *const c_int,
    pub agg_slot: *const c_int,
    pub agg_is_f64: *const bool,
    pub row_preds: *const SiftF1PredC,
    pub nrow_preds: c_int,
    pub offer_tramp:
        unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *const SiftSrcUnitC) -> bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct UnCountBindInC {
    pub pipe: *const CSiftAggPipe,
    pub stats: *mut c_void,
    pub pred_ptr: *const c_void,
    pub offer_tramp:
        unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *const SiftSrcUnitC) -> bool,
}
use crate::engine::pg::unnest::{
    sift_cpg_f1rd_seg_elem_count, sift_cpg_un_cube_emit, sift_cpg_un_cube_has_rollup,
};
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct UnCubeState {
    sink: SiftF1UnitSinkC,
    u: *mut c_void,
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
    acc: Vec<AggAccC>,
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
        crate::store_run::elem::f1_strview_impl(
            c.cx,
            &mut *sv,
            &*dict.cast::<crate::abi::ws::SiftSrcDictC>(),
            code,
        )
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
    if let Err(err) = unsafe {
        sift_cpg_un_cube_emit(
            c.u.cast(),
            c.ev.as_mut_ptr(),
            c.nel as c_int,
            c.keep.as_mut_ptr(),
            c.acc.as_ptr(),
            n,
        )
    } {
        ctx.err = Some(err);
    }
}
impl UnCubeState {
    fn offer(
        &mut self,
        rd: *const c_void,
        src: *mut u8,
        unit: &SiftSrcUnitC,
    ) -> Result<bool, SiftError> {
        unsafe {
            let mut except: c_int = -1;
            let mut cols_ok = true;
            for col in 0..self.nel {
                let mut z = zero_unit_agg();
                let ok = host_out(false, |output, err| {
                    sift_cpg_f1rd_unit_agg(
                        rd,
                        src.cast(),
                        unit,
                        self.col_leaf[col],
                        &mut z,
                        output,
                        err,
                    )
                })?;
                if !ok {
                    cols_ok = false;
                    break;
                }
            }
            let mut done = unit.nsu == 0
                && sift_cpg_un_cube_has_rollup(rd)
                && sift_cpg_f1_agg_takes_cells((*self.pipe).group)
                && cols_ok;
            if done {
                let nrows = host_out(-1, |output, err| {
                    sift_cpg_f1rd_unit_rows(rd, src.cast(), unit, output, err)
                })?;
                done = nrows >= 0;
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
                let ex_ok = host_out(false, |output, err| {
                    sift_cpg_f1rd_unit_except(rd, src.cast(), unit, except, output, err)
                })?;
                done = ex_ok;
            }
            if done {
                let mut r = zero_rollup();
                let rok = host_out(false, |output, err| {
                    sift_cpg_f1rd_unit_rollup(SiftCpgF1rdUnitRollupArgs {
                        rd,
                        src: src.cast(),
                        u: unit,
                        list: self.list,
                        need: ptr::null(),
                        ru: &mut r,
                        out: output,
                        eb: err,
                    })
                })?;
                let bound = rok
                    && sift_rs_eng_un_cube_bind(SiftRsEngUnCubeBindArgs {
                        rr: &r,
                        nel: self.nel as c_int,
                        dims_mask: self.dims,
                        elem_leaf: self.col_leaf.as_ptr(),
                        elem_vtype: self.evtype.as_ptr(),
                        cdim_out: self.cdim.as_mut_ptr(),
                        naggs: self.agg_kind.len() as c_int,
                        agg_kind: self.agg_kind.as_ptr(),
                        agg_src: self.agg_src.as_ptr(),
                        agg_slot: self.agg_slot.as_ptr(),
                        agg_is_f64: self.agg_is_f64.as_ptr(),
                        meas_out: self.meas.as_mut_ptr(),
                    });
                if !bound {
                    done = false;
                } else {
                    host_mcxt_reset(self.cx)?;
                    let mut ev_data: [*mut c_void; SIFT_AGG_XELEM_COLS] =
                        [ptr::null_mut(); SIFT_AGG_XELEM_COLS];
                    let mut ev_valid: [*mut u64; SIFT_AGG_XELEM_COLS] =
                        [ptr::null_mut(); SIFT_AGG_XELEM_COLS];
                    for e in 0..self.nel {
                        ev_data[e] = self.ev_data[e].as_mut_ptr().cast();
                        ev_valid[e] = self.ev_valid[e].as_mut_ptr();
                        self.ev[e].data = ev_data[e].cast();
                        self.ev[e].valid = ev_valid[e];
                    }
                    let mut rctx = UnCubeRunCtx {
                        c: self as *mut UnCubeState,
                        err: None,
                    };
                    sift_rs_eng_un_cube_run_tuples(SiftRsEngUnCubeRunTuplesArgs {
                        r: &r,
                        nel: self.nel as c_int,
                        dims_mask: self.dims,
                        cdim: self.cdim.as_ptr(),
                        ev_data: ev_data.as_ptr(),
                        ev_valid: ev_valid.as_ptr(),
                        vec_len: SIFT_VEC_LEN as u32,
                        vec_words: SIFT_VEC_WORDS,
                        naggs: self.agg_kind.len() as c_int,
                        agg_kind: self.agg_kind.as_ptr(),
                        agg_is_f64: self.agg_is_f64.as_ptr(),
                        meas: self.meas.as_ptr(),
                        acc: self.acc.as_mut_ptr(),
                        strview_cb: un_cube_strview_cb,
                        emit_cb: un_cube_emit_cb,
                        ctx: (&raw mut rctx).cast(),
                    });
                    if let Some(err) = rctx.err {
                        if except >= 0 {
                            let mut dummy = false;
                            let _ = host_result!(sift_cpg_f1rd_unit_except(
                                rd,
                                src.cast(),
                                unit,
                                -1,
                                &mut dummy
                            ));
                        }
                        return Err(err);
                    }
                    if except >= 0 {
                        sift_cpg_f1_stats_add(self.stats.cast(), 0, 0, 0, 0, 1, 0);
                    }
                }
                if except >= 0 {
                    host_out(false, |output, err| {
                        sift_cpg_f1rd_unit_except(rd, src.cast(), unit, -1, output, err)
                    })?;
                }
            }
            let mut ke = false;
            if !done && !self.row_preds.is_empty() {
                sift_rs_f1_zone_tests_keep_except(
                    opt_slice(
                        self.row_preds.as_ptr(),
                        (self.row_preds.len() as c_int).max(0) as usize,
                    ),
                    rd,
                    src.cast(),
                    unit,
                    &mut ke,
                )?;
            }
            sift_cpg_f1_stats_add(
                self.stats.cast(),
                0,
                u64::from(done),
                0,
                0,
                0,
                u64::from(ke),
            );
            Ok(done)
        }
    }
}
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct UnCountState {
    sink: SiftF1UnitSinkC,
    seg: SegCountState,
    pred_ptr: *const c_void,
}
pub(crate) fn un_cube_create_impl(
    parent_cx: *mut HostMemCtx,
    b: &UnCubeBindInC,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let nel = b.nel.max(0) as usize;
        let naggs = b.naggs.max(0) as usize;
        let nrow_preds = b.nrow_preds.max(0) as usize;
        let cx = create_context(parent_cx, c"sift f1 unnest rollup", false)?;
        let mut ev_data = Vec::with_capacity(nel);
        let mut ev_valid = Vec::with_capacity(nel);
        let mut ev = [zero_vec(); SIFT_AGG_XELEM_COLS];
        for e in 0..nel {
            ev_data.push(vec![SiftStrViewC::default(); SIFT_VEC_LEN + 4]);
            ev_valid.push(vec![0u64; SIFT_VEC_WORDS + 1]);
            ev[e].dense = true;
            ev[e].r#type = b.etype[e];
        }
        let state = UnCubeState {
            sink: SiftF1UnitSinkC {
                offer: Some(b.offer_tramp),
                arg: ptr::null_mut(),
            },
            u: b.u,
            pipe: b.pipe,
            stats: b.stats,
            list: b.list,
            nel,
            dims: b.dims,
            col_leaf: b.col_leaf,
            evtype: b.etype,
            cdim: [0; SIFT_AGG_XELEM_COLS],
            agg_kind: copy_slice(b.agg_kind, naggs),
            agg_src: copy_slice(b.agg_src, naggs),
            agg_slot: copy_slice(b.agg_slot, naggs),
            agg_is_f64: copy_slice(b.agg_is_f64, naggs),
            meas: vec![0; naggs.max(1)],
            row_preds: copy_slice(b.row_preds, nrow_preds),
            cx,
            acc: vec![AggAccC::default(); SIFT_VEC_LEN * naggs.max(1)],
            ev_data,
            ev_valid,
            ev,
            keep: [0; SIFT_VEC_WORDS + 1],
        };
        let raw = register_box(parent_cx, state)?;
        (*raw).sink.arg = raw.cast();
        Ok(raw.cast())
    }
}
pub unsafe fn sift_rs_f1_un_cube_offer(
    arg: *mut UnCubeState,
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
) -> Result<(), SiftError> {
    let c = unsafe { &mut *arg.cast::<UnCubeState>() };
    let done = c.offer(rd, src, unsafe { &*unit })?;
    unsafe { *out_done = done };
    Ok(())
}
pub(crate) fn un_cnt_create_impl(
    parent_cx: *mut HostMemCtx,
    next: *const SiftF1UnitSinkC,
    b: &UnCountBindInC,
) -> Result<*mut c_void, SiftError> {
    let state = UnCountState {
        sink: SiftF1UnitSinkC {
            offer: Some(b.offer_tramp),
            arg: ptr::null_mut(),
        },
        seg: SegCountState::new(next, GroupRef::Pipe(b.pipe), b.stats),
        pred_ptr: b.pred_ptr,
    };
    let raw = register_box(parent_cx, state)?;
    unsafe { (*raw).sink.arg = raw.cast() };
    Ok(raw.cast())
}
pub unsafe fn sift_rs_f1_un_cnt_offer(
    arg: *mut UnCountState,
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
) -> Result<(), SiftError> {
    let c = unsafe { &mut *arg.cast::<UnCountState>() };
    let pred_ptr = c.pred_ptr;
    let done = c.seg.offer(rd, src.cast(), unit, || {
        let (rows, ok) = host_out((0u64, false), |(rows, ok), heb| unsafe {
            sift_cpg_f1rd_seg_elem_count(rd, src, unit, pred_ptr, rows, ok, heb)
        })?;
        Ok(ok.then_some(rows))
    })?;
    unsafe { *out_done = done };
    Ok(())
}
