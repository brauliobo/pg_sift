//! External C-ABI exports and `pub(crate)` internal Rust entrypoints replacing
//! `agg_plan_join_{common,a,b,c,dim_guard,raise_order}.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_col_api::agg_join::rels_ops::{note_try_fact_call, test_try_fact_calls};
use sift_host::SiftError;

use crate::agg_core::plan::join_abi::CSiftAggJoinShape;
use crate::r3_ajsp_ffi::join_pg_leaf::{
    OID_DATE, OID_TIMESTAMP, SAGG_RCAT_EVAL_ORDER, SIFT_AGG_ARM_SINGLE, SIFT_AGG_REFUSE_JSON_ORDER,
    jpg, jpg_in, jpg4, list_append, list_len, list_make_ptrs, list_nth, p_u64, pc_u64, pg_call,
    pg_call_ret, pg_cost_gucs, pg_var_info, u64_p, u64_pm,
};

use super::{JoinExtCtx, call_join, ext_b, run_join, run_join_ctx};

#[derive(Copy, Clone, Default)]
struct TouchMemo {
    epoch: u64,
    root: u64,
    val: bool,
}

thread_local! {
    static TOUCH_MEMO: RefCell<([TouchMemo; 8], usize)> =
        const { RefCell::new(([TouchMemo { epoch: 0, root: 0, val: false }; 8], 0)) };
}

// ---- pub(crate) Rust entrypoints shared across join modules ----

#[inline]
pub(crate) const fn date_ts_pair(a: u32, b: u32) -> bool {
    (a == OID_DATE && b == OID_TIMESTAMP) || (a == OID_TIMESTAMP && b == OID_DATE)
}

pub(crate) fn join_key_types_agree(f: u32, d: u32, coll: u32) -> Result<bool, SiftError> {
    Ok(call_join(1, &[u64::from(f), u64::from(d), u64::from(coll)])? != 0)
}

pub(crate) fn join_ec_equates(ec: u64) -> Result<bool, SiftError> {
    Ok(call_join(3, &[ec])? != 0)
}

pub(crate) fn join_std_ec_ops(ec: u64) -> Result<bool, SiftError> {
    Ok(call_join(4, &[ec])? != 0)
}

pub(crate) fn join_key_op(ri: u64) -> Result<(u64, bool), SiftError> {
    let mut ov = [0u64; 2];
    run_join(6, &[ri, 1], &mut ov)?;
    Ok((ov[0], ov[1] != 0))
}

pub(crate) fn join_dim_rel_readable(root: u64, rel: u64) -> Result<bool, SiftError> {
    let mut ov = [0u64; 2];
    run_join(7, &[root, rel, 0], &mut ov)?;
    Ok(ov[0] != 0)
}

pub(crate) fn join_dim_rel_ok(root: u64, rel: u64, nd: i32) -> Result<bool, SiftError> {
    Ok(call_join(9, &[root, rel, nd as u64])? != 0)
}

pub(crate) fn join_dim_rel_passes(
    root: u64,
    rel: u64,
    nd: i32,
    mode: u32,
    on_pairs: bool,
) -> Result<bool, SiftError> {
    Ok(call_join(
        10,
        &[root, rel, nd as u64, u64::from(mode), u64::from(on_pairs)],
    )? != 0)
}

pub(crate) fn join_charge_and_lift(
    fact: u64,
    out_rel: u64,
    guess: f64,
    skew: f64,
    input_rows: f64,
    charge: *mut f64,
) -> Result<f64, SiftError> {
    let mut ov = [0u64; 1];
    run_join(
        12,
        &[
            fact,
            out_rel,
            guess.to_bits(),
            skew.to_bits(),
            input_rows.to_bits(),
            u64_pm(charge),
        ],
        &mut ov,
    )?;
    Ok(f64::from_bits(ov[0]))
}

pub(crate) fn join_key_prune_one(
    p: u64,
    fvar: u64,
    dim_rel: u64,
    dvar: u64,
) -> Result<(), SiftError> {
    let p0 = jpg4(89, p, 0, 0, &[])?;
    let p1 = jpg4(90, p, 0, 0, &[])?;
    let p2 = jpg4(91, p, 0, 0, &[])?;
    let p3 = jpg4(92, p, 0, 0, &[])?;
    let res = jpg4(
        507,
        p0[0],
        p0[1],
        2,
        &[fvar, dim_rel, 0, p2[2], p3[0] & 1, p2[3], dvar],
    )?;
    let share = f64::from_bits(res[0]);
    let keys = f64::from_bits(res[1]);
    // SAFETY: `p1[0]` is `&p->spec`.
    let cur_share =
        unsafe { (&*pc_u64::<crate::r3_aex_ffi::agg_abi::CSiftAggSpec>(p1[0])).key_share };
    if share < cur_share {
        jpg_in(152, p, share.to_bits(), 4, &[keys as i32 as i64 as u64])?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn join_add_result(
    p: u64,
    topk: u32,
    extra: u64,
    group_exprs: u64,
    children: u64,
    startup: f64,
    total: f64,
    input_rows: f64,
) -> Result<(), SiftError> {
    if topk > 0 {
        jpg_in(
            147,
            p,
            u64::from(topk),
            1,
            &[
                input_rows.to_bits(),
                children,
                startup.to_bits(),
                total.to_bits(),
            ],
        )?;
    } else {
        jpg_in(
            147,
            p,
            group_exprs,
            2,
            &[
                extra,
                children,
                startup.to_bits(),
                total.to_bits(),
                input_rows.to_bits(),
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn child_resno(tlist: u64, v: u64) -> Result<i32, SiftError> {
    let (varno, varattno, _, _, _, _, _) = pg_var_info(v)?;
    Ok(call_join(25, &[tlist, u64::from(varno), i64::from(varattno) as u64])? as i32)
}

pub(crate) fn target_has(target: u64, v: u64) -> Result<bool, SiftError> {
    let exprs = jpg(25, target, 0, 5)?;
    let (varno, varattno, _, _, _, _, _) = pg_var_info(v)?;
    Ok(call_join(26, &[exprs, u64::from(varno), i64::from(varattno) as u64])? != 0)
}

pub(crate) fn batch_path_rows(path: u64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(call_join(30, &[path])?))
}

pub(crate) fn join_collect_lateral(
    root: u64,
    base: u64,
    topk: bool,
) -> Result<(u64, u64), SiftError> {
    let mut ov = [0u64; 2];
    run_join(31, &[root, base, u64::from(topk)], &mut ov)?;
    Ok((ov[0], ov[1]))
}

pub(crate) fn join_fact_needs_elem(root: u64, lns: u64, f: i32) -> Result<bool, SiftError> {
    Ok(call_join(32, &[root, lns, f as u32 as u64])? != 0)
}

pub(crate) fn join_for_clauses_rs(
    root: u64,
    base: u64,
    fn_ptr: fn(u64, *mut c_void) -> Result<bool, SiftError>,
    arg: *mut c_void,
) -> Result<bool, SiftError> {
    let mut ov = [0u64; 1];
    run_join_ctx(
        5,
        JoinExtCtx::ForClauseRs { fn_ptr, arg },
        &[root, base],
        &mut ov,
    )?;
    Ok(ov[0] != 0)
}

pub(crate) fn join_place_period(sh: u64, ri: u64) -> Result<bool, SiftError> {
    Ok(call_join(50, &[sh, ri])? != 0)
}

pub(crate) fn join_place_bound(root: u64, sh: u64, ri: u64) -> Result<bool, SiftError> {
    Ok(call_join(51, &[root, sh, ri])? != 0)
}

pub(crate) fn join_make_periods_rs(
    root: u64,
    sh: u64,
    place: fn(u64, u64, u64) -> Result<bool, SiftError>,
    seen: u64,
) -> Result<bool, SiftError> {
    let mut ov = [0u64; 1];
    run_join_ctx(
        52,
        JoinExtCtx::PeriodPlaceRs { fn_ptr: place },
        &[root, sh, seen],
        &mut ov,
    )?;
    Ok(ov[0] != 0)
}

pub(crate) fn join_placeholder_in_quals(root: u64, base: u64) -> Result<bool, SiftError> {
    Ok(call_join(62, &[root, base])? != 0)
}

pub(crate) fn join_seed_resid(p: u64, sh: u64) -> Result<bool, SiftError> {
    let root = jpg4(89, p, 0, 0, &[])?[0];
    Ok(call_join(63, &[p, root, sh])? != 0)
}

pub(crate) fn join_seed_dims(
    p: u64,
    sh: u64,
    extra: u64,
    allow_tests: bool,
) -> Result<bool, SiftError> {
    let root = jpg4(89, p, 0, 0, &[])?[0];
    Ok(call_join(80, &[p, root, sh, extra, u64::from(allow_tests)])? != 0)
}

pub(crate) fn join_prep_test_dim(
    root: u64,
    upper: u64,
    out_rel: u64,
    sh: u64,
) -> Result<(bool, bool), SiftError> {
    let mut ov = [0u64; 2];
    run_join(90, &[root, upper, out_rel, sh], &mut ov)?;
    Ok((ov[0] != 0, ov[1] != 0))
}

pub(crate) fn join_test_dims_reordered(_p: u64, sh: u64) -> Result<bool, SiftError> {
    // SAFETY: `sh` is a valid `CSiftAggJoinShape*`.
    let td_bad = unsafe { (&*pc_u64::<CSiftAggJoinShape>(sh)).td_bad };
    if td_bad {
        let msg = b"EXISTS test dimension error-order proof failed\0";
        jpg_in(
            146,
            u64_p(SIFT_AGG_ARM_SINGLE.as_ptr()),
            u64::from(SIFT_AGG_REFUSE_JSON_ORDER),
            3,
            &[u64::from(SAGG_RCAT_EVAL_ORDER), u64_p(msg.as_ptr())],
        )?;
    }
    Ok(td_bad)
}

pub(crate) fn join_cut_rels(root: u64, out_rel: u64) -> Result<u64, SiftError> {
    call_join(100, &[root, out_rel])
}

pub(crate) fn join_raise_order_ok(p: u64, sh: u64, cut: u64) -> Result<bool, SiftError> {
    let p0 = jpg4(89, p, 0, 0, &[])?;
    Ok(call_join(102, &[p, p0[0], p0[2], sh, cut])? != 0)
}

pub(crate) fn join_rows_quiet(p: u64, sh: u64) -> Result<bool, SiftError> {
    let root = jpg4(89, p, 0, 0, &[])?[0];
    Ok(call_join(103, &[p, root, sh])? != 0)
}

fn par_paths(o: u64) -> Result<u64, SiftError> {
    let gucs = pg_cost_gucs()?;
    if ((jpg4(58, o, 0, 0, &[])?[0] >> 19) & 1) != 0 && gucs.max_parallel_workers_per_gather > 0 {
        Ok(jpg4(60, o, 0, 0, &[])?[1])
    } else {
        Ok(0)
    }
}

#[allow(clippy::too_many_arguments)]
fn empty_reads_call(
    root: u64,
    paths: u64,
    partial: u64,
    fact: u32,
    elem_rels: u64,
    for_probe: bool,
    key_raises: bool,
    want_none: bool,
) -> Result<(u32, u64), SiftError> {
    let fl = u64::from(for_probe) | (u64::from(key_raises) << 1) | (u64::from(want_none) << 2);
    let mut ov = [0u64; 3];
    run_join(
        131,
        &[root, paths, partial, u64::from(fact), elem_rels, fl],
        &mut ov,
    )?;
    Ok((ov[0] as u32, ov[1]))
}

pub(crate) fn join_empty_reads_dims(
    root: u64,
    o: u64,
    fact: u32,
    elem_rels: u64,
) -> Result<(u32, u64), SiftError> {
    let own = call_join(130, &[root, o])?;
    let par = par_paths(o)?;
    empty_reads_call(root, own, par, fact, elem_rels, false, false, true)
}

pub(crate) fn join_empty_reads_paths_dims(
    root: u64,
    ps: u64,
    par: u64,
    fact: u32,
    elem_rels: u64,
) -> Result<(u32, u64), SiftError> {
    let par_l = if par != 0 { list_make_ptrs(&[par])? } else { 0 };
    empty_reads_call(root, ps, par_l, fact, elem_rels, false, false, true)
}

pub(crate) fn join_probe_empty_reads(
    root: u64,
    o: u64,
    fact: u32,
    elem_rels: u64,
    key_raises: bool,
) -> Result<u32, SiftError> {
    let own = call_join(130, &[root, o])?;
    let par = par_paths(o)?;
    Ok(empty_reads_call(root, own, par, fact, elem_rels, true, key_raises, false)?.0)
}

pub(crate) fn join_first_quals(root: u64, fact: u64) -> Result<u64, SiftError> {
    let bri = jpg4(58, fact, 0, 0, &[])?[2];
    let ord = jpg(134, root, bri, 0)?;
    let n = list_len(ord)?;
    let mut quals = 0u64;
    for i in 0..n {
        let ri = list_nth(ord, i)?;
        quals = list_append(quals, jpg4(48, ri, 0, 0, &[])?[0])?;
    }
    jpg(105, quals, 0, 0)?;
    Ok(quals)
}

// ---- External C-ABI exports (only symbols called by non-owned C files) ----

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_key_types_agree(f: u32, d: u32, c: u32) -> bool {
    pg_call_ret(false, || join_key_types_agree(f, d, c))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_key_type_ok(t: u32) -> bool {
    pg_call_ret(false, || Ok(call_join(2, &[u64::from(t)])? != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_ec_equates(ec: *const c_void) -> bool {
    pg_call_ret(false, || join_ec_equates(u64_p(ec)))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_std_ec_ops(ec: *const c_void) -> bool {
    pg_call_ret(false, || join_std_ec_ops(u64_p(ec)))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_dim_rel_ok(r: *mut c_void, rel: *mut c_void, nd: c_int) -> bool {
    pg_call_ret(false, || join_dim_rel_ok(u64_pm(r), u64_pm(rel), nd))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_in_target(rel: *const c_void, v: *const c_void) -> bool {
    pg_call_ret(false, || Ok(call_join(11, &[u64_p(rel), u64_p(v)])? != 0))
}

/// # Safety
/// `fn_ptr` is a valid C predicate callback; `root`, `base`, `arg` match its contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_join_for_clauses(
    root: *mut c_void,
    base: *mut c_void,
    fn_ptr: *const c_void,
    arg: *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        let mut ov = [0u64; 1];
        run_join_ctx(
            5,
            JoinExtCtx::ForClauseC {
                fn_ptr: u64_p(fn_ptr),
                arg: u64_pm(arg),
            },
            &[u64_pm(root), u64_pm(base)],
            &mut ov,
        )?;
        Ok(ov[0] != 0)
    })
}

/// # Safety
/// `null_safe` is null or a valid writable `*mut bool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_join_key_op(
    ri: *const c_void,
    null_safe: *mut bool,
) -> *const c_void {
    pg_call_ret(ptr::null(), || {
        let mut ov = [0u64; 2];
        run_join(6, &[u64_p(ri), u64::from(!null_safe.is_null())], &mut ov)?;
        if !null_safe.is_null() {
            // SAFETY: caller guarantees `null_safe` is writable.
            unsafe { *null_safe = ov[1] != 0 };
        }
        Ok(pc_u64(ov[0]))
    })
}

/// # Safety
/// `limited` must be a valid writable `*mut bool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dim_rel_readable_lim(
    root: *mut c_void,
    rel: *mut c_void,
    limited: *mut bool,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: caller guarantees `limited` is valid.
        let lim_in = unsafe { *limited };
        let mut ov = [0u64; 2];
        run_join(7, &[u64_pm(root), u64_pm(rel), u64::from(lim_in)], &mut ov)?;
        // SAFETY: caller guarantees `limited` is writable.
        unsafe { *limited = ov[1] != 0 };
        Ok(ov[0] != 0)
    })
}

/// # Safety
/// `span_out` and `sparse_out` are null or valid writable pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_dim_dense_bytes(
    root: *mut c_void,
    rel: *const c_void,
    mode: u32,
    nkeys: c_int,
    dvar: *const c_void,
    ftype: u32,
    budget: u64,
    span_out: *mut f64,
    sparse_out: *mut bool,
) -> f64 {
    pg_call_ret(0.0, || {
        let mut ov = [0u64; 3];
        run_join(
            8,
            &[
                u64_pm(root),
                u64_p(rel),
                u64::from(mode),
                nkeys as u64,
                u64_p(dvar),
                u64::from(ftype),
                budget,
            ],
            &mut ov,
        )?;
        if !span_out.is_null() {
            // SAFETY: caller guarantees writable pointer.
            unsafe { *span_out = f64::from_bits(ov[1]) };
        }
        if !sparse_out.is_null() {
            // SAFETY: caller guarantees writable pointer.
            unsafe { *sparse_out = ov[2] != 0 };
        }
        Ok(f64::from_bits(ov[0]))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_key_prune_one(
    p: *mut c_void,
    fvar: *const c_void,
    dim_rel: *mut c_void,
    dvar: *const c_void,
) {
    pg_call(|| join_key_prune_one(u64_pm(p), u64_p(fvar), u64_pm(dim_rel), u64_p(dvar)));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_charge_and_lift(
    fact: *const c_void,
    out_rel: *mut c_void,
    guess: f64,
    skew: f64,
    input_rows: f64,
    charge: *mut f64,
) -> f64 {
    pg_call_ret(input_rows, || {
        join_charge_and_lift(
            u64_p(fact),
            u64_pm(out_rel),
            guess,
            skew,
            input_rows,
            charge,
        )
    })
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_agg_join_add_result(
    p: *mut c_void,
    topk: u32,
    extra: *mut c_void,
    group_exprs: *mut c_void,
    children: *mut c_void,
    startup: f64,
    total: f64,
    input_rows: f64,
) {
    pg_call(|| {
        join_add_result(
            u64_pm(p),
            topk,
            u64_pm(extra),
            u64_pm(group_exprs),
            u64_pm(children),
            startup,
            total,
            input_rows,
        )
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_rels_have_index(root: *mut c_void, relids: *mut c_void) -> bool {
    pg_call_ret(false, || {
        Ok(call_join(23, &[u64_pm(root), u64_pm(relids)])? != 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_query_touches_sift(root: *mut c_void) -> bool {
    pg_call_ret(false, || {
        let ep = pg_cost_gucs()?.planner_epoch;
        let r = u64_pm(root);
        if ep != 0 {
            let hit = TOUCH_MEMO.with(|m| {
                let b = m.borrow();
                b.0.iter()
                    .find(|e| e.epoch == ep && e.root == r)
                    .map(|e| e.val)
            });
            if let Some(v) = hit {
                return Ok(v);
            }
        }
        let v = call_join(24, &[r])? != 0;
        if ep != 0 {
            TOUCH_MEMO.with(|m| {
                let mut b = m.borrow_mut();
                let idx = b.1;
                b.0[idx] = TouchMemo {
                    epoch: ep,
                    root: r,
                    val: v,
                };
                b.1 = (idx + 1) & 7;
            });
        }
        Ok(v)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_test_try_fact_calls(reset: bool) -> i64 {
    test_try_fact_calls(reset)
}

pub(crate) fn note_try_fact() {
    note_try_fact_call();
}

fn run_joinrel_entry(
    op: u32,
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: c_int,
    extra: *mut c_void,
) {
    pg_call(|| {
        let jtc = jpg(18, jointype as u64, 0, 7)?;
        let mut ov = [0u64; 1];
        run_join(
            op,
            &[
                u64_pm(root),
                u64_pm(joinrel),
                u64_pm(outerrel),
                u64_pm(innerrel),
                jtc,
                u64_pm(extra),
            ],
            &mut ov,
        )
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_materialize_inner(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: c_int,
    extra: *mut c_void,
) {
    run_joinrel_entry(110, root, joinrel, outerrel, innerrel, jointype, extra);
}

/// # Safety
/// `jointype` and `restrictlist` must be valid writable pointers when returning `true`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_join_path_info(
    cp: *const c_void,
    jointype: *mut c_int,
    restrictlist: *mut *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        let info = jpg4(153, u64_p(cp), 0, 0, &[])?;
        if (info[0] & 4) == 0 || list_len(info[2])? < 7 || info[1] == 0 {
            return Ok(false);
        }
        let jt = jpg(14, list_nth(info[2], 5)?, 0, 3)? as i64 as c_int;
        let rl = list_nth(info[2], 6)?;
        // SAFETY: caller guarantees writable out pointers.
        unsafe {
            *jointype = jt;
            *restrictlist = p_u64(rl);
        }
        Ok(true)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_paths(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: c_int,
    extra: *mut c_void,
) {
    run_joinrel_entry(111, root, joinrel, outerrel, innerrel, jointype, extra);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_placeholder_is_expr(r: *mut c_void, v: *mut c_void) -> bool {
    pg_call_ret(false, || Ok(call_join(61, &[u64_pm(r), u64_pm(v)])? != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_is_sip_path(p: *const c_void) -> bool {
    pg_call_ret(false, || {
        let a = u64_p(p);
        Ok(a != 0
            && (jpg4(504, a, 0, 3, &[])?[0] & 0xff) == 13
            && (jpg4(153, a, 0, 0, &[])?[0] & 8) != 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_has_custom_path(p: *const c_void) -> bool {
    pg_call_ret(false, || Ok(call_join(64, &[u64_p(p), 0])? != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_path_raises(
    r: *mut c_void,
    p: *const c_void,
    jq: *const c_void,
) -> bool {
    pg_call_ret(false, || {
        Ok(call_join(65, &[u64_pm(r), u64_p(p), u64_p(jq)])? != 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_need_block(r: *mut c_void) -> bool {
    pg_call_ret(false, || Ok(call_join(67, &[u64_pm(r)])? != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_whole_input_block(
    r: *mut c_void,
    p: *const c_void,
    nb: bool,
) -> bool {
    pg_call_ret(false, || {
        Ok(call_join(68, &[u64_pm(r), u64_p(p), u64::from(nb)])? != 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_subquery_blocking(r: *mut c_void, p: *const c_void) -> bool {
    pg_call_ret(false, || Ok(call_join(69, &[u64_pm(r), u64_p(p)])? != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_pair_expr(p: *mut c_void, e: *mut c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(ext_b::pair_expr(u64_pm(p), u64_pm(e))?))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_whole_input(p: *mut c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || Ok(p_u64(jpg(21, u64_pm(p), 0, 0)?)))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_own_paths(r: *mut c_void, o: *mut c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(call_join(130, &[u64_pm(r), u64_pm(o)])?))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_first_quals(root: *mut c_void, fact: *const c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(join_first_quals(u64_pm(root), u64_p(fact))?))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_spec_ext(p: *mut c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        let root = jpg4(89, u64_pm(p), 0, 0, &[])?[0];
        Ok(p_u64(call_join(81, &[u64_pm(p), root])?))
    })
}

/// # Safety
/// `guards` and `any_row_guards` must be valid writable pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_join_dim_guards(
    root: *mut c_void,
    out_rel: *mut c_void,
    dim_rels: *mut c_void,
    dims: *const c_void,
    nd: c_int,
    nmain: c_int,
    guards: *mut u32,
    any_row_guards: *mut u32,
) -> bool {
    pg_call_ret(false, || {
        let mut ov = [0u64; 3];
        run_join(
            127,
            &[
                u64_pm(root),
                u64_pm(out_rel),
                u64_pm(dim_rels),
                u64_p(dims),
                nd as u64,
                nmain as u64,
            ],
            &mut ov,
        )?;
        // SAFETY: caller guarantees writable out pointers.
        unsafe {
            *guards = ov[1] as u32;
            *any_row_guards = ov[2] as u32;
        }
        Ok(ov[0] != 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_scan_path(p: *const c_void) -> bool {
    pg_call_ret(false, || {
        Ok(((jpg4(504, u64_p(p), 0, 3, &[])?[0] >> 8) & 1) != 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_cut_rels(r: *mut c_void, o: *mut c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(join_cut_rels(u64_pm(r), u64_pm(o))?))
    })
}

/// # Safety
/// `none_rels` and `cut_equi_only` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_join_fact_empty_reads(
    root: *mut c_void,
    out_rel: *mut c_void,
    cut: *mut c_void,
    fact: *const c_void,
    sh: *const c_void,
    none_rels: *mut *mut c_void,
    cut_equi_only: *mut bool,
) -> u32 {
    pg_call_ret(4, || {
        let mut ov = [0u64; 3];
        run_join(
            101,
            &[
                u64_pm(root),
                u64_pm(out_rel),
                u64_pm(cut),
                u64_p(fact),
                u64_p(sh),
            ],
            &mut ov,
        )?;
        // SAFETY: caller guarantees writable pointers.
        unsafe {
            *none_rels = p_u64(ov[1]);
            *cut_equi_only = ov[2] != 0;
        }
        Ok(ov[0] as u32)
    })
}
