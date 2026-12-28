use super::{HOST, JoinExtCtx, PgJoinHost};
use crate::shm::agg_join::ext::pairs;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{EquivalenceClass, OpExpr, Path, RestrictInfo};
use sift_col_api::agg_join::common;
use sift_col_api::agg_join::dim_guard_tree;
use sift_col_api::agg_join::empty_reads;
use sift_col_api::agg_join::host::JoinHost;
use sift_col_api::agg_join::join_path;
use sift_col_api::agg_join::period;
use sift_col_api::agg_join::raise_order;
use sift_col_api::agg_join::raise_order_cut;
use sift_col_api::agg_join::rels::{note_try_fact_call, test_try_fact_calls};
use sift_col_api::agg_join::seed;
use sift_col_api::agg_join::td_order;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi;
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::{
    OID_DATE, OID_TIMESTAMP, SIFT_AGG_ARM_SINGLE, list_append, list_len, list_make_ptrs, list_nth,
    p_u64, pc_u64, pg_call, pg_call_ret, pg_cost_gucs, pg_var_info, u64_p, u64_pm,
};
#[derive(Copy, Clone, Default)]
struct TouchMemo {
    epoch: u64,
    root: *mut u8,
    val: bool,
}
sift_pg_base::pg_backend_local! {
    static TOUCH_MEMO: RefCell<([TouchMemo; 8], usize)> =
        const { RefCell::new(([TouchMemo { epoch: 0, root: ptr::null_mut(), val: false }; 8], 0)) };
}
#[inline]
pub const fn date_ts_pair(a: u32, b: u32) -> bool {
    (a == OID_DATE && b == OID_TIMESTAMP) || (a == OID_TIMESTAMP && b == OID_DATE)
}
pub fn join_key_types_agree(f: u32, d: u32, coll: u32) -> Result<bool, SiftError> {
    common::key_types_agree(
        &HOST,
        u64::from(f) as u32,
        u64::from(d) as u32,
        u64::from(coll) as u32,
    )
}
pub fn join_ec_equates(ec: u64) -> Result<bool, SiftError> {
    common::ec_equates(&HOST, ec)
}
pub fn join_std_ec_ops(ec: u64) -> Result<bool, SiftError> {
    common::std_ec_ops(&HOST, ec)
}
pub fn join_key_op(ri: u64) -> Result<(u64, bool), SiftError> {
    common::join_key_op(&HOST, ri, true)
}
pub fn join_dim_rel_readable(root: u64, rel: u64) -> Result<bool, SiftError> {
    let ov = {
        let mut l = false;
        let ok = common::dim_rel_readable_lim(&HOST, root, rel, &mut l)?;
        [u64::from(ok), u64::from(l)]
    };
    Ok(ov[0] != 0)
}
pub fn join_dim_rel_ok(root: u64, rel: u64, nd: i32) -> Result<bool, SiftError> {
    common::dim_rel_ok(&HOST, root, rel, nd)
}
pub fn join_dim_rel_passes(
    root: u64,
    rel: u64,
    nd: i32,
    mode: u32,
    on_pairs: bool,
) -> Result<bool, SiftError> {
    common::dim_rel_passes(&HOST, root, rel, nd, u64::from(mode) as u32, on_pairs)
}
pub fn join_charge_and_lift(
    fact: u64,
    out_rel: u64,
    guess: f64,
    skew: f64,
    input_rows: f64,
    charge: *mut f64,
) -> Result<f64, SiftError> {
    common::charge_and_lift(
        &HOST,
        fact,
        out_rel,
        guess,
        skew,
        input_rows,
        u64_p(charge.cast::<c_void>()),
    )
}
pub fn join_key_prune_one(p: u64, fvar: u64, dim_rel: u64, dvar: u64) -> Result<(), SiftError> {
    let p0 = join_host::structs::tail::aggregate_plan((p as usize as *mut u8).cast())?;
    let p1 = join_host::structs::tail::element_plan((p as usize as *mut u8).cast());
    let p2 = join_host::structs::tail::aggregate_ops((p as usize as *mut u8).cast())?;
    let p3 = join_host::structs::tail::aggregate_flags((p as usize as *mut u8).cast())?;
    let res = join_host::complex::tail::base_lead_att(
        (p0[0] as usize as *mut u8).cast(),
        (p0[1] as usize as *mut u8).cast(),
        (fvar as usize as *mut u8).cast(),
        (dim_rel as usize as *mut u8).cast(),
        p2[2],
        p3[0] & 1,
        (p2[3] as usize as *mut u8).cast(),
        (dvar as usize as *mut u8).cast(),
    )?;
    let share = f64::from_bits(res.0);
    let keys = f64::from_bits(res.1);
    let cur_share = unsafe { (&*p1.spec.cast::<agg_abi::CSiftAggSpec>()).key_share };
    if share < cur_share {
        join_host::ext::tail::set_plan_key_share(
            (p as usize as *mut u8).cast(),
            share.to_bits(),
            keys as i32 as i64 as u64,
        )?;
    }
    Ok(())
}
#[derive(Debug)]
pub struct JoinAddResultArgs {
    pub p: u64,
    pub topk: u32,
    pub extra: u64,
    pub group_exprs: u64,
    pub children: u64,
    pub startup: f64,
    pub total: f64,
    pub input_rows: f64,
}
pub fn join_add_result(
    JoinAddResultArgs {
        p,
        topk,
        extra,
        group_exprs,
        children,
        startup,
        total,
        input_rows,
    }: JoinAddResultArgs,
) -> Result<(), SiftError> {
    if topk > 0 {
        join_host::ext::tail::plan_rows_scan_price(
            (p as usize as *mut u8).cast(),
            u64::from(topk),
            input_rows.to_bits(),
            (children as usize as *mut u8).cast(),
            startup.to_bits(),
            total.to_bits(),
        )?;
    } else {
        join_host::ext::tail::add_join_path(
            (p as usize as *mut u8).cast(),
            (group_exprs as usize as *mut u8).cast(),
            (extra as usize as *mut u8).cast(),
            (children as usize as *mut u8).cast(),
            startup.to_bits(),
            total.to_bits(),
            input_rows.to_bits(),
        )?;
    }
    Ok(())
}
pub fn child_resno(tlist: u64, v: u64) -> Result<i32, SiftError> {
    let (varno, varattno, _, _, _, _, _) = pg_var_info((v as usize as *mut u8).cast())?;
    Ok(sift_col_api::agg_join::rels::child_resno(
        &HOST,
        tlist,
        u64::from(varno) as u32,
        (i64::from(varattno) as u64) as i32,
    )? as u64 as i32)
}
pub fn target_has(target: u64, v: u64) -> Result<bool, SiftError> {
    let exprs = join_host::pathtarget_exprs((target as usize as *mut u8).cast())?;
    let (varno, varattno, _, _, _, _, _) = pg_var_info((v as usize as *mut u8).cast())?;
    sift_col_api::agg_join::rels::target_has(
        &HOST,
        exprs,
        u64::from(varno) as u32,
        (i64::from(varattno) as u64) as i32,
    )
}
pub fn batch_path_rows(path: u64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(
        (sift_col_api::agg_join::rels::batch_path_rows(&HOST, path)?).to_bits(),
    ))
}
pub fn join_collect_lateral(root: u64, base: u64, topk: bool) -> Result<(u64, u64), SiftError> {
    sift_col_api::agg_join::rels::collect_lateral(&HOST, root, base, topk)
}
pub fn join_fact_empty_reads(
    root: u64,
    out_rel: u64,
    cut: u64,
    fact: u64,
    sh: u64,
) -> Result<(u32, u64, bool), SiftError> {
    let ov = {
        let (r, nr, eq) = raise_order::fact_empty_reads(&HOST, root, out_rel, cut, fact, sh)?;
        [r as u64, nr, u64::from(eq)]
    };
    Ok((ov[0] as u32, ov[1], ov[2] != 0))
}
pub fn join_fact_needs_elem(root: u64, lns: u64, f: i32) -> Result<bool, SiftError> {
    sift_col_api::agg_join::rels::fact_needs_elem(&HOST, root, lns, (f as u32 as u64) as u32)
}
pub fn join_for_clauses_rs(
    root: u64,
    base: u64,
    fn_ptr: fn(u64, *mut sift_abi::PgNode) -> Result<bool, SiftError>,
    arg: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    common::join_for_clauses(
        &PgJoinHost {
            ctx: JoinExtCtx::ForClauseRs { fn_ptr, arg },
        },
        root,
        base,
    )
}
pub fn join_place_period(sh: u64, ri: u64) -> Result<bool, SiftError> {
    period::place_period(&HOST, sh, ri)
}
pub fn join_place_bound(root: u64, sh: u64, ri: u64) -> Result<bool, SiftError> {
    period::place_bound(&HOST, root, sh, ri)
}
pub fn join_make_periods_rs(
    root: u64,
    sh: u64,
    place: fn(u64, u64, u64) -> Result<bool, SiftError>,
    seen: u64,
) -> Result<bool, SiftError> {
    period::make_periods(
        &PgJoinHost {
            ctx: JoinExtCtx::PeriodPlaceRs { fn_ptr: place },
        },
        root,
        sh,
        seen,
    )
}
pub fn join_placeholder_in_quals(root: u64, base: u64) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::join_placeholder_in_quals(&HOST, root, base)
}
pub fn join_seed_resid(p: u64, sh: u64) -> Result<bool, SiftError> {
    let root = join_host::structs::tail::aggregate_plan((p as usize as *mut u8).cast())?[0];
    sift_col_api::agg_join::pairs::seed_resid(&HOST, p, root, sh)
}
pub fn join_seed_dims(p: u64, sh: u64, extra: u64, allow_tests: bool) -> Result<bool, SiftError> {
    let root = join_host::structs::tail::aggregate_plan((p as usize as *mut u8).cast())?[0];
    seed::seed_dims(&HOST, p, root, sh, extra, allow_tests)
}
pub fn join_prep_test_dim(
    root: u64,
    upper: u64,
    out_rel: u64,
    sh: u64,
) -> Result<(bool, bool), SiftError> {
    td_order::prep_test_dim(&HOST, root, upper, out_rel, sh)
}
pub(crate) fn join_test_dims_reordered(_p: *mut u8, sh: *mut u8) -> Result<bool, SiftError> {
    let td_bad = unsafe { (&*sh.cast::<CSiftAggJoinShape>()).td_bad };
    if td_bad {
        let msg = b"EXISTS test dimension error-order proof failed\0";
        join_host::ext::tail::arm_refused_cat(
            SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut().cast(),
            msg.as_ptr().cast_mut().cast(),
        )?;
    }
    Ok(td_bad)
}
pub fn join_cut_rels(root: u64, out_rel: u64) -> Result<u64, SiftError> {
    let set = raise_order_cut::join_cut_rels(&HOST, root, out_rel)?;
    HOST.bms_build(&set)
}
pub fn join_raise_order_ok(p: u64, sh: u64, cut: u64) -> Result<bool, SiftError> {
    let p0 = join_host::structs::tail::aggregate_plan((p as usize as *mut u8).cast())?;
    raise_order::raise_order_ok(&HOST, p, p0[0], p0[2], sh, cut)
}
pub fn join_rows_quiet(p: u64, sh: u64) -> Result<bool, SiftError> {
    let root = join_host::structs::tail::aggregate_plan((p as usize as *mut u8).cast())?[0];
    raise_order::rows_quiet(&HOST, p, root, sh)
}
fn par_paths(o: *mut u8) -> Result<u64, SiftError> {
    let gucs = pg_cost_gucs()?;
    if ((join_host::structs::relation(o.cast())?[0] >> 19) & 1) != 0
        && gucs.max_parallel_workers_per_gather > 0
    {
        Ok(join_host::structs::relation_paths(o.cast())?[1])
    } else {
        Ok(0)
    }
}
struct EmptyReadsCallArgs {
    root: *mut u8,
    paths: u64,
    partial: u64,
    fact: u32,
    elem_rels: u64,
    for_probe: bool,
    key_raises: bool,
    want_none: bool,
}
fn empty_reads_call(
    EmptyReadsCallArgs {
        root,
        paths,
        partial,
        fact,
        elem_rels,
        for_probe,
        key_raises,
        want_none,
    }: EmptyReadsCallArgs,
) -> Result<(u32, u64), SiftError> {
    let fl = u64::from(for_probe) | (u64::from(key_raises) << 1) | (u64::from(want_none) << 2);
    let ov = {
        let (r, nr, pr) = empty_reads::empty_reads_of(
            &HOST,
            u64_pm(root),
            paths,
            partial,
            u64::from(fact) as u32,
            elem_rels,
            (fl & 1) != 0,
            ((fl >> 1) & 1) != 0,
            ((fl >> 2) & 1) != 0,
            ((fl >> 3) & 1) != 0,
        )?;
        [r as u64, nr, pr]
    };
    Ok((ov[0] as u32, ov[1]))
}
pub(crate) fn join_empty_reads_dims(
    root: *mut u8,
    o: u64,
    fact: u32,
    elem_rels: u64,
) -> Result<(u32, u64), SiftError> {
    let own = empty_reads::own_paths(&HOST, u64_pm(root), o)?;
    let par = par_paths(o as usize as *mut u8)?;
    empty_reads_call(EmptyReadsCallArgs {
        root,
        paths: own,
        partial: par,
        fact,
        elem_rels,
        for_probe: false,
        key_raises: false,
        want_none: true,
    })
}
pub(crate) fn join_empty_reads_paths_dims(
    root: *mut u8,
    ps: u64,
    par: u64,
    fact: u32,
    elem_rels: u64,
) -> Result<(u32, u64), SiftError> {
    let par_l = if par != 0 {
        list_make_ptrs(&[par])?
    } else {
        ptr::null_mut::<c_void>().cast()
    };
    empty_reads_call(EmptyReadsCallArgs {
        root,
        paths: ps,
        partial: u64_pm(par_l),
        fact,
        elem_rels,
        for_probe: false,
        key_raises: false,
        want_none: true,
    })
}
pub(crate) fn join_probe_empty_reads(
    root: *mut u8,
    o: u64,
    fact: u32,
    elem_rels: u64,
    key_raises: bool,
) -> Result<u32, SiftError> {
    let own = empty_reads::own_paths(&HOST, u64_pm(root), o)?;
    let par = par_paths(o as usize as *mut u8)?;
    Ok(empty_reads_call(EmptyReadsCallArgs {
        root,
        paths: own,
        partial: par,
        fact,
        elem_rels,
        for_probe: true,
        key_raises,
        want_none: false,
    })?
    .0)
}
pub(crate) fn join_first_quals(root: *mut u8, fact: *mut u8) -> Result<u64, SiftError> {
    let bri = join_host::structs::relation(fact.cast())?[2] as usize as *mut u8;
    let ord = join_host::ext::quals_in_order(root.cast(), bri.cast())? as usize as *mut u8;
    let n = list_len(ord.cast())?;
    let mut quals = 0u64;
    for i in 0..n {
        let ri = list_nth(ord.cast(), i)?.cast::<c_void>();
        quals = list_append(quals, join_host::structs::restriction(ri.cast(), 0)?[0])?;
    }
    join_host::fix_ops((quals as usize as *mut u8).cast())?;
    Ok(quals)
}
pub extern "C" fn sift_agg_key_types_agree(f: u32, d: u32, c: u32) -> bool {
    pg_call_ret(false, || join_key_types_agree(f, d, c))
}
pub extern "C" fn sift_agg_key_type_ok(t: u32) -> bool {
    pg_call_ret(false, || common::key_type_ok(&HOST, u64::from(t) as u32))
}
pub extern "C" fn sift_agg_ec_equates(ec: *const EquivalenceClass) -> bool {
    let ec: *const u8 = ec.cast();
    pg_call_ret(false, || join_ec_equates(u64_p(ec)))
}
pub extern "C" fn sift_agg_std_ec_ops(ec: *const EquivalenceClass) -> bool {
    let ec: *const u8 = ec.cast();
    pg_call_ret(false, || join_std_ec_ops(u64_p(ec)))
}
pub extern "C" fn sift_agg_dim_rel_ok(
    r: *mut c_void,
    rel: *mut sift_abi::HostRel,
    nd: c_int,
) -> bool {
    pg_call_ret(false, || join_dim_rel_ok(u64_pm(r), u64_pm(rel), nd))
}
pub extern "C" fn sift_agg_in_target(
    rel: *const sift_abi::HostRelOptInfo,
    v: *const sift_abi::handles::Var,
) -> bool {
    let rel: *const u8 = rel.cast();
    let v: *const u8 = v.cast();
    pg_call_ret(false, || common::in_target(&HOST, u64_p(rel), u64_p(v)))
}
pub unsafe extern "C" fn sift_agg_join_for_clauses(
    root: *mut c_void,
    base: *mut c_void,
    fn_ptr: *const c_void,
    arg: *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        common::join_for_clauses(
            &PgJoinHost {
                ctx: JoinExtCtx::ForClauseC {
                    fn_ptr: u64_p(fn_ptr),
                    arg: u64_pm(arg),
                },
            },
            u64_pm(root),
            u64_pm(base),
        )
    })
}
pub unsafe extern "C" fn sift_agg_join_key_op(
    ri: *const RestrictInfo,
    null_safe: *mut bool,
) -> *const OpExpr {
    let ri: *const u8 = ri.cast();
    pg_call_ret(ptr::null(), || {
        let ov = {
            let (op, ns) =
                common::join_key_op(&HOST, u64_p(ri), (u64::from(!null_safe.is_null())) != 0)?;
            [op, u64::from(ns)]
        };
        if !null_safe.is_null() {
            unsafe { *null_safe = ov[1] != 0 };
        }
        Ok(pc_u64(ov[0]))
    })
}
pub unsafe extern "C" fn sift_agg_dim_rel_readable_lim(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    limited: *mut bool,
) -> bool {
    unsafe {
        pg_call_ret(false, || {
            let lim_in = *limited;
            let ov = {
                let mut l = lim_in;
                let ok = common::dim_rel_readable_lim(&HOST, u64_pm(root), u64_pm(rel), &mut l)?;
                [u64::from(ok), u64::from(l)]
            };
            *limited = ov[1] != 0;
            Ok(ov[0] != 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_dim_dense_bytes(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRel,
    mode: u32,
    nkeys: c_int,
    dvar: *const sift_abi::handles::Var,
    ftype: u32,
    budget: u64,
    span_out: *mut f64,
    sparse_out: *mut bool,
) -> f64 {
    let rel: *const u8 = rel.cast();
    let dvar: *const u8 = dvar.cast();
    unsafe {
        pg_call_ret(0.0, || {
            let ov = {
                let (b, sp, sr) = common::dim_dense_bytes(
                    &HOST,
                    u64_pm(root),
                    u64_p(rel),
                    u64::from(mode) as u32,
                    nkeys,
                    u64_p(dvar),
                    u64::from(ftype) as u32,
                    budget,
                )?;
                [b.to_bits(), sp.to_bits(), u64::from(sr)]
            };
            if !span_out.is_null() {
                *span_out = f64::from_bits(ov[1]);
            }
            if !sparse_out.is_null() {
                *sparse_out = ov[2] != 0;
            }
            Ok(f64::from_bits(ov[0]))
        })
    }
}
pub extern "C" fn sift_agg_join_key_prune_one(
    p: *mut c_void,
    fvar: *const sift_abi::handles::Var,
    dim_rel: *mut sift_abi::HostRelOptInfo,
    dvar: *const sift_abi::handles::Var,
) {
    let fvar: *const u8 = fvar.cast();
    let dim_rel: *mut u8 = dim_rel.cast();
    let dvar: *const u8 = dvar.cast();
    pg_call(|| join_key_prune_one(u64_pm(p), u64_p(fvar), u64_pm(dim_rel), u64_p(dvar)));
}
pub extern "C" fn sift_agg_join_charge_and_lift(
    fact: *const sift_abi::HostRelOptInfo,
    out_rel: *mut c_void,
    guess: f64,
    skew: f64,
    input_rows: f64,
    charge: *mut f64,
) -> f64 {
    let fact: *const u8 = fact.cast();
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
pub extern "C" fn sift_agg_join_add_result(
    p: *mut c_void,
    topk: u32,
    extra: *mut c_void,
    group_exprs: *mut sift_abi::PgList,
    children: *mut sift_abi::PgList,
    startup: f64,
    total: f64,
    input_rows: f64,
) {
    let group_exprs: *mut u8 = group_exprs.cast();
    let children: *mut u8 = children.cast();
    pg_call(|| {
        join_add_result(JoinAddResultArgs {
            p: u64_pm(p),
            topk,
            extra: u64_pm(extra),
            group_exprs: u64_pm(group_exprs),
            children: u64_pm(children),
            startup,
            total,
            input_rows,
        })
    });
}
pub fn join_rels_have_index(root: *mut u8, relids: *mut u8) -> Result<bool, SiftError> {
    sift_col_api::agg_join::rels::rels_have_index(&HOST, u64_pm(root), u64_pm(relids))
}
pub extern "C" fn sift_agg_rels_have_index(
    root: *mut sift_abi::HostPlannerInfo,
    relids: *mut sift_abi::PgBitmapset,
) -> bool {
    pg_call_ret(false, || {
        sift_col_api::agg_join::rels::rels_have_index(&HOST, u64_pm(root), u64_pm(relids))
    })
}
pub extern "C" fn sift_query_touches_sift(root: *mut sift_abi::HostPlannerInfo) -> bool {
    pg_call_ret(false, || {
        let ep = pg_cost_gucs()?.planner_epoch;
        let r = root.cast::<c_void>();
        if ep != 0 {
            let hit = TOUCH_MEMO.with(|m| {
                let b = m.borrow();
                b.0.iter()
                    .find(|e| e.epoch == ep && e.root == r.cast())
                    .map(|e| e.val)
            });
            if let Some(v) = hit {
                return Ok(v);
            }
        }
        let v = sift_col_api::agg_join::rels::query_touches_sift(&HOST, u64_pm(r))?;
        if ep != 0 {
            TOUCH_MEMO.with(|m| {
                let mut b = m.borrow_mut();
                let idx = b.1;
                b.0[idx] = TouchMemo {
                    epoch: ep,
                    root: r.cast(),
                    val: v,
                };
                b.1 = (idx + 1) & 7;
            });
        }
        Ok(v)
    })
}
pub extern "C" fn sift_agg_join_test_try_fact_calls(reset: bool) -> i64 {
    test_try_fact_calls(reset)
}
pub fn note_try_fact() {
    note_try_fact_call();
}
fn plan_join(
    plan: fn(&PgJoinHost, u64, u64, u64, u64, i32, u64) -> Result<(), SiftError>,
    root: *mut sift_abi::HostPlannerInfo,
    [joined, outer, inner]: [*mut u8; 3],
    jointype: c_int,
    extra: *mut u8,
) {
    pg_call(|| {
        let kind = join_host::join_type(jointype as u64)? as i32;
        plan(
            &HOST,
            u64_pm(root),
            u64_pm(joined),
            u64_pm(outer),
            u64_pm(inner),
            kind,
            u64_pm(extra),
        )
    });
}
pub fn sift_agg_materialize_inner(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: c_int,
    extra: *mut sift_abi::handles::JoinPathExtraData,
) {
    let joinrel: *mut u8 = joinrel.cast();
    let extra: *mut u8 = extra.cast();
    let relations = [joinrel, outerrel.cast(), innerrel.cast()];
    plan_join(
        join_path::materialize_inner,
        root,
        relations,
        jointype,
        extra,
    );
}
pub unsafe extern "C" fn sift_agg_join_path_info(
    cp: *const c_void,
    jointype: *mut c_int,
    restrictlist: *mut *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        let info = join_host::ext::tail::custom_path(cp.cast_mut().cast())?;
        if (info[0] & 4) == 0
            || list_len(info[2] as usize as *mut sift_abi::PgList)? < 7
            || info[1] == 0
        {
            return Ok(false);
        }
        let jt = join_host::integer_value(
            list_nth(info[2] as usize as *mut sift_abi::PgList, 5)?.cast(),
        )? as i64 as c_int;
        let rl = list_nth(info[2] as usize as *mut sift_abi::PgList, 6)?.cast::<c_void>();
        unsafe {
            *jointype = jt;
            *restrictlist = rl;
        }
        Ok(true)
    })
}
pub fn sift_agg_join_paths(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: c_int,
    extra: *mut sift_abi::handles::JoinPathExtraData,
) {
    let joinrel: *mut u8 = joinrel.cast();
    let extra: *mut u8 = extra.cast();
    let relations = [joinrel, outerrel.cast(), innerrel.cast()];
    plan_join(join_path::join_paths, root, relations, jointype, extra);
}
pub extern "C" fn sift_agg_placeholder_is_expr(r: *mut c_void, v: *mut c_void) -> bool {
    pg_call_ret(false, || {
        sift_col_api::agg_join::pairs::placeholder_is_expr(&HOST, u64_pm(r), u64_pm(v))
    })
}
pub extern "C" fn sift_agg_join_is_sip_path(p: *const sift_abi::handles::Path) -> bool {
    let p: *const u8 = p.cast();
    pg_call_ret(false, || {
        let a = p.cast_mut();
        Ok(!a.is_null()
            && (join_host::complex::tail::path_info(a.cast())?[0] & 0xff) == 13
            && (join_host::ext::tail::custom_path(a.cast())?[0] & 8) != 0)
    })
}
pub extern "C" fn sift_agg_join_has_custom_path(p: *const sift_abi::handles::Path) -> bool {
    let p: *const u8 = p.cast();
    pg_call_ret(false, || {
        sift_col_api::agg_join::pairs::has_custom_path(&HOST, u64_p(p), false)
    })
}
pub extern "C" fn sift_agg_join_path_raises(
    r: *mut c_void,
    p: *const sift_abi::handles::Path,
    jq: *const c_void,
) -> bool {
    let p: *const u8 = p.cast();
    pg_call_ret(false, || {
        sift_col_api::agg_join::pairs::path_raises(&HOST, u64_pm(r), u64_p(p), u64_p(jq))
    })
}
pub extern "C" fn sift_agg_join_need_block(r: *mut c_void) -> bool {
    pg_call_ret(false, || {
        sift_col_api::agg_join::pairs::need_block(&HOST, u64_pm(r))
    })
}
pub extern "C" fn sift_agg_join_whole_input_block(
    r: *mut c_void,
    p: *const sift_abi::handles::Path,
    nb: bool,
) -> bool {
    let p: *const u8 = p.cast();
    pg_call_ret(false, || {
        sift_col_api::agg_join::pairs::whole_input_block(&HOST, u64_pm(r), u64_p(p), nb)
    })
}
pub extern "C" fn sift_agg_join_subquery_blocking(
    r: *mut c_void,
    p: *const sift_abi::handles::Path,
) -> bool {
    let p: *const u8 = p.cast();
    pg_call_ret(false, || {
        sift_col_api::agg_join::pairs::subquery_blocking(&HOST, u64_pm(r), u64_p(p))
    })
}
pub extern "C" fn sift_agg_pair_expr(
    p: *mut c_void,
    e: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    let e: *mut u8 = e.cast();
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(pairs::pair_expr(p.cast(), e)?))
    })
}
pub extern "C" fn sift_agg_join_whole_input(p: *mut Path) -> *mut Path {
    let p: *mut u8 = p.cast();
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(join_host::subpath(p.cast(), 0)?[0]))
    })
}
pub extern "C" fn sift_agg_join_own_paths(r: *mut c_void, o: *mut c_void) -> *mut sift_abi::PgList {
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(empty_reads::own_paths(&HOST, u64_pm(r), u64_pm(o))?))
    })
}
pub extern "C" fn sift_agg_join_first_quals(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const sift_abi::HostRelOptInfo,
) -> *mut sift_abi::PgList {
    let fact: *const u8 = fact.cast();
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(join_first_quals(root.cast(), fact.cast_mut())?))
    })
}
pub extern "C" fn sift_agg_spec_ext(p: *mut c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        let root = join_host::structs::tail::aggregate_plan(p.cast())?[0];
        Ok(p_u64(seed::spec_ext(&HOST, u64_pm(p), root)?))
    })
}
pub unsafe extern "C" fn sift_agg_join_dim_guards(
    root: *mut sift_abi::HostPlannerInfo,
    out_rel: *mut c_void,
    dim_rels: *mut c_void,
    dims: *const c_void,
    nd: c_int,
    nmain: c_int,
    guards: *mut u32,
    any_row_guards: *mut u32,
) -> bool {
    pg_call_ret(false, || {
        let ov = {
            let (ok, g, ar) = dim_guard_tree::raw_dim_guards(
                &HOST,
                u64_pm(root),
                u64_pm(out_rel),
                u64_pm(dim_rels),
                u64_p(dims),
                (nd as u64) as usize,
                (nmain as u64) as usize,
            )?;
            [u64::from(ok), g as u64, ar as u64]
        };
        unsafe {
            *guards = ov[1] as u32;
            *any_row_guards = ov[2] as u32;
        }
        Ok(ov[0] != 0)
    })
}
pub extern "C" fn sift_agg_join_scan_path(p: *const sift_abi::handles::Path) -> bool {
    let p: *const u8 = p.cast();
    pg_call_ret(false, || {
        Ok(((join_host::complex::tail::path_info(p.cast_mut().cast())?[0] >> 8) & 1) != 0)
    })
}
pub extern "C" fn sift_agg_join_cut_rels(r: *mut c_void, o: *mut c_void) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        Ok(p_u64(join_cut_rels(u64_pm(r), u64_pm(o))?))
    })
}
