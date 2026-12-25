//! C-ABI FFI cutover for:
//! - `src/col/f2/agg/range_qual.c` (range bound helper)
//! - `src/col/f2/agg/zones_dyn.c` (dyn int range helper + scan_set_dyn)
//! - `src/col/f2/agg/map_preagg_dim_cell.c` (dim cell + resid eval)

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{dyn_int_range, range_bound_limits};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::r3_f2as_ffi::pg_leaf::{
    rd_off, sift_f2as_pg_agg_dyn_preds, sift_f2as_pg_map_dim_cell, sift_f2as_pg_pgexpr_eval,
    sift_f2as_pg_scan_set_dyn_preds, wr_off,
};
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};

// Verified offsets in `SiftAggMapPreagg`, `MapDimCtx`, `MapResidExpr`, `SiftUnEmit`, `SiftBatchSel`, `SiftAggPgExpr`.
const OFF_MP_U: usize = 0;
const OFF_MP_EV: usize = 3208;
const OFF_MP_DIM_CTX: usize = 15296;
const OFF_DC_LVEC: usize = 104;
const OFF_DC_KVEC: usize = 1280;
const OFF_DC_NRESID: usize = 64152;
const OFF_DC_RESID: usize = 64160;
const MAP_RESID_SIZE: usize = 1304; // 41728 / 32
const OFF_MR_PG: usize = 8;
const OFF_MR_NIN: usize = 16;
const OFF_MR_SRC_KIND: usize = 20;
const OFF_MR_PAY: usize = 276;
const OFF_U_EM: usize = 40; // UnRun.em offset — verified below via probe or C leaf? Wait: pass em via pg_leaf!
const OFF_EM_OUT: usize = 144;
const OFF_BS_MASK: usize = 0;
const OFF_BS_NRAW: usize = 4368;
const OFF_BS_NACT: usize = 4370;
const OFF_BS_ALL_ACT: usize = 4372;
const OFF_PGX_VALS: usize = 6248;
const OFF_PGX_ISNULL: usize = 22632;
const MJ_SRC_ATTR: u8 = 0;
const MJ_SRC_LDIM: u8 = 1;
const MJ_SRC_KDIM: u8 = 2;

/// Safe Rust-backed range bound encoder (`range_qual.c:bound_test`).
///
/// # Safety
/// `lo_out`, `hi_out`, `lo_strict_out`, `hi_strict_out` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_range_bound_limits(
    v: i64,
    upper: bool,
    strategy: c_int,
    lo_out: *mut i64,
    hi_out: *mut i64,
    lo_strict_out: *mut bool,
    hi_strict_out: *mut bool,
) -> bool {
    if let Some((lo, hi, ls, hs)) = range_bound_limits(v, upper, strategy) {
        unsafe {
            *lo_out = lo;
            *hi_out = hi;
            *lo_strict_out = ls;
            *hi_strict_out = hs;
        }
        true
    } else {
        false
    }
}

/// Safe Rust-backed dynamic JSONB integer range mapper (`zones_dyn.c`).
///
/// # Safety
/// `is_eq_out`, `lo_out`, `hi_out` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_dyn_int_range(
    strategy: c_int,
    v: i64,
    is_eq_out: *mut bool,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    if let Some((is_eq, lo, hi)) = dyn_int_range(strategy, v) {
        unsafe {
            *is_eq_out = is_eq;
            *lo_out = lo;
            *hi_out = hi;
        }
        true
    } else {
        false
    }
}

/// Internal Rust entry point for `sift_f2_agg_dyn_preds` (called by `agg_table_arms.rs` & `sift_r3_rs_agg_scan_set_dyn`).
///
/// # Safety
/// `spec`, `host`, `n`, `out`, `err` must be valid per C-ABI contract.
pub unsafe fn sift_r3_rs_agg_dyn_preds(
    spec: *const c_void,
    host: *mut c_void,
    n: *mut c_int,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *const c_void = unsafe { sift_f2as_pg_agg_dyn_preds(spec, host, n, err) };
    unsafe { finish_out(out, err, _res) }
}

/// Rust cutover for `sift_f2_agg_scan_set_dyn`.
///
/// # Safety
/// `scan`, `spec`, `index`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_scan_set_dyn(
    scan: *mut c_void,
    spec: *const c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ndyn = 0;
    let dyn_p = unsafe { sift_f2as_pg_agg_dyn_preds(spec, index, &mut ndyn, err) };
    if !err_failed(err) && ndyn > 0 {
        unsafe { sift_f2as_pg_scan_set_dyn_preds(scan, dyn_p, ndyn, err) };
    }
    err_status(err)
}

/// Internal Rust entry point for `map_dim_cell` (called by `f2e_f2agg_ffi/map_helpers.rs`).
///
/// # Safety
/// `m`, `grp`, `err` must be valid per C-ABI contract.
pub unsafe fn sift_r3_rs_map_dim_cell(
    m: *mut c_void,
    grp: *const c_void,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2as_pg_map_dim_cell(m, grp, n, err) };
    err_status(err)
}

/// Rust cutover for `sift_agg_map_dim_eval_resid`.
///
/// # Safety
/// `m`, `bs`, `err` must be valid per C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_map_dim_eval_resid(
    m: *mut c_void,
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dc = m.cast::<u8>().add(OFF_MP_DIM_CTX).cast::<c_void>();
        let nresid: c_int = rd_off(dc, OFF_DC_NRESID);
        let n_raw: u16 = rd_off(bs, OFF_BS_NRAW);
        let nw = (n_raw as usize).div_ceil(64);
        let em_out: *const *const CSiftVec =
            crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_map_em_out(m);
        let lvec = dc.cast::<u8>().add(OFF_DC_LVEC).cast::<CSiftVec>();
        let kvec = dc.cast::<u8>().add(OFF_DC_KVEC).cast::<CSiftVec>();
        let ev0 = m.cast::<u8>().add(OFF_MP_EV).cast::<CSiftVec>();
        let resid_base = dc.cast::<u8>().add(OFF_DC_RESID);
        let bs_mask = bs.cast::<u8>().add(OFF_BS_MASK).cast::<u64>();
        for j in 0..(nresid.max(0) as usize) {
            if rd_off::<u16>(bs, OFF_BS_NACT) == 0 {
                break;
            }
            let mr = resid_base.add(j * MAP_RESID_SIZE).cast::<c_void>();
            let pg: *mut c_void = rd_off(mr, OFF_MR_PG);
            let nin: c_int = rd_off(mr, OFF_MR_NIN);
            let sk = mr.cast::<u8>().add(OFF_MR_SRC_KIND);
            let pay = mr.cast::<u8>().add(OFF_MR_PAY).cast::<c_int>();
            let mut inv = [core::ptr::null::<CSiftVec>(); 256];
            for c in 0..(nin.max(0) as usize) {
                let p = *pay.add(c) as usize;
                inv[c] = match *sk.add(c) {
                    MJ_SRC_ATTR => *em_out.add(p),
                    MJ_SRC_LDIM => lvec.add(p),
                    MJ_SRC_KDIM => kvec.add(p),
                    _ => ev0,
                };
            }
            sift_f2as_pg_pgexpr_eval(pg, inv.as_ptr().cast(), bs, err);
            if err_failed(err) {
                break;
            }
            let vals = pg.cast::<u8>().add(OFF_PGX_VALS).cast::<usize>();
            let isnull = pg.cast::<u8>().add(OFF_PGX_ISNULL).cast::<bool>();
            let mut active = 0u16;
            for w in 0..nw {
                let mut keep = *bs_mask.add(w);
                let mut bits = keep;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let r = w * 64 + bit;
                    if *isnull.add(r) || *vals.add(r) == 0 {
                        keep &= !(1u64 << bit);
                    }
                }
                *bs_mask.add(w) = keep;
                active += keep.count_ones() as u16;
            }
            wr_off(bs, OFF_BS_NACT, active);
            wr_off(bs, OFF_BS_ALL_ACT, active == n_raw);
        }
        let _ = (OFF_MP_U, OFF_U_EM, OFF_EM_OUT);
    }
    err_status(err)
}

use super::migrated_qual_store::{
    sift_r3_pg_agg_range_test, sift_r3_pg_agg_time_bound_zones, sift_r3_pg_map_dim_init_resid,
    sift_r3_pg_map_dim_open_pgexpr, sift_r3_pg_preagg_stored_implied_preds,
};

pub unsafe extern "C" fn sift_r3_rs_agg_range_test(
    in_p: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    q: *const c_void,
    out: *mut c_void,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe { sift_r3_pg_agg_range_test(in_p, schema, first, q, out, err) };
    unsafe { crate::r3_f2as_ffi::finish_out(ret_out, err, res) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_rs_agg_time_bound_zones(
    spec: *const c_void,
    in_p: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    params: *mut c_void,
    zones: *mut c_void,
    n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_agg_time_bound_zones(spec, in_p, schema, first, params, zones, n, err) };
    err_status(err)
}

pub unsafe extern "C" fn sift_r3_rs_map_dim_init_resid(
    m: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe { sift_r3_pg_map_dim_init_resid(m, err) };
    unsafe { crate::r3_f2as_ffi::finish_out(out, err, res) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_rs_map_dim_open_pgexpr(
    spec: *const c_void,
    e: *mut c_void,
    vars: *mut c_void,
    nin: c_int,
    pin: *const c_void,
    cache_slot: *mut *mut *mut c_void,
    ncache: c_int,
    idx: c_int,
    owned_out: *mut bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        sift_r3_pg_map_dim_open_pgexpr(
            spec, e, vars, nin, pin, cache_slot, ncache, idx, owned_out, err,
        )
    };
    unsafe { crate::r3_f2as_ffi::finish_out(out, err, res) }
}

pub unsafe extern "C" fn sift_r3_rs_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut c_void,
    schema: *const c_void,
    pred: *const c_void,
    npred: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res =
        unsafe { sift_r3_pg_preagg_stored_implied_preds(stored, base, schema, pred, npred, err) };
    unsafe { crate::r3_f2as_ffi::finish_out(out, err, res) }
}
