//! Rust-migrated `agg/scan_arms.c` cutover, eliminating `f2as_arms_hooks.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::abi::consts::{SPO_GT, SPO_IS_NULL, SPO_NE, SPO_NOT_NULL};

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::common::{err_failed, err_status, finish_out, host_alloc_in, sift_host_pg_mcxt_reset};
use crate::leaf::pg::CF2Batch;
use crate::leaf::pg::CSiftStoreScanOpts;
use crate::leaf::pg::rd_off;
use crate::leaf::pg::sift_f2as_pg_agg_arms_batch_ctrl;
use crate::leaf::pg::sift_f2as_pg_agg_arms_consume_run;
use crate::leaf::pg::sift_f2as_pg_agg_arms_fill_col;
use crate::leaf::pg::sift_f2as_pg_agg_arms_scan_run;
use crate::leaf::pg::sift_f2as_pg_agg_clause_eval;
use crate::leaf::pg::sift_f2as_pg_agg_fuse_dispatch;
use crate::leaf::pg::sift_f2as_pg_agg_rows_bound_leaf;
use crate::leaf::pg::sift_f2as_pg_agg_scan_end;
use crate::leaf::pg::sift_f2as_pg_agg_scan_set_bound;
use crate::leaf::pg::sift_f2as_pg_agg_scan_setup;
use crate::leaf::pg::sift_f2as_pg_agg_scope_router;
use crate::leaf::pg::sift_f2as_pg_agg_spec_fvec;
use crate::leaf::pg::sift_f2as_pg_agg_store_key_preds;
use crate::leaf::pg::sift_f2as_pg_agg_zone_tests;
use crate::leaf::pg::sift_f2as_pg_arms_sink_fn;
use crate::leaf::pg::sift_f2as_pg_err_raise;
use crate::leaf::pg::sift_f2as_pg_filter_pred_zone_leaf;
use crate::leaf::pg::sift_f2as_pg_store_open;
use crate::leaf::pg::sift_f2as_pg_store_scan_sink;
use crate::leaf::pg::wr_off;
use crate::proj::host_store::CSiftStoreQuals;
use crate::scan::zones::CSiftColPrune;
use crate::source::datum_sink::sift_f2_agg_flush_grans;

use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_bound;
use sift_pg_f2_storage::storage::abi::base::{CColPred, CColValue};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;

use crate::consts::{
    AGG_COL_SIZE, AGG_DCAP_BLOCK, AGG_SCAN_SIZE, OFF_AC_CLS, OFF_AC_DICT_CAPS, OFF_AC_JSON,
    OFF_AC_LEAF, OFF_AC_VEC, OFF_AS_BS, OFF_AS_COLS, OFF_AS_GATE, OFF_AS_GRANS, OFF_AS_GROUP,
    OFF_AS_HOST, OFF_AS_IS_TABLE, OFF_AS_MEMBERS, OFF_AS_NCOLS, OFF_AS_ROUTER, OFF_AS_ROWS,
    OFF_AS_ROWS_REL, OFF_AS_ROWS_SNAP, OFF_AS_SPEC, OFF_AS_STATS, OFF_BS_ALL_ACT, OFF_BS_MASK,
    OFF_BS_NACT, OFF_BS_NRAW, OFF_SPEC_TID_RANGE, SPO_IN,
};
use sift_pg_agg_plan::plan::consts::SIFT_CLAUSE_MAX_PREDS;

const OFF_AS_ARGVEC: usize = 280;
const OFF_AS_BATCH_CX: usize = 5064;
const OFF_AS_SHARED_BATCH: usize = 5360;

const OFF_BS_HAS_SEL: usize = 4373;

const OFF_AC_LANE: usize = 685;
const OFF_AC_MEMBER_KEY: usize = 686;

const OFF_SPEC_NFCOLS: usize = 200;

const OFF_COHORT_NARMS: usize = 0;
const ARM_SIZE: usize = 40;
const OFF_ARM_SPEC: usize = 0;
const OFF_ARM_GROUP: usize = 8;
const OFF_ARM_STATS: usize = 16;
const OFF_ARM_GATE: usize = 24;
const OFF_ARM_STAR: usize = 32;

const OFF_CLAUSE_NPRED: usize = 0;
const OFF_CLAUSE_PRED: usize = 8;
const PRED_SIZE: usize = 128;
const OFF_PRED_OP: usize = 0;
const OFF_PRED_KIND: usize = 4;
const OFF_PRED_GROUP: usize = 8;
const OFF_PRED_VEC: usize = 12;
const OFF_PRED_I: usize = 16;
const OFF_PRED_F: usize = 24;
const OFF_PRED_SET_N: usize = 92;
const OFF_PRED_SET_VALS: usize = 96;
const OFF_PRED_SET_EMPTY: usize = 116;
const OFF_PRED_SET_NAN: usize = 118;
const OFF_PRED_EMPTY_ARR: usize = 120;
const PRED_VAL_SIZE: usize = 16;

use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTNULL,
};
const AGG_DCAP_MASK: u8 = 1 | 2 | 4 | 8;

use sift_pg_f2_storage::consts::SPO_EQ;

use sift_pg_f2_storage::consts::SPO_LT;

use sift_pg_f2_storage::consts::SPO_LE;

use sift_pg_base::abi::consts_shared::SPK_INT;
use sift_pg_f2_storage::consts::SPO_GE;

#[repr(C)]
struct ArmsCtx {
    s: *mut u8,
    cohort: *mut c_void,
    b: *const CF2Batch,
    off: c_int,
    n: c_int,
    n_live: u16,
    live: [u64; VEC_WORDS],
}

#[inline]
unsafe fn col_dict_ok(col: *const c_void) -> bool {
    let (cls, json, dcap) = unsafe {
        (
            rd_off::<c_int>(col, OFF_AC_CLS),
            rd_off::<bool>(col, OFF_AC_JSON),
            rd_off::<u8>(col, OFF_AC_DICT_CAPS),
        )
    };
    cls == SAGG_C_TEXT as c_int
        && !json
        && (dcap & AGG_DCAP_MASK) != 0
        && (dcap & AGG_DCAP_BLOCK) == 0
}

#[inline]
unsafe fn arms_select(a: &ArmsCtx, s: *mut c_void, mask: *const u64, na: u16) {
    let bs = unsafe { s.byte_add(OFF_AS_BS) };
    unsafe {
        ptr::copy_nonoverlapping(mask, bs.byte_add(OFF_BS_MASK).cast::<u64>(), VEC_WORDS);
        wr_off(bs, OFF_BS_NRAW, a.n as u16);
        wr_off(bs, OFF_BS_NACT, na);
        wr_off(bs, OFF_BS_ALL_ACT, c_int::from(na) == a.n);
        wr_off(bs, OFF_BS_HAS_SEL, false);
    }
}

/// # Safety
/// Called via C callback trampoline `f2as_arms_mask_cb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_arms_mask(
    ctx: *mut c_void,
    arm: c_int,
    live: *const u64,
    out: *mut u64,
    ret_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let n = (|| -> u16 {
        let a = unsafe { &*(ctx.cast::<ArmsCtx>()) };
        let s = unsafe { a.s.add((arm as usize) * AGG_SCAN_SIZE).cast::<c_void>() };
        let gate = unsafe { rd_off::<*const c_void>(s, OFF_AS_GATE) };
        if gate.is_null() {
            unsafe { ptr::copy_nonoverlapping(live, out, VEC_WORDS) };
            return a.n_live;
        }
        let spec = unsafe { rd_off::<*const c_void>(s, OFF_AS_SPEC) };
        let fvec = unsafe { sift_f2as_pg_agg_spec_fvec(spec) };
        let (nfcols, b) = unsafe { (rd_off::<c_int>(spec, OFF_SPEC_NFCOLS), &*a.b) };
        let pgen = if !b.part.is_null() {
            unsafe { (*b.part).part_gen }
        } else {
            0
        };
        let mut raises: *mut *mut u64 = ptr::null_mut();
        unsafe { arms_select(a, s, live, a.n_live) };
        let batch_cx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_AS_BATCH_CX) };
        if !batch_cx.is_null() {
            unsafe { sift_host_pg_mcxt_reset(batch_cx, err) };
            return_on_error!(err, 0);
        }
        let npred = unsafe { rd_off::<c_int>(gate, OFF_CLAUSE_NPRED) }.max(0) as usize;
        let preds_base = unsafe { gate.cast::<u8>().add(OFF_CLAUSE_PRED) };
        let argvec = unsafe { rd_off::<*const *const CSiftVec>(s, OFF_AS_ARGVEC) };
        let ncols = unsafe { rd_off::<c_int>(s, OFF_AS_NCOLS) }.max(0) as usize;
        let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
        for p in 0..npred {
            let v = unsafe { rd_off::<c_int>(preds_base.add(p * PRED_SIZE), OFF_PRED_VEC) };
            if v < 0 || v >= nfcols {
                continue;
            }
            let mut seen = false;
            for q in 0..p {
                let qv = unsafe { rd_off::<c_int>(preds_base.add(q * PRED_SIZE), OFF_PRED_VEC) };
                if qv == v {
                    seen = true;
                    break;
                }
            }
            if seen {
                continue;
            }
            let vec_ptr = unsafe { *argvec.add((fvec + v) as usize) };
            for i in 0..ncols {
                let cptr = unsafe { cols_base.add(i * AGG_COL_SIZE) };
                let lane = unsafe { rd_off::<bool>(cptr, OFF_AC_LANE) };
                let cvec = unsafe { cptr.add(OFF_AC_VEC).cast::<CSiftVec>() };
                if !lane && cvec == vec_ptr {
                    unsafe {
                        sift_f2as_pg_agg_arms_fill_col(
                            s,
                            i as c_int,
                            b.views,
                            b.tid,
                            pgen,
                            a.off,
                            a.n,
                            live,
                            a.n_live,
                            &mut raises,
                            err,
                        );
                    }
                    return_on_error!(err, 0);
                    break;
                }
            }
        }
        let mut allowed = [0u64; VEC_WORDS];
        unsafe {
            sift_f2as_pg_agg_clause_eval(
                gate,
                argvec.add(fvec as usize),
                a.n,
                allowed.as_mut_ptr(),
                err,
            );
        }
        return_on_error!(err, 0);
        let mut kept = 0u16;
        for w in 0..VEC_WORDS {
            let bits = unsafe { *live.add(w) } & allowed[w];
            unsafe { *out.add(w) = bits };
            kept += bits.count_ones() as u16;
        }
        kept
    })();
    unsafe { finish_out(ret_out, err, n) }
}

/// # Safety
/// Called via C callback trampoline `f2as_arms_consume_cb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_arms_consume(
    ctx: *mut c_void,
    arm: c_int,
    mask: *const u64,
    na: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let a = unsafe { &*(ctx.cast::<ArmsCtx>()) };
    let s = unsafe { a.s.add((arm as usize) * AGG_SCAN_SIZE).cast::<c_void>() };
    let b = unsafe { &*a.b };
    let pgen = if !b.part.is_null() {
        unsafe { (*b.part).part_gen }
    } else {
        0
    };
    unsafe {
        arms_select(a, s, mask, na);
        sift_f2as_pg_agg_arms_consume_run(s, b.views, b.tid, pgen, a.off, a.n, err);
    }
    err_status(err)
}

/// # Safety
/// Called via C callback trampoline `f2as_arms_sink_cb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_arms_sink(
    arg: *mut c_void,
    b_ptr: *const CF2Batch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        let (a, b) = unsafe { (&mut *(arg.cast::<ArmsCtx>()), &*b_ptr) };
        let narms = unsafe { rd_off::<c_int>(a.cohort, OFF_COHORT_NARMS) }.max(0) as usize;
        let lead = a.s.cast::<c_void>();
        let mut lead_vis = false;
        for i in 0..narms {
            let si = unsafe { a.s.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
            let mut vis = false;
            unsafe {
                sift_f2as_pg_agg_arms_batch_ctrl(
                    si,
                    b_ptr,
                    true,
                    if i == 0 { &mut vis } else { ptr::null_mut() },
                    err,
                );
            }
            return_on_error!(err);
            if i == 0 {
                lead_vis = vis;
            }
        }
        let why = sift_pg_agg_exec::scan::vet::vet_why(lead_vis, !b.part.is_null()) as c_int;
        let lead_stats = unsafe { rd_off::<*mut u64>(lead, OFF_AS_STATS) };
        let lead_bs_mask = unsafe { lead.byte_add(OFF_AS_BS + OFF_BS_MASK).cast::<u64>() };
        let mut off = 0i32;
        while off < b.n {
            let n = (VEC_LEN as c_int).min(b.n - off);
            unsafe { *lead_stats += 1 };
            a.b = b_ptr;
            a.off = off;
            a.n = n;
            a.n_live = unsafe {
                crate::leaf::pg::sift_f2as_pg_agg_vet_slice(
                    lead, b.part, b.live, b.tid, why, off, n, err,
                )
            };
            return_on_error!(err);
            unsafe {
                ptr::copy_nonoverlapping(lead_bs_mask, a.live.as_mut_ptr(), VEC_WORDS);
                sift_f2as_pg_agg_fuse_dispatch(
                    a.cohort,
                    ptr::from_mut(a).cast(),
                    a.live.as_ptr(),
                    a.n_live,
                    err,
                );
            }
            return_on_error!(err);
            off += VEC_LEN as c_int;
        }
        for i in 0..narms {
            let si = unsafe { a.s.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
            unsafe { sift_f2as_pg_agg_arms_batch_ctrl(si, b_ptr, false, ptr::null_mut(), err) };
            return_on_error!(err);
        }
    })();
    err_status(err)
}

unsafe fn gate_pred_to_col(
    spec: *const c_void,
    first: *const c_int,
    schema: *const CSiftColSchema,
    pred: *const c_void,
    out: &mut CColPred,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut leaf = -1i32;
        if !sift_f2as_pg_filter_pred_zone_leaf(spec, first, schema, pred, &mut leaf) {
            return false;
        }
        *out = core::mem::zeroed();
        out.col = leaf;
        let op = rd_off::<u32>(pred, OFF_PRED_OP);
        let kind = rd_off::<c_int>(pred, OFF_PRED_KIND);
        match op {
            SPO_EQ => out.op = SIFT_COL_CMP_EQ as c_int,
            SPO_NE => out.op = SIFT_COL_CMP_NE as c_int,
            SPO_LT => out.op = SIFT_COL_CMP_LT as c_int,
            SPO_LE => out.op = SIFT_COL_CMP_LE as c_int,
            SPO_GT => out.op = SIFT_COL_CMP_GT as c_int,
            SPO_GE => out.op = SIFT_COL_CMP_GE as c_int,
            SPO_IS_NULL => {
                out.op = SIFT_COL_CMP_ISNULL as c_int;
                return true;
            }
            SPO_NOT_NULL => {
                out.op = SIFT_COL_CMP_NOTNULL as c_int;
                return true;
            }
            SPO_IN => {
                out.op = SIFT_COL_CMP_IN as c_int;
                let (emp_arr, emp_set, sn) = (
                    rd_off::<bool>(pred, OFF_PRED_EMPTY_ARR),
                    rd_off::<bool>(pred, OFF_PRED_SET_EMPTY),
                    rd_off::<u32>(pred, OFF_PRED_SET_N),
                );
                if emp_arr || emp_set || sn == 0 {
                    return true;
                }
                if rd_off::<bool>(pred, OFF_PRED_SET_NAN) {
                    return false;
                }
                let vals = host_alloc_in(
                    ptr::null_mut(),
                    (sn as usize) * size_of::<CColValue>(),
                    8,
                    true,
                )
                .cast::<CColValue>();
                let src = { rd_off::<*const u8>(pred, OFF_PRED_SET_VALS) };
                for i in 0..sn as usize {
                    let sv = src.add(i * PRED_VAL_SIZE);
                    if kind == SPK_INT as i32 {
                        (*vals.add(i)).v_bits = rd_off::<u64>(sv, 0);
                    } else {
                        (*vals.add(i)).v_bits = rd_off::<f64>(sv, 0).to_bits();
                    }
                }
                out.vals = vals;
                out.nvals = sn as c_int;
                return true;
            }
            _ => return false,
        }
        let val =
            host_alloc_in(ptr::null_mut(), size_of::<CColValue>(), 8, true).cast::<CColValue>();
        if kind == SPK_INT as i32 {
            (*val).v_bits = rd_off::<u64>(pred, OFF_PRED_I);
        } else {
            (*val).v_bits = rd_off::<f64>(pred, OFF_PRED_F).to_bits();
        }
        out.vals = val;
        out.nvals = 1;
        true
    }
}

unsafe fn arms_zones(
    a: &ArmsCtx,
    arms: *const c_void,
    host: *mut c_void,
    schema: *const CSiftColSchema,
    first: *const c_int,
    nzones: &mut c_int,
    err: *mut SiftErrBuf,
) -> *const CSiftColPrune {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let narms = (rd_off::<c_int>(a.cohort, OFF_COHORT_NARMS)).max(0) as usize;
        if narms == 1 {
            let s0 = a.s.cast::<c_void>();
            let (spec0, stats0, star0) = (
                rd_off::<*const c_void>(s0, OFF_AS_SPEC),
                rd_off::<*mut c_void>(s0, OFF_AS_STATS),
                rd_off::<*mut c_void>(arms, OFF_ARM_STAR),
            );
            return sift_f2as_pg_agg_zone_tests(spec0, host, star0, nzones, stats0, err);
        }
        let per_arm = host_alloc_in(ptr::null_mut(), narms * size_of::<CSiftColPrune>(), 8, true)
            .cast::<CSiftColPrune>();
        for i in 0..narms {
            let (si, arm_i) = (
                a.s.add(i * AGG_SCAN_SIZE).cast::<c_void>(),
                arms.byte_add(i * ARM_SIZE),
            );
            let (spec_i, stats_i, star_i, gate_i) = (
                rd_off::<*const c_void>(si, OFF_AS_SPEC),
                rd_off::<*mut c_void>(si, OFF_AS_STATS),
                rd_off::<*mut c_void>(arm_i, OFF_ARM_STAR),
                rd_off::<*const c_void>(arm_i, OFF_ARM_GATE),
            );
            let mut nz = 0i32;
            let az = sift_f2as_pg_agg_zone_tests(spec_i, host, star_i, &mut nz, stats_i, err);
            return_on_error!(err, ptr::null());
            let mut pbuf: Vec<CColPred> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
            let mut kbuf: Vec<CSiftColPrune> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
            let mut seen = 0u32;
            if !gate_i.is_null() {
                let npred = (rd_off::<c_int>(gate_i, OFF_CLAUSE_NPRED)).max(0) as usize;
                let pbase = gate_i.cast::<u8>().add(OFF_CLAUSE_PRED);
                for p in 0..npred {
                    let pred = pbase.add(p * PRED_SIZE).cast::<c_void>();
                    let grp = rd_off::<c_int>(pred, OFF_PRED_GROUP);
                    if grp == 0 {
                        let mut cp: CColPred = core::mem::zeroed();
                        if gate_pred_to_col(spec_i, first, schema, pred, &mut cp) {
                            pbuf.push(cp);
                        }
                        continue;
                    }
                    if !(0..32).contains(&grp) || ((seen >> grp) & 1) != 0 {
                        continue;
                    }
                    seen |= 1u32 << grp;
                    let mut gbuf: Vec<CColPred> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
                    let mut ok = true;
                    for q in 0..npred {
                        let qp = pbase.add(q * PRED_SIZE).cast::<c_void>();
                        if rd_off::<c_int>(qp, OFF_PRED_GROUP) == grp {
                            let mut cp: CColPred = core::mem::zeroed();
                            if gate_pred_to_col(spec_i, first, schema, qp, &mut cp) {
                                gbuf.push(cp);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && !gbuf.is_empty() {
                        let m = gbuf.len();
                        let gp =
                            host_alloc_in(ptr::null_mut(), m * size_of::<CColPred>(), 8, false)
                                .cast::<CColPred>();
                        let kids =
                            host_alloc_in(ptr::null_mut(), m * size_of::<CSiftColPrune>(), 8, true)
                                .cast::<CSiftColPrune>();
                        ptr::copy_nonoverlapping(gbuf.as_ptr(), gp, m);
                        for k in 0..m {
                            (*kids.add(k)).preds = gp.add(k);
                            (*kids.add(k)).npreds = 1;
                        }
                        let mut kp: CSiftColPrune = core::mem::zeroed();
                        kp.any = true;
                        kp.nkids = m as c_int;
                        kp.kids = kids;
                        kbuf.push(kp);
                    }
                }
            }
            let np = pbuf.len();
            let nk = kbuf.len();
            if (nz as usize) + np + nk == 0 {
                *nzones = 0;
                return ptr::null();
            }
            if np > 0 {
                let ap = host_alloc_in(ptr::null_mut(), np * size_of::<CColPred>(), 8, false)
                    .cast::<CColPred>();

                ptr::copy_nonoverlapping(pbuf.as_ptr(), ap, np);
                (*per_arm.add(i)).preds = ap;
                (*per_arm.add(i)).npreds = np as c_int;
            }
            let ntot = (nz as usize) + nk;
            if ntot > 0 {
                let ak =
                    host_alloc_in(ptr::null_mut(), ntot * size_of::<CSiftColPrune>(), 8, false)
                        .cast::<CSiftColPrune>();
                if nz > 0 {
                    ptr::copy_nonoverlapping(az, ak, nz as usize);
                }
                if nk > 0 {
                    ptr::copy_nonoverlapping(kbuf.as_ptr(), ak.add(nz as usize), nk);
                }

                (*per_arm.add(i)).kids = ak;
                (*per_arm.add(i)).nkids = ntot as c_int;
            }
        }
        let uni = host_alloc_in(ptr::null_mut(), size_of::<CSiftColPrune>(), 8, true)
            .cast::<CSiftColPrune>();
        {
            (*uni).any = true;
            (*uni).nkids = narms as c_int;
            (*uni).kids = per_arm;
        }
        *nzones = 1;
        uni
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_r3_rs_agg_scan_run_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        (|| {
            let is_table = index.is_null();
            let host = if is_table { heap } else { index };
            let store = sift_f2as_pg_store_open(host, err);
            if err_failed(err) || store.is_null() {
                return;
            }
            let (schema, first) = ((*store).schema, (*store).att_first);
            let narms = (rd_off::<c_int>(cohort, OFF_COHORT_NARMS)).max(0) as usize;
            let scans =
                host_alloc_in(ptr::null_mut(), narms.max(1) * AGG_SCAN_SIZE, 64, true).cast::<u8>();
            let mut a = ArmsCtx {
                s: scans,
                cohort,
                b: ptr::null(),
                off: 0,
                n: 0,
                n_live: 0,
                live: [0; VEC_WORDS],
            };
            let mut total_cols = 0usize;
            for i in 0..narms {
                let si = scans.add(i * AGG_SCAN_SIZE).cast::<c_void>();
                let arm_i = arms.byte_add(i * ARM_SIZE);

                wr_off(
                    si,
                    OFF_AS_SPEC,
                    rd_off::<*const c_void>(arm_i, OFF_ARM_SPEC),
                );
                wr_off(
                    si,
                    OFF_AS_GROUP,
                    rd_off::<*mut c_void>(arm_i, OFF_ARM_GROUP),
                );
                wr_off(
                    si,
                    OFF_AS_STATS,
                    rd_off::<*mut c_void>(arm_i, OFF_ARM_STATS),
                );
                wr_off(
                    si,
                    OFF_AS_GATE,
                    rd_off::<*const c_void>(arm_i, OFF_ARM_GATE),
                );
                wr_off(si, OFF_AS_SHARED_BATCH, narms > 1);
                wr_off(si, OFF_AS_IS_TABLE, is_table);
                wr_off(si, OFF_AS_HOST, host);
                wr_off(si, OFF_AS_ROWS_REL, heap);
                wr_off(si, OFF_AS_ROWS_SNAP, snap);
                sift_f2as_pg_agg_scan_setup(
                    si,
                    (*schema).cols,
                    first,
                    rd_off::<*mut c_void>(arm_i, OFF_ARM_STAR),
                    err,
                );

                return_on_error!(err);
                total_cols += (rd_off::<c_int>(si, OFF_AS_NCOLS)).max(0) as usize;
            }
            let mut leaves = Vec::with_capacity(total_cols.max(1));
            let mut dict_leaves = Vec::with_capacity(total_cols.max(1));
            for i in 0..narms {
                let si = scans.add(i * AGG_SCAN_SIZE).cast::<c_void>();
                let nc = (rd_off::<c_int>(si, OFF_AS_NCOLS)).max(0) as usize;
                let cols_base = { rd_off::<*const u8>(si, OFF_AS_COLS) };
                for c in 0..nc {
                    let cptr = cols_base.add(c * AGG_COL_SIZE).cast::<c_void>();
                    let lf = rd_off::<c_int>(cptr, OFF_AC_LEAF);
                    if lf >= 0 {
                        leaves.push(lf);
                        dict_leaves
                            .push(col_dict_ok(cptr) || rd_off::<bool>(cptr, OFF_AC_MEMBER_KEY));
                    }
                }
            }
            let nleaves = leaves.len() as c_int;
            if is_table {
                let mut sq: CSiftStoreQuals = core::mem::zeroed();
                let sncols = (*schema).ncols.max(1) as usize;
                let nan_leaves = vec![true; sncols];
                let mut tids_unneeded = true;
                for i in 0..narms {
                    let si = scans.add(i * AGG_SCAN_SIZE).cast::<c_void>();
                    let spec_i = { rd_off::<*const c_void>(si, OFF_AS_SPEC) };
                    let ok = rd_off::<*mut c_void>(si, OFF_AS_ROWS).is_null()
                        && !rd_off::<bool>(si, OFF_AS_MEMBERS)
                        && !rd_off::<bool>(spec_i, OFF_SPEC_TID_RANGE);
                    tids_unneeded &= ok;
                }
                if nkeys >= 0 {
                    sift_f2as_pg_agg_store_key_preds(
                        heap,
                        store,
                        keys,
                        nkeys,
                        ptr::from_mut(&mut sq).cast(),
                        err,
                    );

                    return_on_error!(err);
                }
                if sq.recheck {
                    sift_f2as_pg_err_raise(
                        2,
                        ptr::null_mut(),
                        0,
                        c"sift: a fused aggregate scan of a table with a qual its store does not decide"
                            .as_ptr(),
                        c"".as_ptr(),
                        err,
                    );

                    return;
                }
                if sq.possible {
                    let mut nzones = 0i32;
                    let zones = arms_zones(&a, arms, heap.cast(), schema, first, &mut nzones, err);
                    return_on_error!(err);
                    let mut want_dict = false;
                    for i in 0..narms {
                        let si = scans.add(i * AGG_SCAN_SIZE).cast::<c_void>();
                        if !rd_off::<*mut c_void>(si, OFF_AS_ROWS).is_null()
                            || rd_off::<bool>(si, OFF_AS_MEMBERS)
                        {
                            want_dict = true;
                            break;
                        }
                    }
                    let mut tdict = Vec::new();
                    if want_dict {
                        let st_nc = (*store).ncols.max(1) as usize;
                        tdict.resize(st_nc, false);
                        for j in 0..leaves.len() {
                            tdict[leaves[j] as usize] |= dict_leaves[j];
                        }
                    }
                    let mut o: CSiftStoreScanOpts = core::mem::zeroed();
                    o.rel = heap;
                    o.store = store;
                    o.snap = snap;
                    o.preds = sq.preds.cast();
                    o.npreds = sq.npreds;
                    o.leaves = leaves.as_ptr();
                    o.nleaves = nleaves;
                    o.nan_leaves = nan_leaves.as_ptr();
                    o.dict_leaves = if tdict.is_empty() {
                        ptr::null()
                    } else {
                        tdict.as_ptr()
                    };
                    o.grans = scans.add(OFF_AS_GRANS).cast();
                    o.tids_unneeded = tids_unneeded;
                    o.deferred_leaves = true;
                    o.zones = zones.cast();
                    o.nzones = nzones;

                    sift_f2as_pg_store_scan_sink(
                        &o,
                        sift_f2as_pg_arms_sink_fn(),
                        ptr::from_mut(&mut a).cast(),
                        err,
                    );

                    if !err_failed(err) {
                        sift_f2_agg_flush_grans(scans.cast());
                    }
                }
            } else {
                let lead = scans.cast::<c_void>();
                let spec0 = { rd_off::<*const c_void>(arms, OFF_ARM_SPEC) };
                let router = sift_f2as_pg_agg_scope_router(spec0, err);
                return_on_error!(err);
                wr_off(lead, OFF_AS_ROUTER, router);
                let mut nzones = 0i32;
                let zones = arms_zones(&a, arms, index.cast(), schema, first, &mut nzones, err);
                return_on_error!(err);

                sift_f2as_pg_agg_arms_scan_run(
                    lead,
                    cohort,
                    heap,
                    index,
                    keys,
                    nkeys,
                    snap,
                    zones,
                    nzones,
                    dict_leaves.as_ptr(),
                    leaves.as_ptr(),
                    nleaves,
                    ptr::from_mut(&mut a).cast(),
                    err,
                );
            }
            if !err_failed(err) {
                for i in 0..narms {
                    let si = scans.add(i * AGG_SCAN_SIZE).cast::<c_void>();
                    let arm_i = arms.byte_add(i * ARM_SIZE);
                    let star_i = rd_off::<*mut c_void>(arm_i, OFF_ARM_STAR);
                    sift_f2as_pg_agg_scan_end(si, star_i, err);
                    return_on_error!(err);
                }
            }
        })();
        err_status(err)
    }
}

/// # Safety
/// `s`, `scan`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_set_rows_bound(
    s: *const c_void,
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let col = unsafe { sift_f2as_pg_agg_rows_bound_leaf(s) };
    if col >= 0 {
        let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
        let mut sink_leaf = 0i32;
        for i in 0..(col as usize) {
            let leaf = unsafe { rd_off::<c_int>(cols_base.add(i * AGG_COL_SIZE), OFF_AC_LEAF) };
            if leaf >= 0 {
                sink_leaf += 1;
            }
        }
        let rows = unsafe { rd_off::<*const c_void>(s, OFF_AS_ROWS) };
        let bound = unsafe { sift_agg_rows_bound(rows.cast()) };
        unsafe { sift_f2as_pg_agg_scan_set_bound(scan, sink_leaf, bound.cast(), err) };
    }
    err_status(err)
}
