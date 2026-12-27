//! Direct Rust implementations replacing `src/host_pg/agg_exec_sql.c`:
//! - `sift_stats_rollup_miss`, `sift_stats_share`, `sift_stats_refusal`
//! - `sift_rs_sql_stats_rows`, `sift_rs_sql_stats_reset`,
//!   `sift_rs_sql_col_rollup_misses`, `sift_rs_sql_suggest_indexes`
//! - `sift_rs_sql_approx_{trans,combine,serial,deserial,final}`
//! - `sift_agg_agg_sketch`, `sift_agg_sketch_acc`, `sift_approx_vec_ok`

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

thread_local! {
    static LOCAL_REFUSED: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
    static LOCAL_LIMIT: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
}

fn bump_local(cell: &'static std::thread::LocalKey<RefCell<Vec<i64>>>, idx: c_int) {
    if idx < 0 {
        return;
    }
    let u = idx as usize;
    cell.with(|c| {
        let mut v = c.borrow_mut();
        if v.len() <= u {
            v.resize(u + 1, 0);
        }
        v[u] += 1;
    });
}

fn read_local(cell: &'static std::thread::LocalKey<RefCell<Vec<i64>>>, idx: usize) -> i64 {
    cell.with(|c| c.borrow().get(idx).copied().unwrap_or(0))
}

use sift_abi::agg::{SAGG_GEN_PG, SAGG_OSA};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::approx_ops::{
    approx_sketch_eligible, approx_vec_eligible, classify_approx_hash_kind,
};
use sift_host::SiftError;

use crate::abi::agg::CAggAcc;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::c_host::sift_host_alloc;
use crate::host::sift_agg_refusal_row;
use crate::host::{
    sift_rs_stats_miss_get, sift_rs_stats_misses_count, sift_rs_stats_misses_reset,
    sift_rs_stats_misses_sorted_order, sift_rs_stats_rollup_miss,
};
use sift_pg_core::sys::hll::SiftHll;
use sift_pg_core::sys::hll::{
    sift_hll_add, sift_hll_check, sift_hll_estimate, sift_hll_hash_bytes, sift_hll_hash_i32,
    sift_hll_hash_i64, sift_hll_init, sift_hll_merge, sift_hll_merge_blob,
};

use crate::abi::core_args::{SiftCoreBArgs, cb_sql_stream};
use crate::common::{
    ERRCODE_INSUFFICIENT_PRIV, ERRCODE_INSUFFICIENT_RES, ERRCODE_UNDEFINED_FUNC, pg_run,
    pg_run_void,
};

const STATS_MISSES: usize = 256;
use sift_pg_base::abi::consts::AGGGEN_INIT;

pub const SQL_OP_STATS_SHARE: u32 = 1;
pub const SQL_OP_STATS_REFUSAL: u32 = 2;
pub const SQL_OP_STATS_RESET: u32 = 3;
pub const SQL_OP_STATS_PREPARE: u32 = 4;
pub const SQL_OP_STATS_READ_STAT: u32 = 5;
pub const SQL_OP_STATS_READ_REFUSED: u32 = 6;
pub const SQL_OP_STATS_READ_LIMIT: u32 = 7;
pub const SQL_OP_STATS_PUT_ROW: u32 = 8;
pub const SQL_OP_SRF_INIT: u32 = 9;
pub const SQL_OP_SUGGEST_CHECK_PUT: u32 = 10;
pub const SQL_OP_MISS_PUT_ROW: u32 = 11;
pub const SQL_OP_APPROX_CXT: u32 = 12;
pub const SQL_OP_APPROX_TRANS_SETUP: u32 = 13;
pub const SQL_OP_APPROX_HASH_EXT: u32 = 14;
pub const SQL_OP_APPROX_DETOAST_TEXT: u32 = 15;
pub const SQL_OP_APPROX_UUID_BYTES: u32 = 16;
pub const SQL_OP_APPROX_SERIAL: u32 = 17;
pub const SQL_OP_APPROX_DESERIAL_BYTES: u32 = 18;
pub const SQL_OP_SKETCH_REF_INFO: u32 = 20;
pub const SQL_OP_APPROX_VEC_INFO: u32 = 21;
pub const SQL_OP_APPROX_FCINFO_ARG: u32 = 22;

// ============================================================================
// 1. Stats & rollup misses (`agg/stats.h` + SQL SRFs)
// ============================================================================

/// Records a session rollup/preagg miss (`sift_stats_rollup_miss`).
///
/// # Safety
/// `slug` must be a valid NUL-terminated C string.
pub unsafe fn sift_stats_rollup_miss(
    rel: u32,
    slug: *const c_char,
    fixable: bool,
    scans: i64,
    units: i64,
) {
    // SAFETY: forwards to `agg_root_ffi::sift_rs_stats_rollup_miss`.
    unsafe { sift_rs_stats_rollup_miss(rel, slug, fixable, scans, units) };
}

/// Adds `n` to shared server stat counter `s` (`sift_stats_share`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_stats_share(s: c_int, n: i64) {
    if n == 0 {
        return;
    }
    let mut a = SiftCoreBArgs {
        i0: i64::from(s),
        i1: n,
        ..SiftCoreBArgs::default()
    };
    let _ = cb_sql_stream(SQL_OP_STATS_SHARE, &mut a);
}

/// Records a planner refusal `(why, lim)` in local and shared counters (`sift_stats_refusal`).
pub extern "C" fn sift_stats_refusal(why: c_int, lim: c_int) {
    bump_local(&LOCAL_REFUSED, why);
    bump_local(&LOCAL_LIMIT, lim);
    let mut a = SiftCoreBArgs {
        i0: i64::from(why),
        i1: i64::from(lim),
        ..SiftCoreBArgs::default()
    };
    let _ = cb_sql_stream(SQL_OP_STATS_REFUSAL, &mut a);
}

/// Runs `sift.stats()` / `sift.stats(local => bool)` SQL SRF (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_stats_rows(
    fcinfo: *mut sift_abi::HostCallInfo,
    local: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let mut prep = SiftCoreBArgs {
                    p0: fcinfo.cast(),
                    b0: local,
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(SQL_OP_STATS_PREPARE, &mut prep)?;
                // b0 = priv_ok, p0 = SharedStats* (or null), p1 = unavail_why cstr, i0/i1/u0 = counts
                if !local && !prep.b0 {
                    return Err(SiftError::HostSqlState {
                sqlstate: ERRCODE_INSUFFICIENT_PRIV,
                msg: "permission denied to read the counters of the server".into(),
                detail: "Only roles with the privileges of the \"pg_read_all_stats\" role may read what every session of the server did.".into(),
                hint: "sift.stats(local => true) returns the counters of this session.".into(),
            });
                }
                if !local && prep.p0.is_null() {
                    let why = sift_pg_base::guard::cstr_or_empty(prep.p1.cast::<c_char>());
                    return Err(SiftError::HostSqlState {
                        sqlstate: ERRCODE_INSUFFICIENT_RES,
                        msg: "sift.stats: the counters of the server need shared memory".into(),
                        detail: why.to_owned(),
                        hint: "sift.stats(local => true) returns the counters of this session."
                            .into(),
                    });
                }
                let tbl = prep.p0;
                let n_stats = prep.i0.max(0) as usize;
                let n_refuse = prep.i1.max(0) as usize;
                let n_lim = prep.u0 as usize;

                for i in 0..n_stats {
                    let mut r = SiftCoreBArgs {
                        p0: tbl,
                        i0: i as i64,
                        b0: local,
                        ..SiftCoreBArgs::default()
                    };
                    cb_sql_stream(SQL_OP_STATS_READ_STAT, &mut r)?;
                    // p1 = stat_name[i], i1 = value
                    let mut put = SiftCoreBArgs {
                        p0: fcinfo.cast(),
                        p1: r.p1,
                        i0: r.i1,
                        ..SiftCoreBArgs::default()
                    };
                    cb_sql_stream(SQL_OP_STATS_PUT_ROW, &mut put)?;
                }
                for i in 1..n_refuse {
                    let val = if local {
                        read_local(&LOCAL_REFUSED, i)
                    } else {
                        let mut r = SiftCoreBArgs {
                            p0: tbl,
                            i0: i as i64,
                            ..SiftCoreBArgs::default()
                        };
                        cb_sql_stream(SQL_OP_STATS_READ_REFUSED, &mut r)?;
                        r.i1
                    };
                    if val > 0 {
                        let mut slug = ptr::null();
                        let mut text = ptr::null();
                        let mut action = ptr::null();
                        let mut limit = false;
                        let ok = sift_agg_refusal_row(
                            i as c_int,
                            &mut slug,
                            &mut text,
                            &mut action,
                            &mut limit,
                        );
                        let slug_s = if ok {
                            sift_pg_base::guard::cstr_or_empty(slug)
                        } else {
                            ""
                        };
                        let label =
                            std::ffi::CString::new(format!("refused.{slug_s}")).unwrap_or_default();
                        let mut put = SiftCoreBArgs {
                            p0: fcinfo.cast(),
                            p1: label.as_ptr().cast_mut().cast::<c_void>(),
                            i0: val,
                            ..SiftCoreBArgs::default()
                        };
                        cb_sql_stream(SQL_OP_STATS_PUT_ROW, &mut put)?;
                    }
                }
                for i in 0..n_lim {
                    let mut r = SiftCoreBArgs {
                        p0: tbl,
                        i0: i as i64,
                        b0: local,
                        ..SiftCoreBArgs::default()
                    };
                    let val = if local {
                        read_local(&LOCAL_LIMIT, i)
                    } else {
                        cb_sql_stream(SQL_OP_STATS_READ_LIMIT, &mut r)?;
                        r.i1
                    };
                    if val > 0 {
                        if local {
                            cb_sql_stream(SQL_OP_STATS_READ_LIMIT, &mut r)?;
                        }
                        let lim_s = sift_pg_base::guard::cstr_or_empty(r.p1.cast::<c_char>());
                        let label =
                            std::ffi::CString::new(format!("limit.{lim_s}")).unwrap_or_default();
                        let mut put = SiftCoreBArgs {
                            p0: fcinfo.cast(),
                            p1: label.as_ptr().cast_mut().cast::<c_void>(),
                            i0: val,
                            ..SiftCoreBArgs::default()
                        };
                        cb_sql_stream(SQL_OP_STATS_PUT_ROW, &mut put)?;
                    }
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// Resets local stats and rollup misses (`sift.stats_reset`, called via `SIFT_RS_CALL`).
///
/// # Safety
/// `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_stats_reset(err: *mut SiftErrBuf) -> SiftStatus {
    {
        let _f = || {
            LOCAL_REFUSED.with(|c| c.borrow_mut().fill(0));
            LOCAL_LIMIT.with(|c| c.borrow_mut().fill(0));
            let mut a = SiftCoreBArgs::default();
            cb_sql_stream(SQL_OP_STATS_RESET, &mut a)?;
            sift_rs_stats_misses_reset();
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

struct MissRow {
    rel: u32,
    tbl: u32,
    fixable: bool,
    index_only: bool,
    scans: i64,
    units: i64,
}

fn fetch_miss_row(
    idx: c_int,
    slug: &mut [c_char],
    advice: Option<&mut [c_char]>,
) -> Option<MissRow> {
    let mut r = MissRow {
        rel: 0,
        tbl: 0,
        fixable: false,
        index_only: false,
        scans: 0,
        units: 0,
    };
    let (ap, al) = match advice {
        Some(buf) => (buf.as_mut_ptr(), buf.len()),
        None => (ptr::null_mut(), 0),
    };
    // SAFETY: buffers are writable for their declared capacities.
    let ok = unsafe {
        sift_rs_stats_miss_get(
            idx,
            &mut r.rel,
            &mut r.tbl,
            &mut r.fixable,
            &mut r.index_only,
            &mut r.scans,
            &mut r.units,
            slug.as_mut_ptr(),
            slug.len(),
            ap,
            al,
        )
    };
    ok.then_some(r)
}

/// Runs `sift.suggest_indexes()` SQL SRF (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_suggest_indexes(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let mut init = SiftCoreBArgs {
                p0: fcinfo.cast(),
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(SQL_OP_SRF_INIT, &mut init)?;
            let n = sift_rs_stats_misses_count().max(0);
            let mut slug: [c_char; 256] = [0; 256];
            let mut advice: Vec<c_char> = vec![0; 4096];
            for i in 0..n {
                let Some(m) = fetch_miss_row(i, &mut slug, Some(&mut advice)) else {
                    continue;
                };
                if advice[0] == 0 {
                    continue;
                }
                let mut put = SiftCoreBArgs {
                    p0: fcinfo.cast(),
                    p1: slug.as_ptr().cast_mut().cast::<c_void>(),
                    p2: advice.as_ptr().cast_mut().cast::<c_void>(),
                    u0: u64::from(m.rel),
                    u1: u64::from(m.tbl),
                    i0: m.scans,
                    i1: m.units,
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(SQL_OP_SUGGEST_CHECK_PUT, &mut put)?;
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Runs `sift.col_rollup_misses()` SQL SRF (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_col_rollup_misses(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let mut init = SiftCoreBArgs {
                    p0: fcinfo.cast(),
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(SQL_OP_SRF_INIT, &mut init)?;
                let mut order = [0i32; STATS_MISSES];
                let n = sift_rs_stats_misses_sorted_order(order.as_mut_ptr(), STATS_MISSES as c_int)
                    .max(0) as usize;
                let mut slug: [c_char; 256] = [0; 256];
                for &idx in order.iter().take(n) {
                    let Some(m) = fetch_miss_row(idx, &mut slug, None) else {
                        continue;
                    };
                    if m.index_only {
                        continue;
                    }
                    let mut put = SiftCoreBArgs {
                        p0: fcinfo.cast(),
                        p1: slug.as_ptr().cast_mut().cast::<c_void>(),
                        u0: u64::from(m.rel),
                        i0: m.scans,
                        i1: m.units,
                        b0: m.fixable,
                        ..SiftCoreBArgs::default()
                    };
                    cb_sql_stream(SQL_OP_MISS_PUT_ROW, &mut put)?;
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

// ============================================================================
// 2. sift.approx_count_distinct SQL & planner/exec helpers
// ============================================================================

unsafe fn approx_new_hll(cx: *mut c_void) -> Result<*mut SiftHll, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let h = sift_host_alloc(
            cx.cast::<HostMemCtx>(),
            ptr::null_mut(),
            core::mem::size_of::<SiftHll>(),
            0,
            false,
            &mut eb,
        )
        .cast::<SiftHll>();
        if h.is_null() {
            return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
        }
        sift_hll_init(h, cx.cast::<HostMemCtx>());
        Ok(h)
    }
}

unsafe fn approx_hash_datum_rs(kind: c_int, ah: *mut c_void, d: u64) -> Result<u64, SiftError> {
    match kind {
        1 => Ok(sift_hll_hash_i32(i32::from(d as i16))),
        2 => Ok(sift_hll_hash_i32(d as i32)),
        3 => Ok(sift_hll_hash_i64(d as i64)),
        4 => {
            let mut a = SiftCoreBArgs {
                u0: d,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(SQL_OP_APPROX_DETOAST_TEXT, &mut a)?;
            // p0 = VARDATA_ANY(t), u0 = VARSIZE_ANY_EXHDR(t)
            Ok(unsafe { sift_hll_hash_bytes(a.p0, a.u0 as c_int) })
        }
        5 => {
            let mut a = SiftCoreBArgs {
                u0: d,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(SQL_OP_APPROX_UUID_BYTES, &mut a)?;
            Ok(unsafe { sift_hll_hash_bytes(a.p0, 16) })
        }
        _ => {
            let mut a = SiftCoreBArgs {
                p0: ah,
                u0: d,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(SQL_OP_APPROX_HASH_EXT, &mut a)?;
            Ok(a.u0)
        }
    }
}

/// Hashes a native/text/uuid Datum for vectorized HLL folding (`cube_approx.rs`).
pub fn approx_hash_simple_datum(typid: u32, d: u64) -> u64 {
    let kind = classify_approx_hash_kind(typid, true);
    pg_run(0, || {
        // SAFETY: `kind` is 1..=5 so `ah` is unused.
        unsafe { approx_hash_datum_rs(kind, ptr::null_mut(), d) }
    })
}

fn approx_cxt_rs(fcinfo: *mut sift_abi::HostCallInfo) -> Result<*mut c_void, SiftError> {
    let mut cxt = SiftCoreBArgs {
        p0: fcinfo.cast(),
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(SQL_OP_APPROX_CXT, &mut cxt)?;
    if !cxt.b0 {
        return Err(SiftError::Unsupported {
            msg:
                "the support functions of sift.approx_count_distinct run only inside the aggregate"
                    .into(),
            detail: String::new(),
            hint: "Call sift.approx_count_distinct(x).".into(),
        });
    }
    Ok(cxt.p1)
}

fn fcinfo_arg_rs(fcinfo: *mut sift_abi::HostCallInfo, idx: i64) -> Result<(bool, u64), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: fcinfo.cast(),
        i0: idx,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(SQL_OP_APPROX_FCINFO_ARG, &mut a)?;
    Ok((a.b0, a.u0))
}

/// Runs `sift_approx_trans` (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_approx_trans(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let aggcxt = approx_cxt_rs(fcinfo)?;
                let (n0, v0) = fcinfo_arg_rs(fcinfo, 0)?;
                let h = if !n0 {
                    v0 as usize as *mut SiftHll
                } else {
                    approx_new_hll(aggcxt)?
                };
                let (n1, v1) = fcinfo_arg_rs(fcinfo, 1)?;
                if !n1 {
                    let mut setup = SiftCoreBArgs {
                        p0: fcinfo.cast(),
                        ..SiftCoreBArgs::default()
                    };
                    cb_sql_stream(SQL_OP_APPROX_TRANS_SETUP, &mut setup)?;
                    let (kind, ah) = if setup.b0 {
                        let k = classify_approx_hash_kind(setup.u0 as u32, setup.b1);
                        let mut finish = SiftCoreBArgs {
                            p0: fcinfo.cast(),
                            i0: i64::from(k),
                            u0: setup.u0,
                            u1: setup.u1,
                            b0: true,
                            ..SiftCoreBArgs::default()
                        };
                        cb_sql_stream(SQL_OP_APPROX_TRANS_SETUP, &mut finish)?;
                        if !finish.b0 {
                            let ty = sift_pg_base::guard::cstr_or_empty(finish.p2.cast::<c_char>());
                            return Err(SiftError::HostSqlState {
                        sqlstate: ERRCODE_UNDEFINED_FUNC,
                        msg: format!("could not identify an extended hash function for type {ty}"),
                        detail: String::new(),
                        hint: "sift.approx_count_distinct needs a type with a hash operator class."
                            .into(),
                    });
                        }
                        (k, finish.p1)
                    } else {
                        (setup.i0 as c_int, setup.p1)
                    };
                    let hv = approx_hash_datum_rs(kind, ah, v1)?;
                    sift_hll_add(h, hv);
                }
                *out = h as usize as u64;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// Runs `sift_approx_combine` (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo`, `out`, `isnull_out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_approx_combine(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let (n0, v0) = fcinfo_arg_rs(fcinfo, 0)?;
                let (n1, v1) = fcinfo_arg_rs(fcinfo, 1)?;
                if n1 {
                    if n0 {
                        *isnull_out = true;
                    } else {
                        *isnull_out = false;
                        *out = v0;
                    }
                    return Ok(());
                }
                let dst = if n0 {
                    let aggcxt = approx_cxt_rs(fcinfo)?;
                    approx_new_hll(aggcxt)?
                } else {
                    v0 as usize as *mut SiftHll
                };
                let src = v1 as usize as *const SiftHll;

                sift_hll_merge(dst, src);
                *isnull_out = false;
                *out = dst as usize as u64;

                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// Runs `sift_approx_serial` (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_approx_serial(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let mut a = SiftCoreBArgs {
                p0: fcinfo.cast(),
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(SQL_OP_APPROX_SERIAL, &mut a)?;
            // SAFETY: `out` is writable.
            unsafe { *out = a.u0 };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Runs `sift_approx_deserial` (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_approx_deserial(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let aggcxt = approx_cxt_rs(fcinfo)?;
                let h = approx_new_hll(aggcxt)?;
                let mut ba = SiftCoreBArgs {
                    p0: fcinfo.cast(),
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(SQL_OP_APPROX_DESERIAL_BYTES, &mut ba)?;
                let len = ba.u0 as u32;
                if len > 0 {
                    let ptr = ba.p1.cast::<u8>();
                    if !sift_hll_check(ptr, len) {
                        return Err(SiftError::corrupt_other_data(
                            "malformed sift.approx_count_distinct state",
                        ));
                    }
                    sift_hll_merge_blob(h, ptr);
                }
                *out = h as usize as u64;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// Runs `sift_approx_final` (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `fcinfo`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sql_approx_final(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let (n0, v0) = fcinfo_arg_rs(fcinfo, 0)?;
            let est = if n0 {
                0
            } else {
                // SAFETY: non-null arg0 is a `SiftHll *`.
                unsafe { sift_hll_estimate(v0 as usize as *mut SiftHll) }
            };
            // SAFETY: `out` is writable.
            unsafe { *out = est };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Checks whether aggregate `a` in `spec` is an HLL sketch (`sift_agg_agg_sketch`).
///
/// # Safety
/// `spec` and `a` must be valid.
pub unsafe fn sift_agg_agg_sketch(spec: *const CSiftAggSpec, a: *const CSiftAggCall) -> bool {
    // SAFETY: `spec` and `a` are valid.
    unsafe {
        let call = &*a;
        if call.kind != SAGG_GEN_PG {
            return false;
        }
        let sp = &*spec;
        let mut at = 0usize;
        let mut cur = sp.agg;
        while (cur as usize) < (a as usize) {
            let k = (*cur).kind;
            if k == SAGG_GEN_PG || k == SAGG_OSA {
                at += 1;
            }
            cur = cur.add(1);
        }
        let mut ok = false;
        pg_run_void(|| {
            let mut ra = SiftCoreBArgs {
                p0: sp.genref,
                i0: at as i64,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(SQL_OP_SKETCH_REF_INFO, &mut ra)?;
            // i0 = nargs, u0 = flags (bit0=has_distinct, bit1=has_order, bit2=arg0_is_var, bit3=coll_ok, bit4=is_approx_fn)
            let f = ra.u0;
            ok = approx_sketch_eligible(
                call.kind,
                call.fclause,
                call.nxcols,
                call.arg.src,
                call.arg.jleaf,
                call.arg.derive,
                ra.i0 as c_int,
                (f & 1) != 0,
                (f & 2) != 0,
                (f & 4) != 0,
                (f & 8) != 0,
                (f & 16) != 0,
            );
            Ok(())
        });
        ok
    }
}

/// Initializes an `AggAcc` from a pre-aggregated HLL `blob` (`sift_agg_sketch_acc`).
///
/// # Safety
/// `blob`, `cx`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sketch_acc(blob: *const u8, cx: *mut c_void, out: *mut CAggAcc) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let h = approx_new_hll(cx)?;
        sift_hll_merge_blob(h, blob);
        *out = CAggAcc {
            n: AGGGEN_INIT,
            v0: h as usize as u64,
            v1: 0,
            aux: 0,
        };
        Ok(())
    });
}

/// Checks whether a generic PG aggregate `ga` can use vectorized HLL folding (`sift_approx_vec_ok`).
///
/// # Safety
/// `ga` must be a valid `AggGenAgg *`.
pub unsafe extern "C" fn sift_approx_vec_ok(ga: *const c_void) -> bool {
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut info = SiftCoreBArgs {
            p0: ga.cast_mut(),
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(SQL_OP_APPROX_VEC_INFO, &mut info)?;
        // i0 = nargs, u0 = typid, u1 = flags (bit0=is_approx_trans, bit1=sorted, bit2=arg0_varies, bit3=arg0_has_expr, bit4=coll_ok)
        let f = info.u1;
        ok = approx_vec_eligible(
            (f & 1) != 0,
            (f & 2) != 0,
            info.i0 as c_int,
            (f & 4) != 0,
            (f & 8) != 0,
            info.u0 as u32,
            (f & 16) != 0,
        );
        Ok(())
    });
    ok
}
