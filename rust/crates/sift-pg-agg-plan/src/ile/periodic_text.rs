use super::native;
use super::util::{rel_card_leaf_impl, with_card_view};
use crate::abi::consts::{ACCESS_SHARE_LOCK, BT_EQUAL_STRATEGY, RELKIND_INDEX};
use crate::hooks::{
    sift_rs_periodic_span_ok, sift_rs_periodic_windows_ranges, sift_rs_text_recheck_page, sift_rs_text_union_pick,
};
use crate::ile::leaf;
use crate::ile::pg::{list_first, list_len, pg_globals, u64_ptr};
use crate::ile_pg_entry;
use crate::pg::PlanRootOpt;
use crate::plan::consts::{
    F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ, F_EXTRACT_TEXT_TIMESTAMP, F_EXTRACT_TEXT_TIMESTAMPTZ,
    SIFT_BIND_SCORE,
};
use core::ffi::{c_int, c_void};
use core::sync::atomic;
use core::{mem, ptr};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::{NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostRel, PgNode};
use sift_agg_exec::inset::{periodic_field_window, periodic_to_char_window};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_misc;
use sift_pg_agg_abi::core_periodic::{CSiftAggRange, CSiftAggRangeSet};
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::build::PgListBuf;
use sift_pg_base::pg::planning::{Planning, planning};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgMemCtx, PgOwned, exprs, guard, planner};
use sift_pg_bm25::eval_abi::CSiftPageMatch;
use sift_pg_bm25::planner_maintenance::plan_match::match_clause;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{
    self as sys, BoolExpr, BoolExprType, Const, FuncExpr, IndexOptInfo, Node, NullTest, OpExpr, Param, ParamKind,
    PlannerInfo, RelOptInfo, RestrictInfo, Var,
};
const F_TO_CHAR_TIMESTAMPTZ_TEXT: u32 = 1770;
const F_TO_CHAR_TIMESTAMP_TEXT: u32 = 2049;
/* ---- 1. Periodic calendar ranges ---- */
fn calendar_year(value: i64) -> Result<Option<i32>, SiftError> {
    let mut tm = mem::MaybeUninit::<sys::pg_tm>::uninit();
    let mut fraction = 0;
    unsafe {
        let status = guard(|| {
            sys::timestamp2tm(value, ptr::null_mut(), tm.as_mut_ptr(), &mut fraction, ptr::null_mut(), ptr::null_mut())
        })?;
        Ok((status == 0).then(|| (*tm.as_ptr()).tm_year))
    }
}

fn backward_transitions(min: i64, max: i64) -> Result<Option<Vec<i64>>, SiftError> {
    unsafe {
        let (mut time, end) = guard(|| (sys::timestamptz_to_time_t(min), sys::timestamptz_to_time_t(max)))?;
        let mut cuts = Vec::new();
        while time <= end {
            let (mut before, mut after, mut boundary, mut was_dst, mut is_dst) = (0, 0, 0, 0, 0);
            let found = guard(|| {
                sys::pg_next_dst_boundary(
                    &time,
                    &mut before,
                    &mut was_dst,
                    &mut boundary,
                    &mut after,
                    &mut is_dst,
                    sys::session_timezone,
                )
            })?;
            if found != 1 || boundary > end {
                break;
            }
            if after < before {
                if cuts.len() == 4096 {
                    return Ok(None);
                }
                cuts.push(guard(|| sys::time_t_to_timestamptz(boundary))?);
            }
            time = boundary;
        }
        Ok(Some(cuts))
    }
}

struct PeriodicStep<'p> {
    function: PgRef<'p, FuncExpr>,
    format: PgRef<'p, Const>,
    ttype: u32,
    operand: sys::Datum,
}

impl PeriodicStep<'_> {
    fn compare(&self, value: i64) -> Result<i32, SiftError> {
        unsafe {
            let result = self.function.funcresulttype();
            let format = self.format.value().ok_or_else(|| SiftError::invariant("periodic format is non-null"))?;
            let (a, b) = if result == TEXTOID { (value as usize, format) } else { (format, value as usize) };
            let actual = guard(|| sys::OidFunctionCall2Coll(self.function.funcid(), 0, a, b))?;
            Ok(match result {
                TEXTOID => {
                    let (left, right) = guard(|| {
                        (sys::text_to_cstring(actual as *const _), sys::text_to_cstring(self.operand as *const _))
                    })?;
                    cstr_bytes(left).cmp(cstr_bytes(right)) as i32
                }
                NUMERICOID => {
                    let cmp = guard(|| sys::DirectFunctionCall2Coll(Some(sys::numeric_cmp), 0, actual, self.operand))?;
                    (cmp as i32).signum()
                }
                _ => {
                    let (left, right) = (f64::from_bits(actual as u64), f64::from_bits(self.operand as u64));
                    i32::from(left > right) - i32::from(left < right)
                }
            })
        }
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
        unsafe {
            let step = if next {
                guard(|| sys::DirectFunctionCall2Coll(add, 0, value as usize, (&raw const interval) as usize))? as i64
            } else {
                value
            };
            let start = guard(|| {
                let field = sys::cstring_to_text(unit.as_ptr());
                sys::DirectFunctionCall2Coll(trunc, 0, field as usize, step as usize)
            })? as i64;
            Ok(if next && start <= value { step } else { start })
        }
    }
}

pub extern "C" fn sift_agg_periodic_ranges(
    keep: McxtRef<'_>,
    clause: Option<PgRef<'_, Node>>,
    relid: u32,
    params: Option<PgRef<'_, sys::ParamListInfoData>>,
    inp: Option<&mut SiftAggInputC>,
    out: Option<&mut CSiftAggRangeSet>,
) -> bool {
    let (Some(inp), Some(out)) = (inp, out) else { return false };
    let keep = keep.as_ptr();
    let params = params.map_or(ptr::null_mut(), |p| p.as_ptr().cast::<c_void>());
    let inp: *mut SiftAggInputC = inp;
    let out: *mut CSiftAggRangeSet = out;
    unsafe {
        ile_pg_entry!(false, {
            let Some(op) = clause.and_then(PgRef::cast::<OpExpr>) else {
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
                if win < 0 {
                    return Ok(false);
                }
                (win, year4)
            } else {
                let win = periodic_field_window(&name);
                if win == 0 {
                    return Ok(false);
                }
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
            let super::inset::Binding::Value(operand) =
                super::inset::binding(other, PgRef::from_raw(params.cast()), None)?
            else {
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
            let Some(cw) = with_card_view(indexoid, false, |view| {
                let Some(view) = view else { return Ok(None) };
                let leaf = rel_card_leaf_impl(indexoid, c_int::from(col_attno) - 1)?;
                if leaf < 0 {
                    return Ok(None);
                }
                native::card_raw(view.as_ptr().cast(), leaf as u64).map(Some)
            })?
            else {
                return Ok(false);
            };
            if cw[0] == 0 {
                return Ok(false);
            }
            let (total_rows, null_rows, min_i64, max_i64) = (cw[1], cw[2], cw[3] as i64, cw[4] as i64);
            if total_rows <= null_rows || min_i64 > max_i64 || !sift_rs_periodic_span_ok(win, min_i64, max_i64) {
                return Ok(false);
            }
            if year4
                && (!calendar_year(min_i64)?.is_some_and(|year| year >= 1001)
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
            let ranges_ptr = sift_pg_base::pg::alloc_typed_in::<CSiftAggRange>(keep, 256 + 2, false)?;
            *out = CSiftAggRangeSet { nranges: 0, range: ranges_ptr, periodic: true };
            let step = PeriodicStep { function, format, ttype, operand };
            let (kept, ranges) = sift_pg_base::pg::mcxt::with_current(|cx| {
                let mut calls = PgMemCtx::small(cx, c"sift periodic calendar")?;
                let _guard = PgMcxtGuard::switch(calls.mcxt().as_ptr());
                sift_rs_periodic_windows_ranges(
                    |value| step.compare(value),
                    |value, next| step.window(win, value, next),
                    || calls.reset(),
                    win,
                    slot,
                    min_i64,
                    max_i64,
                    &cuts,
                )
            })?;
            ranges_ptr.copy_from_nonoverlapping(ranges.as_ptr(), ranges.len());
            (*out).nranges = ranges.len() as i32;
            Ok(kept)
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

pub(crate) fn text_index_ok(am: u32, hypothetical: bool, usable: bool) -> Result<bool, SiftError> {
    Ok(u64::from(am) == native::catalog_raw()?[0] && !hypothetical && usable)
}

fn text_query_given(q: Expr<'_>) -> bool {
    q.cast::<Param>().is_some_and(|param| param.paramkind() == ParamKind::PARAM_EXTERN && param.paramtype() == TEXTOID)
        || q.cast::<Const>().is_some_and(|value| !value.constisnull() && value.consttype() == TEXTOID)
}

pub(crate) fn text_branches<'p>(
    rel: Relation<'p>,
    clause: Expr<'p>,
) -> Result<Option<(Index<'p>, Vec<Expr<'p>>)>, SiftError> {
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
                && let Some(query) = match_clause(branch, index)?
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

fn text_clause(rel: Relation<'_>, restriction: PgRef<'_, RestrictInfo>, am: u64) -> Result<bool, SiftError> {
    let Some(clause) = restriction.clause() else { return Ok(false) };
    for index in rel.indexlist().of::<IndexOptInfo>() {
        if u64::from(index.relam()) == am && !index.hypothetical() && match_clause(clause.node(), index)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn sift_agg_text_clause(rel: Relation<'_>, ri: PgRef<'_, RestrictInfo>) -> Result<bool, SiftError> {
    text_clause(rel, ri, native::catalog_raw()?[0])
}

fn key_clause(
    root: PgRef<'_, PlannerInfo>,
    clause: Expr<'_>,
    relid: u32,
    key: i16,
    family: u32,
) -> Result<bool, SiftError> {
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
    let (col, other) =
        if left.cast::<Var>().is_some_and(|v| v.varno() as u32 == relid) { (left, right) } else { (right, left) };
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
                return Ok(sift_agg_exec::inset::search_key_first(rel.tuples(), sel, postings));
            }
        }
    }
    Ok(false)
}

pub fn sift_agg_search_key_first(root: PlanRootOpt<'_>, rel: Relation<'_>, postings: f64) -> Result<bool, SiftError> {
    if core_misc::sift_agg_force.load(atomic::Ordering::Relaxed) {
        return Ok(false);
    }
    // SAFETY: a borrowed root stays readable for the call, and nothing made in the planning scope leaves it.
    unsafe { planning(root.as_ptr().cast(), |plan| search_key_first(plan, rel, postings)) }
}
/* ---- BM25 text execution state ---- */

use core::ptr::NonNull;
use sift_abi::handles::{SiftHybridRun, SiftIndexState, SiftMatchIter, SiftPlan, SiftRanker, SiftVis};
#[derive(Debug)]
pub struct RsAggText {
    cx: NonNull<sift_abi::HostMemCtx>,

    index: NonNull<HostRel>,
    heap: Option<TextHeap>,
    ist: NonNull<SiftIndexState>,
    run: Option<NonNull<SiftHybridRun>>,
    plans: Vec<Option<NonNull<SiftPlan>>>,
    iters: Vec<Option<NonNull<SiftMatchIter>>>,
    arm_has: Vec<bool>,
    arm_pm: Vec<CSiftPageMatch>,
    page: CSiftPageMatch,
    word: c_int,
    scored: bool,
    rank: Option<NonNull<SiftRanker>>,
}
#[derive(Debug)]
struct TextHeap {
    tmp: NonNull<sift_abi::HostMemCtx>,
    relation: NonNull<HostRel>,
    vis: NonNull<SiftVis>,
    info: NonNull<sys::IndexInfo>,
    estate: NonNull<sift_abi::PgExecutorState>,
    slot: NonNull<sift_abi::HostSlot>,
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
fn text_arm_next(t: &mut RsAggText, i: usize) -> Result<(), SiftError> {
    let iter = t.iters[i].ok_or_else(|| SiftError::invariant("a bound text arm has an iterator"))?;
    let has = native::rank_bool(6, iter.as_ptr().cast(), (&raw mut t.arm_pm[i]).cast(), 0, 0)?;
    t.arm_has[i] = has;
    if has && t.arm_pm[i].recheck {
        let h = t.heap.as_ref().ok_or_else(|| SiftError::invariant("a text recheck needs heap access"))?;
        let plan = t.plans[i].ok_or_else(|| SiftError::invariant("a bound text arm has a plan"))?;
        sift_rs_text_recheck_page(&mut t.arm_pm[i], |blk, off| {
            let cx = unsafe { McxtRef::from_raw(h.tmp.as_ptr()) };
            let result = cx.switch(|| {
                native::visibility_bool(
                    1,
                    h.vis.as_ptr(),
                    h.relation.as_ptr().cast(),
                    t.index.as_ptr().cast(),
                    h.info.as_ptr().cast(),
                    h.slot.as_ptr().cast(),
                    h.estate.as_ptr().cast(),
                    u64::from(blk),
                    off,
                    plan.as_ptr().cast(),
                )
            });
            let reset = leaf::reset_context(h.tmp.as_ptr().cast());
            result.and_then(|visible| reset.map(|_| visible))
        })?;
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
            let h = t.heap.as_ref().ok_or_else(|| SiftError::invariant("rank verification needs heap access"))?;
            let w = McxtRef::from_raw(h.tmp.as_ptr()).switch(|| {
                native::visibility_raw(
                    2,
                    h.vis.as_ptr(),
                    h.relation.as_ptr().cast(),
                    t.index.as_ptr().cast(),
                    h.slot.as_ptr().cast(),
                    h.estate.as_ptr().cast(),
                    tid.cast(),
                    h.info.as_ptr(),
                    0,
                    core::ptr::null_mut(),
                )
            })?;
            if w[0] == 0 {
                leaf::reset_context(h.tmp.as_ptr().cast())?;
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
                let Some(nm) = sift_rs_text_union_pick(&t.arm_has, &t.arm_pm, &mut t.page, &mut matched) else {
                    return Ok(false);
                };
                for &idx in &matched[..nm] {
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
        let Some(rank) = t.rank else { return Ok(false) };
        let ok = native::rank_bool(11, rank.as_ptr().cast(), key.cast(), score.cast::<c_void>(), 0)?;
        if let Some(h) = &t.heap {
            leaf::reset_context(h.tmp.as_ptr().cast())?;
        }
        Ok(ok)
    })
}
fn text_heap_begin(
    t: &mut RsAggText,
    heap: PgRef<'_, HostRel>,
    snap: PgRef<'_, sift_abi::HostSnap>,
    plan: PgRef<'_, SiftPlan>,
) -> Result<(), SiftError> {
    let w = native::visibility_raw(
        0,
        heap.as_ptr(),
        t.index.as_ptr().cast(),
        snap.as_ptr().cast(),
        plan.as_ptr().cast(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0,
        0,
        core::ptr::null_mut(),
    )?;
    let (Some(vis), Some(info), Some(estate), Some(slot), Some(relation), Some(tmp)) = (
        NonNull::new(u64_ptr(w[0])),
        NonNull::new(u64_ptr(w[1])),
        NonNull::new(u64_ptr(w[2])),
        NonNull::new(u64_ptr(w[3])),
        NonNull::new(heap.as_ptr()),
        NonNull::new(native::reset_ptr(0, t.cx.as_ptr(), 3)?.cast()),
    ) else {
        return Err(SiftError::invariant("incomplete text visibility state"));
    };
    t.heap = Some(TextHeap { vis, info, estate, slot, relation, tmp });
    Ok(())
}
pub fn sift_agg_text_open<'cx>(
    spec: &CSiftAggSpec,
    heap: PgRef<'_, HostRel>,
    snap: PgRef<'_, sift_abi::HostSnap>,
    parent: McxtRef<'cx>,
) -> Result<PgOwned<'cx, RsAggText>, SiftError> {
    let parent: *mut PgNode = parent.as_ptr().cast();
    // SAFETY: caller provides live `spec`, `heap`, `snap`, and `parent` context.
    unsafe {
        let cx = native::reset_ptr(0, parent, 2)?;
        let cx_ref = McxtRef::from_raw(cx.cast());
        cx_ref.switch(|| {
            let sp = spec;
            let index = native::close_ptr(2, u64::from(sp.text_indexoid), ACCESS_SHARE_LOCK as u64)?;
            leaf::count_scan(index)?;
            let ist = native::rank_ptr(0, index, cx, 0, 0)?;
            let narms = list_len(crate::pg::planner_node(&sp.text_queries.cast())).max(0) as usize;
            let scored = crate::plan::host::inlines::sift_agg_spec_reads_score({
                PgRef::from_raw((ptr::from_ref(spec)).cast())
            });
            let t = RsAggText {
                cx: NonNull::new(cx.cast()).ok_or_else(|| SiftError::invariant("missing text context"))?,
                index: NonNull::new(index.cast()).ok_or_else(|| SiftError::invariant("missing text index"))?,
                heap: None,
                ist: NonNull::new(ist.cast()).ok_or_else(|| SiftError::invariant("missing text state"))?,
                run: None,
                plans: vec![None; narms],
                iters: vec![None; narms],
                arm_has: vec![false; narms],
                arm_pm: vec![empty_page_match(); narms],
                page: empty_page_match(),
                word: SIFT_OFFMASK_WORDS as i32,
                scored,
                rank: None,
            };
            let mut owned = cx_ref.own(t)?;

            let tr = owned.get().ok_or_else(|| SiftError::invariant("agg text state missing"))?;
            if scored {
                if narms != 1 {
                    return Err(SiftError::invariant("sift agg text score requires a single query arm"));
                }
                let arm0 =
                    list_first(crate::pg::planner_list(&sp.text_queries.cast())).as_ptr().cast::<sift_abi::PgNode>();
                let plan = native::rank_ptr(2, ist, arm0, SIFT_BIND_SCORE, 0)?;
                tr.plans[0] = NonNull::new(plan.cast());
                if !plan.is_null() {
                    if native::rank_bool(3, plan, core::ptr::null_mut(), 0, 0)? {
                        text_heap_begin(tr, heap, snap, planner::live(plan)?)?;
                    }
                    tr.rank = NonNull::new(
                        native::rank_ptr(
                            4,
                            plan,
                            (text_rank_verify as *const ()) as *mut PgNode,
                            ptr::from_mut(tr).cast::<c_void>(),
                            0,
                        )?
                        .cast(),
                    );
                }
            } else {
                for (i, armi) in
                    sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(sp.text_queries.cast()).take(narms).enumerate()
                {
                    let plan = native::rank_ptr(2, ist, armi, 0, 0)?;
                    tr.plans[i] = NonNull::new(plan.cast());
                    if plan.is_null() {
                        continue;
                    }
                    if tr.heap.is_none() && native::rank_bool(3, plan, core::ptr::null_mut(), 0, 0)? {
                        text_heap_begin(tr, heap, snap, planner::live(plan)?)?;
                    }
                    tr.iters[i] = NonNull::new(native::rank_ptr(5, plan, core::ptr::null_mut(), 0, 0)?.cast());
                    text_arm_next(tr, i)?;
                }
            }
            tr.run = NonNull::new(native::rank_ptr(7, cx, core::ptr::null_mut(), 0, 0)?.cast());
            Ok(owned)
        })
    }
}
pub unsafe extern "C" fn sift_agg_text_chunk(
    arg: *mut c_void,
    bridge: *mut *const sift_abi::handles::SiftTidBridge,
) -> bool {
    let bridge: *mut *const PgNode = bridge.cast();
    // SAFETY: `arg` was returned by `sift_agg_text_open` (`PgOwned<RsAggText>`); `bridge` is writable.
    unsafe {
        ile_pg_entry!(false, {
            let mut owned = PgOwned::<RsAggText>::from_opaque(arg)?;
            let t = owned.get().ok_or_else(|| SiftError::invariant("agg text state already closed"))?;
            let run = t.run.ok_or_else(|| SiftError::invariant("missing text run"))?;
            let next_fn = if t.scored { text_scored_next as *mut PgNode } else { text_union_next as *mut PgNode };
            if !native::rank_bool(
                8,
                run.as_ptr().cast(),
                next_fn,
                ptr::from_mut(t).cast::<c_void>(),
                u64::from(t.scored),
            )? {
                return Ok(false);
            }
            let br = native::rank_ptr(9, run.as_ptr().cast(), core::ptr::null_mut(), 0, 0)?;
            *bridge = br.cast_const();
            Ok(true)
        })
    }
}
pub fn sift_agg_text_close(owned: PgOwned<'_, RsAggText>) -> Result<(), SiftError> {
    let Some(t) = owned.take() else {
        return Ok(());
    };
    if let Some(rank) = t.rank {
        native::visibility(
            3,
            rank.as_ptr(),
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
    for it in t.iters.iter().flatten() {
        native::visibility(
            3,
            0,
            it.as_ptr().cast(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            0,
            0,
            core::ptr::null_mut(),
        )?;
    }
    let (slot, estate, vis) = match &t.heap {
        Some(h) => (h.slot.as_ptr().cast(), h.estate.as_ptr().cast(), h.vis.as_ptr().cast()),
        None => (ptr::null_mut(), ptr::null_mut(), ptr::null_mut()),
    };
    native::visibility(
        3,
        0,
        ptr::null_mut(),
        slot,
        estate,
        vis,
        t.run.map_or(ptr::null_mut(), |r| r.as_ptr().cast()),
        t.ist.as_ptr(),
        0,
        ptr::null_mut(),
    )?;
    let (index, cx) = (t.index, t.cx);
    drop(t);
    leaf::close_index(index.as_ptr().cast(), ACCESS_SHARE_LOCK as u64)?;
    leaf::delete_context(cx.as_ptr().cast())?;
    Ok(())
}
