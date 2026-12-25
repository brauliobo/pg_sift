//! Rust orchestration for Format 1 LATERAL unnest (`UnCube`, `UnCount`, `unnest_run`,
//! `unnest_run_arms`, `unnest_batch` helpers) replacing `f1_pg_eng_unnest_b.c` and
//! non-PG-AST logic from `f1_pg_eng_unnest_a.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{sift_cpg_mcxt_create, sift_host_pg_mcxt_reset};
use crate::r3_f1_bm_ffi::f1_engine::cube_abi::{
    SiftF1UnitSinkC, copy_slice, register_box, sift_cpg_f1_agg_takes_cells, sift_cpg_f1_stats_add,
    sift_cpg_f1rd_unit_agg, sift_cpg_f1rd_unit_except, sift_cpg_f1rd_unit_rollup,
    sift_cpg_f1rd_unit_rows, zero_rollup, zero_unit_agg, zero_vec,
};
use crate::r3_f1_bm_ffi::f1_engine::cube_sinks::{
    SegCountState, sift_rs_f1_zone_tests_keep_except, sift_rs_f1_zone_tests_net,
};
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::{AggAccC, SiftF1PredC, SiftStrViewC};
use crate::r3_f1_bm_ffi::f1_engine::unnest_orch::{
    sift_rs_eng_un_cube_bind, sift_rs_eng_un_cube_run_tuples,
};
use crate::r3_f1_ws_ffi::abi::SiftSrcUnitC;
use crate::r3_f1_ws_ffi::abi_src::SiftVecC;

const SIFT_AGG_XELEM_COLS: usize = 16;
const SIFT_F1_ZONE_READ: c_int = -2;

#[repr(C)]
#[derive(Debug)]
pub struct UnCubeBindInC {
    pub u: *mut c_void,
    pub group: *mut c_void,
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
    pub group: *mut c_void,
    pub stats: *mut c_void,
    pub pred_ptr: *const c_void,
    pub offer_tramp:
        unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *const SiftSrcUnitC) -> bool,
}

unsafe extern "C" {
    fn sift_cpg_un_cube_emit(
        u: *mut c_void,
        ev: *mut SiftVecC,
        nel: c_int,
        keep: *mut u64,
        acc: *const AggAccC,
        n: u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_f1rd_seg_elem_count(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        pred: *const c_void,
        rows_out: *mut u64,
        ok_out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_un_cube_has_rollup(rd: *const c_void) -> bool;
}

#[repr(C)]
struct UnCubeState {
    sink: SiftF1UnitSinkC,
    u: *mut c_void,
    group: *mut c_void,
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

unsafe extern "C" fn un_cube_strview_cb(
    cp: *mut c_void,
    e: c_int,
    row: u32,
    dict: *const c_void,
    code: u32,
) {
    let ctx = unsafe { &mut *cp.cast::<UnCubeRunCtx>() };
    if ctx.err.is_some() {
        return;
    }
    let c = unsafe { &mut *ctx.c };
    let sv = (&mut c.ev_data[e as usize][row as usize] as *mut SiftStrViewC)
        .cast::<crate::r3_f1_ws_ffi::abi::SiftStrViewC>();
    if let Err(err) = unsafe {
        crate::r3_f1_ws_ffi::store_ops_elem::f1_strview_impl(
            c.cx,
            &mut *sv,
            &*dict.cast::<crate::r3_f1_ws_ffi::abi::SiftSrcDictC>(),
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
    if let Err(err) = host_try(|eb| unsafe {
        sift_cpg_un_cube_emit(
            c.u,
            c.ev.as_mut_ptr(),
            c.nel as c_int,
            c.keep.as_mut_ptr(),
            c.acc.as_ptr(),
            n,
            eb,
        )
    }) {
        ctx.err = Some(err);
    }
}

impl UnCubeState {
    fn offer(
        &mut self,
        rd: *const c_void,
        src: *mut c_void,
        unit: &SiftSrcUnitC,
    ) -> Result<bool, SiftError> {
        let mut except: c_int = -1;
        let mut cols_ok = true;
        for col in 0..self.nel {
            let mut z = zero_unit_agg();
            let mut ok = false;
            host_try(|eb| unsafe {
                sift_cpg_f1rd_unit_agg(rd, src, unit, self.col_leaf[col], &mut z, &mut ok, eb)
            })?;
            if !ok {
                cols_ok = false;
                break;
            }
        }
        let mut done = unit.nsu == 0
            && unsafe { sift_cpg_un_cube_has_rollup(rd) }
            && unsafe { sift_cpg_f1_agg_takes_cells(self.group) }
            && cols_ok;
        if done {
            let mut nrows = -1;
            host_try(|eb| unsafe { sift_cpg_f1rd_unit_rows(rd, src, unit, &mut nrows, eb) })?;
            done = nrows >= 0;
        }
        if done && !self.row_preds.is_empty() {
            let mut net = SIFT_F1_ZONE_READ;
            host_try(|eb| unsafe {
                sift_rs_f1_zone_tests_net(
                    self.row_preds.as_ptr(),
                    self.row_preds.len() as c_int,
                    rd,
                    src,
                    unit,
                    &mut net,
                    eb,
                )
            })?;
            except = net;
            done = except != SIFT_F1_ZONE_READ;
        }
        if done && except >= 0 {
            let mut ex_ok = false;
            host_try(|eb| unsafe {
                sift_cpg_f1rd_unit_except(rd, src, unit, except, &mut ex_ok, eb)
            })?;
            done = ex_ok;
        }
        if done {
            let mut r = zero_rollup();
            let mut rok = false;
            host_try(|eb| unsafe {
                sift_cpg_f1rd_unit_rollup(
                    rd,
                    src,
                    unit,
                    self.list,
                    ptr::null(),
                    &mut r,
                    &mut rok,
                    eb,
                )
            })?;
            let bound = rok
                && unsafe {
                    sift_rs_eng_un_cube_bind(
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
                    )
                };
            if !bound {
                done = false;
            } else {
                host_try(|eb| unsafe { sift_host_pg_mcxt_reset(self.cx, eb) })?;
                let mut ev_data: [*mut c_void; SIFT_AGG_XELEM_COLS] =
                    [ptr::null_mut(); SIFT_AGG_XELEM_COLS];
                let mut ev_valid: [*mut u64; SIFT_AGG_XELEM_COLS] =
                    [ptr::null_mut(); SIFT_AGG_XELEM_COLS];
                for e in 0..self.nel {
                    ev_data[e] = self.ev_data[e].as_mut_ptr().cast();
                    ev_valid[e] = self.ev_valid[e].as_mut_ptr();
                    self.ev[e].data = ev_data[e];
                    self.ev[e].valid = ev_valid[e];
                }
                let mut rctx = UnCubeRunCtx {
                    c: self as *mut UnCubeState,
                    err: None,
                };
                unsafe {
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
                        (&mut rctx as *mut UnCubeRunCtx).cast(),
                    );
                }
                if let Some(err) = rctx.err {
                    if except >= 0 {
                        let mut dummy = false;
                        let _ = host_try(|eb| unsafe {
                            sift_cpg_f1rd_unit_except(rd, src, unit, -1, &mut dummy, eb)
                        });
                    }
                    return Err(err);
                }
                if except >= 0 {
                    unsafe { sift_cpg_f1_stats_add(self.stats, 0, 0, 0, 0, 1, 0) };
                }
            }
            if except >= 0 {
                let mut dummy = false;
                host_try(|eb| unsafe {
                    sift_cpg_f1rd_unit_except(rd, src, unit, -1, &mut dummy, eb)
                })?;
            }
        }
        let mut ke = false;
        if !done && !self.row_preds.is_empty() {
            host_try(|eb| unsafe {
                sift_rs_f1_zone_tests_keep_except(
                    self.row_preds.as_ptr(),
                    self.row_preds.len() as c_int,
                    rd,
                    src,
                    unit,
                    &mut ke,
                    eb,
                )
            })?;
        }
        unsafe { sift_cpg_f1_stats_add(self.stats, 0, u64::from(done), 0, 0, 0, u64::from(ke)) };
        Ok(done)
    }
}

#[repr(C)]
struct UnCountState {
    sink: SiftF1UnitSinkC,
    seg: SegCountState,
    pred_ptr: *const c_void,
}

pub(crate) fn un_cube_create_impl(
    parent_cx: *mut HostMemCtx,
    b: &UnCubeBindInC,
) -> Result<*mut c_void, SiftError> {
    let nel = b.nel.max(0) as usize;
    let naggs = b.naggs.max(0) as usize;
    let nrow_preds = b.nrow_preds.max(0) as usize;
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    host_try(|heb| unsafe {
        sift_cpg_mcxt_create(
            parent_cx,
            c"sift f1 unnest rollup".as_ptr(),
            false,
            &mut cx,
            heb,
        )
    })?;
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
        group: b.group,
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
    unsafe { (*raw).sink.arg = raw.cast() };
    Ok(raw.cast())
}

/// Executes `un_cube_offer` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_un_cube_offer(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let c = unsafe { &mut *arg.cast::<UnCubeState>() };
        let done = c.offer(rd, src, unsafe { &*unit })?;
        unsafe { *out_done = done };
        Ok(())
    })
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
        seg: SegCountState::new(next, b.group, b.stats),
        pred_ptr: b.pred_ptr,
    };
    let raw = register_box(parent_cx, state)?;
    unsafe { (*raw).sink.arg = raw.cast() };
    Ok(raw.cast())
}

/// Executes `un_cnt_offer` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_un_cnt_offer(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out_done: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let c = unsafe { &mut *arg.cast::<UnCountState>() };
        let pred_ptr = c.pred_ptr;
        let done = c.seg.offer(rd, src, unit, || {
            let (mut rows, mut ok) = (0u64, false);
            host_try(|heb| unsafe {
                sift_cpg_f1rd_seg_elem_count(rd, src, unit, pred_ptr, &mut rows, &mut ok, heb)
            })?;
            Ok(ok.then_some(rows))
        })?;
        unsafe { *out_done = done };
        Ok(())
    })
}
