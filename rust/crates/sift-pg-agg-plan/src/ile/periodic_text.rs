use super::native;
use super::util::{rel_card_leaf_impl, rel_card_view_impl};
use crate::abi::consts::{ACCESS_SHARE_LOCK, BT_EQUAL_STRATEGY, RELKIND_INDEX};
use crate::hooks::{
    sift_rs_agg_search_key_first_cmp,
    sift_rs_periodic_span_ok, sift_rs_periodic_windows_ranges,
    sift_rs_text_recheck_page, sift_rs_text_union_pick,
};
use crate::ile::leaf;
use crate::ile::pg::{list_append, list_first, list_len, pg_alloc_in, pg_globals, u64_ptr};
use crate::ile_pg_entry;
use crate::plan::consts::{
    F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ, F_EXTRACT_TEXT_TIMESTAMP, F_EXTRACT_TEXT_TIMESTAMPTZ,
    SIFT_BIND_SCORE,
};
use sift_agg_exec::inset::{periodic_field_window, periodic_to_char_window};
use core::ffi::{c_int, c_void};
use sift_pg_base::cstr::cstr_bytes;
use core::sync::atomic;
use core::{mem, ptr};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::{NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_misc;
use sift_pg_agg_abi::core_periodic::{CSiftAggRange, CSiftAggRangeSet, PeriodicHostOps};
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::build::PgListBuf;
use sift_pg_base::pg::planning::{Planning, planning};
use sift_pg_sys::pg::{
    self as sys, BoolExpr, BoolExprType, Const, FuncExpr, IndexOptInfo, Node, NullTest, OpExpr, Param, ParamKind, PlannerInfo, RelOptInfo,
    RestrictInfo, Var,
};
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned, exprs, guard, planner};
use sift_pg_bm25::eval_abi::CSiftPageMatch;
use sift_pg_bm25::planner_maintenance::plan_match::match_clause;
use sift_pg_core::sys::crt::host_cb as native_ast;
const F_TO_CHAR_TIMESTAMPTZ_TEXT: u32 = 1770;
const F_TO_CHAR_TIMESTAMP_TEXT: u32 = 2049;
/* ---- 1. Periodic calendar ranges ---- */
unsafe extern "C-unwind" {
    fn timestamptz_to_time_t(t: sys::TimestampTz) -> sys::pg_time_t;
    fn time_t_to_timestamptz(t: sys::pg_time_t) -> sys::TimestampTz;
}

fn calendar_year(value: i64) -> Result<Option<i32>, SiftError> {
    let mut tm = mem::MaybeUninit::<sys::pg_tm>::uninit();
    let mut fraction = 0;
    let status = guard(|| unsafe {
        sys::timestamp2tm(value, ptr::null_mut(), tm.as_mut_ptr(), &mut fraction, ptr::null_mut(), ptr::null_mut())
    })?;
    Ok((status == 0).then(|| unsafe { (*tm.as_ptr()).tm_year }))
}

fn backward_transitions(min: i64, max: i64) -> Result<Option<Vec<i64>>, SiftError> {
    let (mut time, end) = guard(|| unsafe { (timestamptz_to_time_t(min), timestamptz_to_time_t(max)) })?;
    let mut cuts = Vec::new();
    while time <= end {
        let (mut before, mut after, mut boundary, mut was_dst, mut is_dst) = (0, 0, 0, 0, 0);
        let found = guard(|| unsafe {
            sys::pg_next_dst_boundary(
                &time, &mut before, &mut was_dst, &mut boundary, &mut after, &mut is_dst, sys::session_timezone,
            )
        })?;
        if found != 1 || boundary > end {
            break;
        }
        if after < before {
            if cuts.len() == 4096 {
                return Ok(None);
            }
            cuts.push(guard(|| unsafe { time_t_to_timestamptz(boundary) })?);
        }
        time = boundary;
    }
    Ok(Some(cuts))
}

struct PeriodicStep<'p> {
    function: PgRef<'p, FuncExpr>,
    format: PgRef<'p, Const>,
    ttype: u32,
    operand: sys::Datum,
    calls: *mut sift_abi::PgNode,
}

impl PeriodicStep<'_> {
    fn compare(&self, value: i64) -> Result<i32, SiftError> {
        let result = self.function.funcresulttype();
        let format = self.format.value().ok_or_else(|| SiftError::invariant("periodic format is non-null"))?;
        let (a, b) = if result == TEXTOID { (value as usize, format) } else { (format, value as usize) };
        let actual = guard(|| unsafe { sys::OidFunctionCall2Coll(self.function.funcid(), 0, a, b) })?;
        Ok(match result {
            TEXTOID => {
                let (left, right) = guard(|| unsafe {
                    (sys::text_to_cstring(actual as *const _), sys::text_to_cstring(self.operand as *const _))
                })?;
                unsafe { cstr_bytes(left).cmp(cstr_bytes(right)) as i32 }
            }
            NUMERICOID => {
                let cmp = guard(|| unsafe { sys::DirectFunctionCall2Coll(Some(sys::numeric_cmp), 0, actual, self.operand) })?;
                (cmp as i32).signum()
            }
            _ => {
                let (left, right) = (f64::from_bits(actual as u64), f64::from_bits(self.operand as u64));
                i32::from(left > right) - i32::from(left < right)
            }
        })
    }

    fn window(&self, win: c_int, value: i64, next: bool) -> Result<i64, SiftError> {
        let (unit, time, day, month) = match win {
            1 => (c"year", 0, 0, 12),
            2 => (c"month", 0, 0, 1),
            3 => (c"day", 0, 1, 0),
            4 => (c"hour", sift_abi::pg::USECS_PER_HOUR, 0, 0),
            5 => (c"minute", crate::abi::consts::USECS_PER_MINUTE, 0, 0),
            _ => return Err(SiftError::invariant("unknown periodic window")),
        };
        let (trunc, add): (sys::PGFunction, sys::PGFunction) = if self.ttype == TIMESTAMPOID {
            (Some(sys::timestamp_trunc), Some(sys::timestamp_pl_interval))
        } else {
            (Some(sys::timestamptz_trunc), Some(sys::timestamptz_pl_interval))
        };
        let interval = sys::Interval { time, day, month };
        let step = if next {
            guard(|| unsafe { sys::DirectFunctionCall2Coll(add, 0, value as usize, (&raw const interval) as usize) })? as i64
        } else {
            value
        };
        let start = guard(|| unsafe {
            let field = sys::cstring_to_text(unit.as_ptr());
            sys::DirectFunctionCall2Coll(trunc, 0, field as usize, step as usize)
        })? as i64;
        Ok(if next && start <= value { step } else { start })
    }
}

unsafe extern "C" fn per_step_cmp_cb(ctx: *mut c_void, x: i64, out: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = (*ctx.cast::<PeriodicStep<'_>>()).compare(x)?;
            Ok(())
        })
    }
}
unsafe fn per_win_step(
    s: &PeriodicStep<'_>,
    win: c_int,
    val: i64,
    next: bool,
    out: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = s.window(win, val, next)?;
            Ok(())
        })
    }
}
unsafe extern "C" fn per_wstart_cb(
    ctx: *mut c_void,
    win: c_int,
    x: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_agg_periodic_ranges` passes `&PeriodicStep` and writable `out`/`err`.
    unsafe { per_win_step(&*ctx.cast::<PeriodicStep<'_>>(), win, x, false, &mut *out, &mut *err) }
}
unsafe extern "C" fn per_wnext_cb(
    ctx: *mut c_void,
    win: c_int,
    ws: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_agg_periodic_ranges` passes `&PeriodicStep` and writable `out`/`err`.
    unsafe { per_win_step(&*ctx.cast::<PeriodicStep<'_>>(), win, ws, true, &mut *out, &mut *err) }
}
unsafe extern "C" fn per_reset_cb(ctx: *mut c_void) {
    let s = unsafe { &*ctx.cast::<PeriodicStep<'_>>() };
    let _ = leaf::reset_context(s.calls);
}
pub unsafe extern "C" fn sift_agg_periodic_ranges(
    keep: *mut sift_abi::HostMemCtx,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut SiftAggInputC,
    out: *mut CSiftAggRangeSet,
) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            let Some(op) = PgRef::<Node>::from_raw(clause.cast()).and_then(PgRef::cast::<OpExpr>) else {
                return Ok(false);
            };
            let args = op.args();
            let (Some(left), Some(right)) = (args.get(0), args.get(1)) else { return Ok(false) };
            let (function, other) = if let Some(f) = left.cast::<FuncExpr>() {
                (f, right)
            } else if let Some(f) = right.cast::<FuncExpr>() {
                (f, left)
            } else {
                return Ok(false);
            };
            let fields = function.args();
            if args.len() != 2 || fields.len() != 2 {
                return Ok(false);
            }
            let (column, ttype) = match function.funcid() {
                F_TO_CHAR_TIMESTAMP_TEXT => (0, TIMESTAMPOID),
                F_TO_CHAR_TIMESTAMPTZ_TEXT => (0, TIMESTAMPTZOID),
                F_EXTRACT_TEXT_TIMESTAMP | F_DATE_PART_TEXT_TIMESTAMP => (1, TIMESTAMPOID),
                F_EXTRACT_TEXT_TIMESTAMPTZ | F_DATE_PART_TEXT_TIMESTAMPTZ => (1, TIMESTAMPTZOID),
                _ => return Ok(false),
            };
            let Some(format) = fields.get(1 - column).and_then(PgRef::cast::<Const>) else { return Ok(false) };
            let Some(name) = exprs::text(format)? else { return Ok(false) };
            let (win, year4) = if column == 0 {
                let (win, year4) = periodic_to_char_window(name.as_bytes());
                if win < 0 { return Ok(false) }
                (win, year4)
            } else {
                let win = periodic_field_window(&name);
                if win == 0 { return Ok(false) }
                (win, false)
            };
            let Some(var) = fields.get(column).and_then(PgRef::cast::<Var>) else { return Ok(false) };
            if var.varno() as u32 != relid || var.varlevelsup() != 0 || var.vartype() != ttype {
                return Ok(false);
            }
            let res_t = function.funcresulttype();
            if res_t == TEXTOID && native_ast::byte_equal(op.inputcollid())? == 0 {
                return Ok(false);
            }
            let opf = leaf::default_family(res_t)?;
            if native_ast::strategy(op.opno(), opf as u32)? != BT_EQUAL_STRATEGY {
                return Ok(false);
            }
            let operand = if let Some(value) = other.cast::<Const>() {
                let Some(value) = value.value() else { return Ok(false) };
                value
            } else if other.cast::<Param>().is_some() {
                let pw = native::param_raw(other.as_ptr().cast(), params.cast(), ptr::null_mut())?;
                if pw[0] != 3 { return Ok(false) }
                pw[1] as usize
            } else {
                return Ok(false);
            };
            if exprs::type_of(Some(other))? != res_t {
                return Ok(false);
            }
            let slot = leaf::add_var(inp.cast(), var.as_ptr().cast())? as i64 as i32;
            if slot < 0 {
                return Ok(false);
            }
            let (is_table, indexoid, col_attno) = {
                let i = &*inp;
                (i.is_table, i.indexoid, i.col[slot as usize].attno)
            };
            if is_table {
                return Ok(false);
            }
            let view = rel_card_view_impl(indexoid, false)?;
            if view.is_null() {
                return Ok(false);
            }
            let leaf = rel_card_leaf_impl(indexoid, c_int::from(col_attno) - 1)?;
            if leaf < 0 {
                return Ok(false);
            }
            let cw = native::card_raw(view as *mut _, leaf as u64)?;
            if cw[0] == 0 {
                return Ok(false);
            }
            let (total_rows, null_rows, min_i64, max_i64) = (cw[1], cw[2], cw[3] as i64, cw[4] as i64);
            if total_rows <= null_rows || min_i64 > max_i64 || !sift_rs_periodic_span_ok(win, min_i64, max_i64) {
                return Ok(false);
            }
            if year4 && (!calendar_year(min_i64)?.is_some_and(|year| year >= 1001)
                || !calendar_year(max_i64)?.is_some_and(|year| year <= 9998))
            {
                return Ok(false);
            }
            let cuts = if ttype == TIMESTAMPTZOID {
                let Some(cuts) = backward_transitions(min_i64, max_i64)? else { return Ok(false) };
                cuts
            } else {
                Vec::new()
            };
            let ranges_ptr =
                pg_alloc_in(keep, (256 + 2) * mem::size_of::<CSiftAggRange>(), false)?.cast::<CSiftAggRange>();
            *out = CSiftAggRangeSet { nranges: 0, range: ranges_ptr, periodic: true };
            let calls_cx = native::reset_ptr(1, 0, 0)?;
            let mut step = PeriodicStep { function, format, ttype, operand, calls: calls_cx };
            let hops = PeriodicHostOps {
                ctx: (&raw mut step).cast::<c_void>(),
                step_cmp: per_step_cmp_cb,
                window_start: per_wstart_cb,
                window_next: per_wnext_cb,
                reset_calls: per_reset_cb,
            };
            let run_res = McxtRef::from_raw(calls_cx.cast())
                .switch(|| sift_rs_periodic_windows_ranges(&hops, win, slot, min_i64, max_i64, &cuts, &mut *out));
            let _ = leaf::delete_context(calls_cx);
            run_res
        })
    }
}
/* ---- 2. BM25 text bridge ---- */
type Index<'p> = PgRef<'p, IndexOptInfo>;
type Relation<'p> = PgRef<'p, RelOptInfo>;
type Expr<'p> = PgRef<'p, Node>;

fn text_index(index: Index<'_>, am: u64) -> bool {
    u64::from(index.relam()) == am && !index.hypothetical() && (index.indpred().is_empty() || index.pred_ok())
}

pub(crate) fn text_index_ok(ix: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(text_index(unsafe { planner::live(ix)? }, native::catalog_raw()?[0]))
}

fn text_query_given(q: Expr<'_>) -> bool {
    q.cast::<Param>().is_some_and(|param| param.paramkind() == ParamKind::PARAM_EXTERN && param.paramtype() == TEXTOID)
        || q.cast::<Const>().is_some_and(|value| !value.constisnull() && value.consttype() == TEXTOID)
}

fn text_query<'p>(branch: Expr<'p>, index: Index<'p>) -> Result<Option<Expr<'p>>, SiftError> {
    let query = match_clause(branch.as_ptr().cast(), index.as_ptr().cast())?;
    Ok(query.and_then(|q| unsafe { PgRef::from_raw(q.cast()) }))
}

fn text_branches<'p>(rel: Relation<'p>, clause: Expr<'p>) -> Result<Option<(Index<'p>, Vec<Expr<'p>>)>, SiftError> {
    let am = native::catalog_raw()?[0];
    let mut text: Option<Index<'p>> = None;
    let mut queries = Vec::new();
    let or = clause.cast::<BoolExpr>().filter(|expr| expr.boolop() == BoolExprType::OR_EXPR);
    let branches = or.map_or(PgListRef::NIL, |expr| expr.args());
    for branch in branches.iter().flatten().chain(or.is_none().then_some(clause)) {
        let mut matched = false;
        for index in rel.indexlist().of::<IndexOptInfo>() {
            if text_index(index, am)
                && leaf::relation_kind(u64::from(index.indexoid()))? == u64::from(RELKIND_INDEX)
                && let Some(query) = text_query(branch, index)?
                && text_query_given(query)
            {
                if text.is_some_and(|previous| previous.as_ptr() != index.as_ptr()) {
                    return Ok(None);
                }
                text = Some(index);
                queries.push(query);
                matched = true;
                break;
            }
        }
        if !matched {
            return Ok(None);
        }
    }
    Ok(text.map(|index| (index, queries)))
}

pub(crate) unsafe fn text_match_impl(
    rel: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut PgList), SiftError> {
    let (relation, restriction) = unsafe { (planner::live(rel)?, planner::live::<RestrictInfo, _>(ri)?) };
    let empty = (ptr::null_mut(), ptr::null_mut());
    let Some(clause) = restriction.clause() else { return Ok(empty) };
    let Some((index, queries)) = text_branches(relation, clause.node())? else { return Ok(empty) };
    let mut out = ptr::null_mut();
    for query in queries {
        out = list_append(out, query.as_ptr().cast())?;
    }
    Ok((index.as_ptr().cast(), out))
}

fn text_clause(rel: Relation<'_>, restriction: PgRef<'_, RestrictInfo>, am: u64) -> Result<bool, SiftError> {
    let Some(clause) = restriction.clause() else { return Ok(false) };
    for index in rel.indexlist().of::<IndexOptInfo>() {
        if u64::from(index.relam()) == am && !index.hypothetical() && text_query(clause.node(), index)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub unsafe fn sift_agg_text_clause(rel: *mut c_void, ri: *mut c_void) -> Result<bool, SiftError> {
    let (rel, ri) = unsafe { (planner::live(rel)?, planner::live(ri)?) };
    text_clause(rel, ri, native::catalog_raw()?[0])
}

fn key_clause(root: PgRef<'_, PlannerInfo>, clause: Expr<'_>, relid: u32, key: i16, family: u32) -> Result<bool, SiftError> {
    let column = |expr: Expr<'_>| expr.cast::<Var>().is_some_and(|v| v.varno() as u32 == relid && v.varattno() == key);
    if let Some(test) = clause.cast::<NullTest>() {
        return Ok(test.arg().is_some_and(|arg| column(arg.node())));
    }
    let Some(op) = clause.cast::<OpExpr>() else { return Ok(false) };
    let args = op.args();
    if args.len() != 2 || !native::family_contains_bool(u64::from(op.opno()), u64::from(family))? {
        return Ok(false);
    }
    let (Some(left), Some(right)) = (args.get(0), args.get(1)) else { return Ok(false) };
    let (col, other) = if left.cast::<Var>().is_some_and(|v| v.varno() as u32 == relid) {
        (left, right)
    } else {
        (right, left)
    };
    Ok(column(col) && !planner::varnos(Some(root), other)?.contains(relid))
}

fn search_key_first<'p>(plan: Planning<'p>, rel: Relation<'p>, postings: f64) -> Result<bool, SiftError> {
    let cat = native::catalog_raw()?;
    let mut own = PgListBuf::<PgRef<'_, Node>>::new_in(plan.memory());
    for restriction in rel.baserestrictinfo().of::<RestrictInfo>() {
        if !text_clause(rel, restriction, cat[0])? {
            own.push(Some(restriction.node()))?;
        }
    }
    let clauses = own.into_list();
    let g = pg_globals()?;
    if clauses.is_empty() || (!g.enable_indexscan && !g.enable_bitmapscan) {
        return Ok(false);
    }
    for index in rel.indexlist().of::<IndexOptInfo>() {
        if index.hypothetical() || !index.indpred().is_empty() || cat[..2].contains(&u64::from(index.relam())) {
            continue;
        }
        let Some(key) = index.key_columns().get(0).filter(|&att| att != 0) else { continue };
        let family = index.key_opfamilies().get(0).unwrap_or(0);
        for restriction in clauses.of::<RestrictInfo>() {
            if let Some(clause) = restriction.clause()
                && key_clause(plan.root(), clause.node(), rel.relid(), key as i16, family)?
            {
                let sel = planner::selectivity(plan.root(), clauses, rel.relid())?;
                return Ok(sift_rs_agg_search_key_first_cmp(rel.tuples(), sel, postings));
            }
        }
    }
    Ok(false)
}

pub unsafe fn sift_agg_search_key_first(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    postings: f64,
) -> Result<bool, SiftError> {
    if core_misc::sift_agg_force.load(atomic::Ordering::Relaxed) {
        return Ok(false);
    }
    unsafe { planning(root.cast(), |plan| search_key_first(plan, planner::live(rel)?, postings)) }
}
/* ---- BM25 text execution state ---- */
struct RsAggText {
    cx: *mut sift_abi::PgNode,
    tmp: *mut sift_abi::PgNode,
    index: *mut HostRel,
    heap: *mut HostRel,
    ist: *mut sift_abi::PgNode,
    run: *mut sift_abi::PgNode,
    plans: Vec<*mut sift_abi::PgNode>,
    iters: Vec<*mut sift_abi::PgNode>,
    arm_has: Vec<bool>,
    arm_pm: Vec<CSiftPageMatch>,
    page: CSiftPageMatch,
    word: c_int,
    scored: bool,
    rank: *mut sift_abi::PgNode,
    vis: *mut sift_abi::PgNode,
    info: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    slot: *mut sift_abi::PgNode,
}
fn empty_page_match() -> CSiftPageMatch {
    CSiftPageMatch {
        blk: 0,
        offmask: [0; SIFT_OFFMASK_WORDS],
        sure: [0; SIFT_OFFMASK_WORDS],
        attr_sure: [0; SIFT_OFFMASK_WORDS],
        recheck: false,
    }
}
struct TextRecheckCtx<'a> {
    t: &'a RsAggText,
    plan: *mut sift_abi::PgNode,
}
unsafe fn text_row_cb(arg: *mut c_void, blk: u32, off: c_int, ok_out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `text_arm_next` passes `&TextRecheckCtx` live for `sift_rs_text_recheck_page`.
    unsafe {
        let rc = &*arg.cast::<TextRecheckCtx<'_>>();
        let t = rc.t;
        let mut ro = [0u64; 8];
        let st = McxtRef::from_raw(t.tmp.cast()).switch(|| {
            native::sift_ile_visibility(
                1,
                (t.vis) as usize as u64,
                t.heap.cast(),
                t.index.cast(),
                t.info,
                t.slot,
                t.estate.cast(),
                u64::from(blk),
                off as u64,
                rc.plan as *mut _,
                ro.as_mut_ptr(),
                err,
            )
        });
        let mut dummy = [0u64; 8];
        let _ = native::sift_ile_reset(2, (t.tmp) as usize as u64, 0, dummy.as_mut_ptr(), err);
        if st == SiftStatus::Ok {
            *ok_out = ro[0] != 0;
        }
        st
    }
}
fn text_arm_next(t: &mut RsAggText, i: usize) -> Result<(), SiftError> {
    let has = native::rank_bool(6, t.iters[i], (&raw mut t.arm_pm[i]).cast(), 0, 0)?;
    t.arm_has[i] = has;
    if has && t.arm_pm[i].recheck {
        let mut pm = t.arm_pm[i];
        let mut rc = TextRecheckCtx { t, plan: t.plans[i] };
        // SAFETY: `rc` and `pm` live for the duration of `sift_rs_text_recheck_page`.
        let res = unsafe {
            sift_pg_base::host_result!(sift_rs_text_recheck_page(&mut pm, (&raw mut rc).cast(), text_row_cb))
        };
        t.arm_pm[i] = pm;
        res?;
    }
    Ok(())
}
unsafe extern "C" fn text_rank_verify(
    arg: *mut c_void,
    tid: *mut c_void,
    want_doc: bool,
    doc: *mut *mut c_void,
) -> bool {
    // SAFETY: `sift_agg_text_open` passes `&RsAggText` (pinned in `PgOwned`) as `arg`.
    unsafe {
        ile_pg_entry!(false, {
            if !want_doc {
                *doc = ptr::null_mut();
                return Ok(true);
            }
            let t = &*arg.cast::<RsAggText>();
            let w = McxtRef::from_raw(t.tmp.cast()).switch(|| {
                native::visibility_raw(
                    2,
                    t.vis,
                    t.heap.cast(),
                    t.index.cast(),
                    t.slot,
                    t.estate.cast(),
                    tid.cast(),
                    t.info,
                    0,
                    core::ptr::null_mut(),
                )
            })?;
            if w[0] == 0 {
                leaf::reset_context(t.tmp)?;
                *doc = ptr::null_mut();
                return Ok(false);
            }
            *doc = u64_ptr(w[1]);
            Ok(true)
        })
    }
}
unsafe extern "C" fn text_union_next(arg: *mut c_void, key: *mut u64, score: *mut f32) -> bool {
    // SAFETY: `sift_agg_text_chunk` passes `&mut RsAggText` as `arg`.
    unsafe {
        ile_pg_entry!(false, {
            *score = 0.0;
            let t = &mut *arg.cast::<RsAggText>();
            while !native::rank_bool(10, (&raw mut t.page).cast(), (&raw mut t.word).cast(), key.cast::<c_void>(), 0)? {
                let n = t.plans.len();
                let mut matched = vec![0i32; n.max(1)];
                let mut nm: c_int = 0;
                let ok = sift_rs_text_union_pick(
                    n as i32,
                    t.arm_has.as_ptr(),
                    t.arm_pm.as_ptr(),
                    &mut t.page,
                    &mut matched[..n],
                    &mut nm,
                );
                if !ok {
                    return Ok(false);
                }
                for &idx in &matched[..(nm.max(0) as usize)] {
                    text_arm_next(t, idx as usize)?;
                }
                t.word = 0;
            }
            Ok(true)
        })
    }
}
unsafe extern "C" fn text_scored_next(arg: *mut c_void, key: *mut u64, score: *mut f32) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `sift_agg_text_chunk` passes `&mut RsAggText` as `arg`.
        let t = unsafe { &mut *arg.cast::<RsAggText>() };
        if t.rank.is_null() {
            return Ok(false);
        }
        let ok = native::rank_bool(11, t.rank, key.cast(), score.cast::<c_void>(), 0)?;
        if !t.tmp.is_null() {
            leaf::reset_context(t.tmp)?;
        }
        Ok(ok)
    })
}
fn text_heap_begin(
    t: &mut RsAggText,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    plan: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    let w = native::visibility_raw(
        0,
        heap,
        t.index.cast(),
        snap.cast(),
        plan.cast_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0,
        0,
        core::ptr::null_mut(),
    )?;
    t.vis = u64_ptr(w[0]);
    t.heap = heap;
    t.info = u64_ptr(w[1]);
    t.estate = u64_ptr(w[2]);
    t.slot = u64_ptr(w[3]);
    t.tmp = native::reset_ptr(0, t.cx, 3)?;
    Ok(())
}
pub unsafe fn sift_agg_text_open(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    parent: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::PgNode {
    let parent: *mut sift_abi::PgNode = parent.cast();
    // SAFETY: caller provides live `spec`, `heap`, `snap`, and `parent` context.
    unsafe {
        ile_pg_entry!(ptr::null_mut(), {
            let cx = native::reset_ptr(0, parent, 2)?;
            let cx_ref = McxtRef::from_raw(cx.cast());
            cx_ref.switch(|| -> Result<*mut sift_abi::PgNode, SiftError> {
                let sp = &*spec;
                let index = native::close_ptr(2, u64::from(sp.text_indexoid), ACCESS_SHARE_LOCK as u64)?;
                leaf::count_scan(index)?;
                let ist = native::rank_ptr(0, index, cx, 0, 0)?;
                let narms = list_len(sp.text_queries.cast_const().cast()).max(0) as usize;
                let scored = native::rank_bool(1, spec as *mut sift_abi::PgNode, core::ptr::null_mut(), 0, 0)?;
                let t = RsAggText {
                    cx,
                    tmp: ptr::null_mut(),
                    index: index.cast(),
                    heap: ptr::null_mut(),
                    ist,
                    run: ptr::null_mut(),
                    plans: vec![ptr::null_mut(); narms],
                    iters: vec![ptr::null_mut(); narms],
                    arm_has: vec![false; narms],
                    arm_pm: vec![empty_page_match(); narms],
                    page: empty_page_match(),
                    word: SIFT_OFFMASK_WORDS as i32,
                    scored,
                    rank: ptr::null_mut(),
                    vis: ptr::null_mut(),
                    info: ptr::null_mut(),
                    estate: ptr::null_mut(),
                    slot: ptr::null_mut(),
                };
                let mut owned = cx_ref.own(t)?;
                let opaque = owned.as_opaque();
                let tr = owned.get().ok_or_else(|| SiftError::invariant("agg text state missing"))?;
                if scored {
                    if narms != 1 {
                        return Err(SiftError::invariant("sift agg text score requires a single query arm"));
                    }
                    let arm0 = list_first(sp.text_queries.cast_const().cast());
                    let plan = native::rank_ptr(2, ist, arm0, SIFT_BIND_SCORE, 0)?;
                    tr.plans[0] = plan;
                    if !plan.is_null() {
                        if native::rank_bool(3, plan, core::ptr::null_mut(), 0, 0)? {
                            text_heap_begin(tr, heap, snap, plan)?;
                        }
                        tr.rank = native::rank_ptr(
                            4,
                            plan,
                            (text_rank_verify as *const ()) as *mut sift_abi::PgNode,
                            ptr::from_mut(tr).cast::<c_void>(),
                            0,
                        )?;
                    }
                } else {
                    for (i, armi) in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(sp.text_queries.cast())
                        .take(narms)
                        .enumerate()
                    {
                        let plan = native::rank_ptr(2, ist, armi, 0, 0)?;
                        tr.plans[i] = plan;
                        if plan.is_null() {
                            continue;
                        }
                        if tr.slot.is_null() && native::rank_bool(3, plan, core::ptr::null_mut(), 0, 0)? {
                            text_heap_begin(tr, heap, snap, plan)?;
                        }
                        tr.iters[i] = native::rank_ptr(5, plan, core::ptr::null_mut(), 0, 0)?;
                        text_arm_next(tr, i)?;
                    }
                }
                tr.run = native::rank_ptr(7, cx, core::ptr::null_mut(), 0, 0)?;
                Ok(opaque.cast())
            })
        })
    }
}
pub unsafe extern "C" fn sift_agg_text_chunk(
    arg: *mut c_void,
    bridge: *mut *const sift_abi::handles::SiftTidBridge,
) -> bool {
    let bridge: *mut *const sift_abi::PgNode = bridge.cast();
    // SAFETY: `arg` was returned by `sift_agg_text_open` (`PgOwned<RsAggText>`); `bridge` is writable.
    unsafe {
        ile_pg_entry!(false, {
            let mut owned = PgOwned::<RsAggText>::from_opaque(arg)?;
            let t = owned.get().ok_or_else(|| SiftError::invariant("agg text state already closed"))?;
            let next_fn = if t.scored {
                text_scored_next as *mut sift_abi::PgNode
            } else {
                text_union_next as *mut sift_abi::PgNode
            };
            if !native::rank_bool(8, t.run, next_fn, ptr::from_mut(t).cast::<c_void>(), u64::from(t.scored))? {
                return Ok(false);
            }
            let br = native::rank_ptr(9, t.run, core::ptr::null_mut(), 0, 0)?;
            *bridge = br.cast_const();
            Ok(true)
        })
    }
}
pub unsafe fn sift_agg_text_close(ptr: *mut sift_abi::PgNode) {
    // SAFETY: `ptr` was returned by `sift_agg_text_open` (`PgOwned<RsAggText>`); ownership ends here.
    unsafe {
        ile_pg_entry!((), {
            if ptr.is_null() {
                return Ok(());
            }
            let owned = PgOwned::<RsAggText>::from_opaque(ptr.cast())?;
            let Some(t) = owned.take() else {
                return Ok(());
            };
            if !t.rank.is_null() {
                native::visibility(
                    3,
                    t.rank,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    0,
                    0,
                    core::ptr::null_mut(),
                )?;
            }
            for &it in &t.iters {
                if !it.is_null() {
                    native::visibility(
                        3,
                        0,
                        it,
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        0,
                        0,
                        core::ptr::null_mut(),
                    )?;
                }
            }
            native::visibility(
                3,
                0,
                core::ptr::null_mut(),
                t.slot,
                t.estate.cast(),
                t.vis,
                t.run,
                t.ist,
                0,
                core::ptr::null_mut(),
            )?;
            let (index, cx) = (t.index, t.cx);
            drop(t);
            leaf::close_index(index.cast(), ACCESS_SHARE_LOCK as u64)?;
            leaf::delete_context(cx)?;
            Ok(())
        })
    }
}
