//! Rust-migrated `agg/scan_arms.c` cutover, eliminating `f2as_arms_hooks.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2d_storage_ffi::abi::{CColPred, CColValue};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_zones::CSiftColPrune;
use crate::r3_aex_ffi::topn_rows::sift_agg_rows_bound;
use crate::r3_f2as_ffi::agg_datum_sink::sift_f2_agg_flush_grans;
use crate::r3_f2as_ffi::pg_leaf::{
    CF2Batch, CSiftStoreScanOpts, rd_off, sift_f2as_pg_agg_arms_batch_ctrl,
    sift_f2as_pg_agg_arms_consume_run, sift_f2as_pg_agg_arms_fill_col,
    sift_f2as_pg_agg_arms_scan_run, sift_f2as_pg_agg_clause_eval, sift_f2as_pg_agg_fuse_dispatch,
    sift_f2as_pg_agg_rows_bound_leaf, sift_f2as_pg_agg_scan_end, sift_f2as_pg_agg_scan_set_bound,
    sift_f2as_pg_agg_scan_setup, sift_f2as_pg_agg_scope_router, sift_f2as_pg_agg_spec_fvec,
    sift_f2as_pg_agg_store_key_preds, sift_f2as_pg_agg_zone_tests, sift_f2as_pg_arms_sink_fn,
    sift_f2as_pg_err_raise, sift_f2as_pg_filter_pred_zone_leaf, sift_f2as_pg_store_open,
    sift_f2as_pg_store_scan_sink, wr_off,
};
use crate::r3_f2as_ffi::proj_host_store::CSiftStoreQuals;
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out, sift_host_pg_mcxt_reset};

const AGG_SCAN_SIZE: usize = 6208;
const AGG_COL_SIZE: usize = 760;

const OFF_AS_SPEC: usize = 0;
const OFF_AS_GROUP: usize = 8;
const OFF_AS_ROWS: usize = 16;
const OFF_AS_STATS: usize = 48;
const OFF_AS_ROWS_REL: usize = 136;
const OFF_AS_ROWS_SNAP: usize = 144;
const OFF_AS_MEMBERS: usize = 232;
const OFF_AS_NCOLS: usize = 248;
const OFF_AS_COLS: usize = 256;
const OFF_AS_ARGVEC: usize = 280;
const OFF_AS_IS_TABLE: usize = 320;
const OFF_AS_HOST: usize = 328;
const OFF_AS_BS: usize = 384;
const OFF_AS_BATCH_CX: usize = 5064;
const OFF_AS_GATE: usize = 5352;
const OFF_AS_SHARED_BATCH: usize = 5360;
const OFF_AS_ROUTER: usize = 5368;
const OFF_AS_GRANS: usize = 5960;

const OFF_BS_MASK: usize = 0;
const OFF_BS_NRAW: usize = 4368;
const OFF_BS_NACT: usize = 4370;
const OFF_BS_ALL_ACT: usize = 4372;
const OFF_BS_HAS_SEL: usize = 4373;

const OFF_AC_LEAF: usize = 0;
const OFF_AC_JSON: usize = 12;
const OFF_AC_CLS: usize = 24;
const OFF_AC_VEC: usize = 32;
const OFF_AC_DICT_CAPS: usize = 617;
const OFF_AC_LANE: usize = 685;
const OFF_AC_MEMBER_KEY: usize = 686;

const OFF_SPEC_NFCOLS: usize = 200;
const OFF_SPEC_TID_RANGE: usize = 26496;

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
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE,
    SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTNULL,
};
const AGG_DCAP_MASK: u8 = 1 | 2 | 4 | 8;
const AGG_DCAP_BLOCK: u8 = 128;
const SIFT_CLAUSE_MAX_PREDS: usize = 16;

const SPO_EQ: c_int = 0;
const SPO_NE: c_int = 1;
const SPO_LT: c_int = 2;
const SPO_LE: c_int = 3;
const SPO_GT: c_int = 4;
const SPO_GE: c_int = 5;
const SPO_IN: c_int = 6;
const SPO_IS_NULL: c_int = 7;
const SPO_NOT_NULL: c_int = 8;
const SPK_INT: c_int = 0;

const SIFT_VET_NONE: c_int = 0;
const SIFT_VET_VM: c_int = 1;
const SIFT_VET_UNSETTLED: c_int = 2;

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
    let cls = unsafe { rd_off::<c_int>(col, OFF_AC_CLS) };
    let json = unsafe { rd_off::<bool>(col, OFF_AC_JSON) };
    let dcap = unsafe { rd_off::<u8>(col, OFF_AC_DICT_CAPS) };
    cls == SAGG_C_TEXT as c_int
        && !json
        && (dcap & AGG_DCAP_MASK) != 0
        && (dcap & AGG_DCAP_BLOCK) == 0
}

#[inline]
unsafe fn arms_select(a: &ArmsCtx, s: *mut c_void, mask: *const u64, na: u16) {
    let bs = unsafe { s.cast::<u8>().add(OFF_AS_BS).cast::<c_void>() };
    unsafe {
        ptr::copy_nonoverlapping(
            mask,
            bs.cast::<u8>().add(OFF_BS_MASK).cast::<u64>(),
            VEC_WORDS,
        );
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
        let nfcols = unsafe { rd_off::<c_int>(spec, OFF_SPEC_NFCOLS) };
        let b = unsafe { &*a.b };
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
            if err_failed(err) {
                return 0;
            }
        }
        let npred = unsafe { rd_off::<c_int>(gate, OFF_CLAUSE_NPRED) }.max(0) as usize;
        let preds_base = unsafe { gate.cast::<u8>().add(OFF_CLAUSE_PRED) };
        let argvec = unsafe { rd_off::<*const *const CSiftVec>(s, OFF_AS_ARGVEC) };
        let ncols = unsafe { rd_off::<c_int>(s, OFF_AS_NCOLS) }.max(0) as usize;
        let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
        for p in 0..npred {
            let v = unsafe { rd_off::<c_int>(preds_base.add(p * PRED_SIZE).cast(), OFF_PRED_VEC) };
            if v < 0 || v >= nfcols {
                continue;
            }
            let mut seen = false;
            for q in 0..p {
                let qv =
                    unsafe { rd_off::<c_int>(preds_base.add(q * PRED_SIZE).cast(), OFF_PRED_VEC) };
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
                let lane = unsafe { rd_off::<bool>(cptr.cast(), OFF_AC_LANE) };
                let cvec = unsafe { cptr.add(OFF_AC_VEC).cast::<CSiftVec>() };
                if !lane && cvec == vec_ptr {
                    unsafe {
                        sift_f2as_pg_agg_arms_fill_col(
                            s,
                            i as c_int,
                            b.views.cast::<CColView>(),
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
                    if err_failed(err) {
                        return 0;
                    }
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
        if err_failed(err) {
            return 0;
        }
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
        sift_f2as_pg_agg_arms_consume_run(
            s,
            b.views.cast::<CColView>(),
            b.tid,
            pgen,
            a.off,
            a.n,
            err,
        );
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
        let a = unsafe { &mut *(arg.cast::<ArmsCtx>()) };
        let b = unsafe { &*b_ptr };
        let narms = unsafe { rd_off::<c_int>(a.cohort, OFF_COHORT_NARMS) }.max(0) as usize;
        let lead = a.s.cast::<c_void>();
        let mut lead_vis = false;
        for i in 0..narms {
            let si = unsafe { a.s.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
            let mut vis = false;
            unsafe {
                sift_f2as_pg_agg_arms_batch_ctrl(
                    si,
                    b_ptr.cast(),
                    true,
                    if i == 0 { &mut vis } else { ptr::null_mut() },
                    err,
                );
            }
            if err_failed(err) {
                return;
            }
            if i == 0 {
                lead_vis = vis;
            }
        }
        let why = if lead_vis {
            SIFT_VET_NONE
        } else if !b.part.is_null() {
            SIFT_VET_UNSETTLED
        } else {
            SIFT_VET_VM
        };
        let lead_stats = unsafe { rd_off::<*mut u64>(lead, OFF_AS_STATS) };
        let lead_bs_mask = unsafe { lead.cast::<u8>().add(OFF_AS_BS + OFF_BS_MASK).cast::<u64>() };
        let mut off = 0i32;
        while off < b.n {
            let n = (VEC_LEN as c_int).min(b.n - off);
            unsafe { *lead_stats += 1 };
            a.b = b_ptr;
            a.off = off;
            a.n = n;
            a.n_live = unsafe {
                crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_agg_vet_slice(
                    lead,
                    b.part.cast(),
                    b.live,
                    b.tid,
                    why,
                    off,
                    n,
                    err,
                )
            };
            if err_failed(err) {
                return;
            }
            unsafe { ptr::copy_nonoverlapping(lead_bs_mask, a.live.as_mut_ptr(), VEC_WORDS) };
            unsafe {
                sift_f2as_pg_agg_fuse_dispatch(
                    a.cohort,
                    ptr::from_mut(a).cast(),
                    a.live.as_ptr(),
                    a.n_live,
                    err,
                );
            }
            if err_failed(err) {
                return;
            }
            off += VEC_LEN as c_int;
        }
        for i in 0..narms {
            let si = unsafe { a.s.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
            unsafe {
                sift_f2as_pg_agg_arms_batch_ctrl(si, b_ptr.cast(), false, ptr::null_mut(), err);
            }
            if err_failed(err) {
                return;
            }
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
    let mut leaf = -1i32;
    if !unsafe { sift_f2as_pg_filter_pred_zone_leaf(spec, first, schema, pred, &mut leaf) } {
        return false;
    }
    *out = unsafe { core::mem::zeroed() };
    out.col = leaf;
    let op = unsafe { rd_off::<c_int>(pred, OFF_PRED_OP) };
    let kind = unsafe { rd_off::<c_int>(pred, OFF_PRED_KIND) };
    match op {
        SPO_EQ => out.op = SIFT_COLOP_EQ as c_int,
        SPO_NE => out.op = SIFT_COLOP_NE as c_int,
        SPO_LT => out.op = SIFT_COLOP_LT as c_int,
        SPO_LE => out.op = SIFT_COLOP_LE as c_int,
        SPO_GT => out.op = SIFT_COLOP_GT as c_int,
        SPO_GE => out.op = SIFT_COLOP_GE as c_int,
        SPO_IS_NULL => {
            out.op = SIFT_COLOP_ISNULL as c_int;
            return true;
        }
        SPO_NOT_NULL => {
            out.op = SIFT_COLOP_NOTNULL as c_int;
            return true;
        }
        SPO_IN => {
            out.op = SIFT_COLOP_IN as c_int;
            let emp_arr = unsafe { rd_off::<bool>(pred, OFF_PRED_EMPTY_ARR) };
            let emp_set = unsafe { rd_off::<bool>(pred, OFF_PRED_SET_EMPTY) };
            let sn = unsafe { rd_off::<u32>(pred, OFF_PRED_SET_N) };
            if emp_arr || emp_set || sn == 0 {
                return true;
            }
            if unsafe { rd_off::<bool>(pred, OFF_PRED_SET_NAN) } {
                return false;
            }
            let vals = unsafe {
                host_alloc_in(
                    ptr::null_mut(),
                    (sn as usize) * size_of::<CColValue>(),
                    8,
                    true,
                )
            }
            .cast::<CColValue>();
            let src = unsafe { rd_off::<*const u8>(pred, OFF_PRED_SET_VALS) };
            for i in 0..sn as usize {
                let sv = unsafe { src.add(i * PRED_VAL_SIZE) };
                if kind == SPK_INT {
                    unsafe { (*vals.add(i)).v_bits = rd_off::<u64>(sv.cast(), 0) };
                } else {
                    unsafe { (*vals.add(i)).v_bits = rd_off::<f64>(sv.cast(), 0).to_bits() };
                }
            }
            out.vals = vals;
            out.nvals = sn as c_int;
            return true;
        }
        _ => return false,
    }
    let val = unsafe { host_alloc_in(ptr::null_mut(), size_of::<CColValue>(), 8, true) }
        .cast::<CColValue>();
    if kind == SPK_INT {
        unsafe { (*val).v_bits = rd_off::<u64>(pred, OFF_PRED_I) };
    } else {
        unsafe { (*val).v_bits = rd_off::<f64>(pred, OFF_PRED_F).to_bits() };
    }
    out.vals = val;
    out.nvals = 1;
    true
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
    let narms = unsafe { rd_off::<c_int>(a.cohort, OFF_COHORT_NARMS) }.max(0) as usize;
    if narms == 1 {
        let s0 = a.s.cast::<c_void>();
        let spec0 = unsafe { rd_off::<*const c_void>(s0, OFF_AS_SPEC) };
        let stats0 = unsafe { rd_off::<*mut c_void>(s0, OFF_AS_STATS) };
        let star0 = unsafe { rd_off::<*mut c_void>(arms, OFF_ARM_STAR) };
        return unsafe { sift_f2as_pg_agg_zone_tests(spec0, host, star0, nzones, stats0, err) };
    }
    let per_arm =
        unsafe { host_alloc_in(ptr::null_mut(), narms * size_of::<CSiftColPrune>(), 8, true) }
            .cast::<CSiftColPrune>();
    for i in 0..narms {
        let si = unsafe { a.s.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
        let arm_i = unsafe { arms.cast::<u8>().add(i * ARM_SIZE).cast::<c_void>() };
        let spec_i = unsafe { rd_off::<*const c_void>(si, OFF_AS_SPEC) };
        let stats_i = unsafe { rd_off::<*mut c_void>(si, OFF_AS_STATS) };
        let star_i = unsafe { rd_off::<*mut c_void>(arm_i, OFF_ARM_STAR) };
        let gate_i = unsafe { rd_off::<*const c_void>(arm_i, OFF_ARM_GATE) };
        let mut nz = 0i32;
        let az =
            unsafe { sift_f2as_pg_agg_zone_tests(spec_i, host, star_i, &mut nz, stats_i, err) };
        if err_failed(err) {
            return ptr::null();
        }
        let mut pbuf: Vec<CColPred> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
        let mut kbuf: Vec<CSiftColPrune> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
        let mut seen = 0u32;
        if !gate_i.is_null() {
            let npred = unsafe { rd_off::<c_int>(gate_i, OFF_CLAUSE_NPRED) }.max(0) as usize;
            let pbase = unsafe { gate_i.cast::<u8>().add(OFF_CLAUSE_PRED) };
            for p in 0..npred {
                let pred = unsafe { pbase.add(p * PRED_SIZE).cast::<c_void>() };
                let grp = unsafe { rd_off::<c_int>(pred, OFF_PRED_GROUP) };
                if grp == 0 {
                    let mut cp: CColPred = unsafe { core::mem::zeroed() };
                    if unsafe { gate_pred_to_col(spec_i, first, schema, pred, &mut cp) } {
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
                    let qp = unsafe { pbase.add(q * PRED_SIZE).cast::<c_void>() };
                    if unsafe { rd_off::<c_int>(qp, OFF_PRED_GROUP) } == grp {
                        let mut cp: CColPred = unsafe { core::mem::zeroed() };
                        if unsafe { gate_pred_to_col(spec_i, first, schema, qp, &mut cp) } {
                            gbuf.push(cp);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && !gbuf.is_empty() {
                    let m = gbuf.len();
                    let gp = unsafe {
                        host_alloc_in(ptr::null_mut(), m * size_of::<CColPred>(), 8, false)
                    }
                    .cast::<CColPred>();
                    let kids = unsafe {
                        host_alloc_in(ptr::null_mut(), m * size_of::<CSiftColPrune>(), 8, true)
                    }
                    .cast::<CSiftColPrune>();
                    unsafe { ptr::copy_nonoverlapping(gbuf.as_ptr(), gp, m) };
                    for k in 0..m {
                        unsafe {
                            (*kids.add(k)).preds = gp.add(k).cast();
                            (*kids.add(k)).npreds = 1;
                        }
                    }
                    let mut kp: CSiftColPrune = unsafe { core::mem::zeroed() };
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
            let ap =
                unsafe { host_alloc_in(ptr::null_mut(), np * size_of::<CColPred>(), 8, false) }
                    .cast::<CColPred>();
            unsafe {
                ptr::copy_nonoverlapping(pbuf.as_ptr(), ap, np);
                (*per_arm.add(i)).preds = ap.cast();
                (*per_arm.add(i)).npreds = np as c_int;
            }
        }
        let ntot = (nz as usize) + nk;
        if ntot > 0 {
            let ak = unsafe {
                host_alloc_in(ptr::null_mut(), ntot * size_of::<CSiftColPrune>(), 8, false)
            }
            .cast::<CSiftColPrune>();
            if nz > 0 {
                unsafe { ptr::copy_nonoverlapping(az, ak, nz as usize) };
            }
            if nk > 0 {
                unsafe { ptr::copy_nonoverlapping(kbuf.as_ptr(), ak.add(nz as usize), nk) };
            }
            unsafe {
                (*per_arm.add(i)).kids = ak;
                (*per_arm.add(i)).nkids = ntot as c_int;
            }
        }
    }
    let uni = unsafe { host_alloc_in(ptr::null_mut(), size_of::<CSiftColPrune>(), 8, true) }
        .cast::<CSiftColPrune>();
    unsafe {
        (*uni).any = true;
        (*uni).nkids = narms as c_int;
        (*uni).kids = per_arm;
    }
    *nzones = 1;
    uni
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_scan_run_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        let is_table = index.is_null();
        let host = if is_table { heap } else { index };
        let store = unsafe { sift_f2as_pg_store_open(host, err) };
        if err_failed(err) || store.is_null() {
            return;
        }
        let schema = unsafe { (*store).schema };
        let first = unsafe { (*store).att_first };
        let narms = unsafe { rd_off::<c_int>(cohort, OFF_COHORT_NARMS) }.max(0) as usize;
        let scans =
            unsafe { host_alloc_in(ptr::null_mut(), narms.max(1) * AGG_SCAN_SIZE, 64, true) }
                .cast::<u8>();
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
            let si = unsafe { scans.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
            let arm_i = unsafe { arms.cast::<u8>().add(i * ARM_SIZE).cast::<c_void>() };
            unsafe {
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
            }
            if err_failed(err) {
                return;
            }
            total_cols += unsafe { rd_off::<c_int>(si, OFF_AS_NCOLS) }.max(0) as usize;
        }
        let mut leaves = Vec::with_capacity(total_cols.max(1));
        let mut dict_leaves = Vec::with_capacity(total_cols.max(1));
        for i in 0..narms {
            let si = unsafe { scans.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
            let nc = unsafe { rd_off::<c_int>(si, OFF_AS_NCOLS) }.max(0) as usize;
            let cols_base = unsafe { rd_off::<*const u8>(si, OFF_AS_COLS) };
            for c in 0..nc {
                let cptr = unsafe { cols_base.add(c * AGG_COL_SIZE).cast::<c_void>() };
                let lf = unsafe { rd_off::<c_int>(cptr, OFF_AC_LEAF) };
                if lf >= 0 {
                    leaves.push(lf);
                    dict_leaves.push(unsafe {
                        col_dict_ok(cptr) || rd_off::<bool>(cptr, OFF_AC_MEMBER_KEY)
                    });
                }
            }
        }
        let nleaves = leaves.len() as c_int;
        if is_table {
            let mut sq: CSiftStoreQuals = unsafe { core::mem::zeroed() };
            let sncols = unsafe { (*schema).ncols }.max(1) as usize;
            let nan_leaves = vec![true; sncols];
            let mut tids_unneeded = true;
            for i in 0..narms {
                let si = unsafe { scans.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
                let spec_i = unsafe { rd_off::<*const c_void>(si, OFF_AS_SPEC) };
                let ok = unsafe {
                    rd_off::<*mut c_void>(si, OFF_AS_ROWS).is_null()
                        && !rd_off::<bool>(si, OFF_AS_MEMBERS)
                        && !rd_off::<bool>(spec_i, OFF_SPEC_TID_RANGE)
                };
                tids_unneeded &= ok;
            }
            if nkeys >= 0 {
                unsafe {
                    sift_f2as_pg_agg_store_key_preds(
                        heap,
                        store,
                        keys,
                        nkeys,
                        ptr::from_mut(&mut sq).cast(),
                        err,
                    );
                }
                if err_failed(err) {
                    return;
                }
            }
            if sq.recheck {
                unsafe {
                    sift_f2as_pg_err_raise(
                        2,
                        ptr::null_mut(),
                        0,
                        c"sift: a fused aggregate scan of a table with a qual its store does not decide"
                            .as_ptr(),
                        c"".as_ptr(),
                        err,
                    );
                }
                return;
            }
            if sq.possible {
                let mut nzones = 0i32;
                let zones = unsafe { arms_zones(&a, arms, heap, schema, first, &mut nzones, err) };
                if err_failed(err) {
                    return;
                }
                let mut want_dict = false;
                for i in 0..narms {
                    let si = unsafe { scans.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
                    if unsafe {
                        !rd_off::<*mut c_void>(si, OFF_AS_ROWS).is_null()
                            || rd_off::<bool>(si, OFF_AS_MEMBERS)
                    } {
                        want_dict = true;
                        break;
                    }
                }
                let mut tdict = Vec::new();
                if want_dict {
                    let st_nc = unsafe { (*store).ncols }.max(1) as usize;
                    tdict.resize(st_nc, false);
                    for j in 0..leaves.len() {
                        tdict[leaves[j] as usize] |= dict_leaves[j];
                    }
                }
                let mut o: CSiftStoreScanOpts = unsafe { core::mem::zeroed() };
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
                o.grans = unsafe { scans.add(OFF_AS_GRANS).cast() };
                o.tids_unneeded = tids_unneeded;
                o.deferred_leaves = true;
                o.zones = zones;
                o.nzones = nzones;
                unsafe {
                    sift_f2as_pg_store_scan_sink(
                        &o,
                        sift_f2as_pg_arms_sink_fn(),
                        ptr::from_mut(&mut a).cast(),
                        err,
                    );
                }
                if !err_failed(err) {
                    unsafe { sift_f2_agg_flush_grans(scans.cast()) };
                }
            }
        } else {
            let lead = scans.cast::<c_void>();
            let spec0 = unsafe { rd_off::<*const c_void>(arms, OFF_ARM_SPEC) };
            let router = unsafe { sift_f2as_pg_agg_scope_router(spec0, err) };
            if err_failed(err) {
                return;
            }
            unsafe { wr_off(lead, OFF_AS_ROUTER, router) };
            let mut nzones = 0i32;
            let zones = unsafe { arms_zones(&a, arms, index, schema, first, &mut nzones, err) };
            if err_failed(err) {
                return;
            }
            unsafe {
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
        }
        if !err_failed(err) {
            for i in 0..narms {
                let si = unsafe { scans.add(i * AGG_SCAN_SIZE).cast::<c_void>() };
                let arm_i = unsafe { arms.cast::<u8>().add(i * ARM_SIZE).cast::<c_void>() };
                let star_i = unsafe { rd_off::<*mut c_void>(arm_i, OFF_ARM_STAR) };
                unsafe { sift_f2as_pg_agg_scan_end(si, star_i, err) };
                if err_failed(err) {
                    return;
                }
            }
        }
    })();
    err_status(err)
}

/// # Safety
/// `s`, `scan`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_scan_set_rows_bound(
    s: *const c_void,
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let col = unsafe { sift_f2as_pg_agg_rows_bound_leaf(s) };
    if col >= 0 {
        let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
        let mut sink_leaf = 0i32;
        for i in 0..(col as usize) {
            let leaf =
                unsafe { rd_off::<c_int>(cols_base.add(i * AGG_COL_SIZE).cast(), OFF_AC_LEAF) };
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
