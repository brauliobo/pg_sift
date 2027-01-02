use super::Expr;
use super::backend::query;
use super::{backend, pg_equal, pg_expr_walk};
use crate::hooks::sift_like_parse;
use crate::pg::planner_node;
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{
    AGGKIND_NORMAL, F_ARRAY_AGG_ANYNONARRAY_WORD as F_ARRAY_AGG_ANYNONARRAY, RELKIND_RELATION_WORD as RELKIND_RELATION,
    RELOPT_BASEREL, RELOPT_OTHER_MEMBER_REL, SIFT_LIKE_OTHER,
};
use crate::plan::host::pg;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_abi::pg::{INT4OID, TEXTOID, VARCHAROID};

use sift_col_am::pg::{SIFT_CUT_NONE, SIFT_CUT_ROWS};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_CUT_RANK;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::exprs;
use sift_pg_core::shred::{SiftLikeNeedle, SiftLikeShape};
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{Aggref, Const, SubscriptingRef};
use sift_plan_ir::text_qual_op_classify;
use sift_planner::{cut_decode, cut_encode, hybrid_par_scale, hybrid_par_shape_ok};
use sift_scope_plan::memo_ring_oldest_idx;
const SIFT_CUT_MAX: i32 = i32::MAX >> 3;
/// C-ABI mirror of `SiftCut` (`src/agg/order/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCut {
    pub kind: u32,
    pub n: i32,
}
pub fn cut_of_rs(a: NodeOpt<'_>) -> CSiftCut {
    let ai = query::tail::aggref_info(planner_node(&a.as_ptr().cast()));
    let (kind, n) = cut_decode(ai.location as i32);
    CSiftCut { kind, n }
}
pub extern "C" fn sift_agg_cut_mark(a: Option<PgRef<'_, Aggref>>, cut: CSiftCut) {
    if let Some(a) = a {
        // SAFETY: the caller gives its own aggregate node.
        unsafe { (*a.as_ptr()).location = cut_encode(cut.kind, cut.n) };
    }
}
fn cuttable(a: PgRef<'_, Aggref>) -> bool {
    u64::from(a.aggfnoid()) == F_ARRAY_AGG_ANYNONARRAY
        && a.aggkind() as u64 == AGGKIND_NORMAL
        && a.agglevelsup() == 0
        && !a.aggorder().is_empty()
        && a.aggdistinct().is_empty()
        && cut_decode(a.location()).0 == SIFT_CUT_NONE as u32
}
fn bound_of(e: super::Expr<'_>) -> i32 {
    let Some(c) = e.and_then(PgRef::cast::<Const>) else { return 0 };
    if c.consttype() == INT4OID && !c.constisnull() { c.constvalue() as i32 } else { 0 }
}
fn first_n(s: PgRef<'_, SubscriptingRef>) -> i32 {
    let upper = s.refupperindexpr();
    let lower = s.reflowerindexpr();
    if s.refassgnexpr().is_some() || upper.len() != 1 || lower.len() > 1 {
        return 0;
    }
    if let Some(lo) = lower.get(0)
        && bound_of(Some(lo)) != 1
    {
        return 0;
    }
    bound_of(upper.get(0)).max(0)
}
fn uses_walk<'a>(node: super::Expr<'a>, uses: &mut Vec<(PgRef<'a, Aggref>, i32)>) -> Result<bool, SiftError> {
    let Some(n) = node else { return Ok(false) };
    if let Some(sub) = n.cast::<SubscriptingRef>()
        && let Some(agg) = sub.refexpr().and_then(PgRef::cast::<Aggref>)
        && cuttable(agg)
    {
        uses.push((agg, first_n(sub)));
        return Ok(false);
    }
    if let Some(agg) = n.cast::<Aggref>() {
        uses.push((agg, 0));
        return Ok(false);
    }
    pg_expr_walk(node, &mut |child| uses_walk(child, uses))
}
fn cut_rows(uses: &[(PgRef<'_, Aggref>, i32)], a: PgRef<'_, Aggref>) -> Result<i32, SiftError> {
    let mut n = 0;
    for &(ua, un) in uses {
        if pg_equal(crate::pg::planner_node(&ua.as_ptr().cast()), crate::pg::planner_node(&a.as_ptr().cast()))? {
            if un == 0 || !cuttable(ua) {
                return Ok(0);
            }
            n = n.max(un);
        }
    }
    Ok(n)
}
pub fn cut_find_rs<'a>(cuts: PgListRef<'a, Aggref>, a: PgRef<'a, Aggref>) -> Result<PgRef<'a, Aggref>, SiftError> {
    for c in cuts.iter().flatten() {
        if pg_equal(Some(c.node()), Some(a.node()))? {
            return Ok(c);
        }
    }
    Ok(a)
}
pub fn slice_cuts_rs<'a>(
    cx: sift_pg_base::pg::McxtRef<'a>,
    exprs: PgListRef<'a, sys::Node>,
    having: Expr<'a>,
) -> Result<PgListRef<'a, Aggref>, SiftError> {
    let mut uses = Vec::new();
    uses_walk(exprs.node(), &mut uses)?;
    uses_walk(having, &mut uses)?;
    let mut cuts = sift_pg_base::pg::build::PgListBuf::new_in(cx);
    for &(agg, _) in &uses {
        let n = cut_rows(&uses, agg)?;
        if n == 0 || n > SIFT_CUT_MAX || cut_find_rs(cuts.list(), agg)?.as_ptr() != agg.as_ptr() {
            continue;
        }
        let mut copy = PgBox::copy_of(agg)?;
        copy.location = cut_encode(SIFT_CUT_ROWS as u32, n);
        cuts.push(Some(copy.share()))?;
    }
    Ok(cuts.into_list())
}
pub fn cut_desc_rs(buf: Option<PgRef<'_, sys::StringInfoData>>, a: NodeOpt<'_>) -> Result<(), SiftError> {
    let cut = cut_of_rs(a);
    let s = if cut.kind == SIFT_CUT_ROWS as u32 {
        format!("[1:{}]", cut.n)
    } else if cut.kind != SIFT_CUT_NONE as u32 {
        let lbl = if cut.kind == SIFT_CUT_RANK { "rank" } else { "dense_rank" };
        format!("[{lbl} <= {}]", cut.n)
    } else {
        return Ok(());
    };
    if let Some(buf_ref) = buf {
        backend::run::append_bytes(buf_ref, s.as_bytes())?;
    }
    Ok(())
}
pub(crate) fn hybrid_par_shape_ok_rs(
    root: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'_, sys::RelOptInfo>,
    rte: PgRef<'_, sys::RangeTblEntry>,
    for_agg: bool,
) -> Result<bool, SiftError> {
    let gf = query::guc_flags();
    let fmt_ver = gf.format_version;
    let reloptkind = u64::from(rel.reloptkind().0);
    let base_ok = gf.flags & (1 << 2) != 0
        && rte.rtekind() == sys::RTEKind::RTE_RELATION
        && u64::from(rte.relkind() as u8) == RELKIND_RELATION
        && !rte.inh()
        && rte.tablesample().is_none()
        && rte.security_quals().is_empty()
        && rel.lateral_relids().is_empty()
        && !rel.indexlist().is_empty()
        && root.parse().is_some_and(|q| q.command_type() == sys::CmdType::CMD_SELECT)
        && root.row_marks().is_empty()
        && !backend::run::path_properties::secured(root, rel)?;
    Ok(hybrid_par_shape_ok(
        base_ok,
        for_agg,
        reloptkind == RELOPT_BASEREL,
        reloptkind == RELOPT_OTHER_MEMBER_REL,
        root.all_baserels().iter().take(2).count() == 1,
        fmt_ver >= u64::from(SIFT_F2_FMT_2_1),
    ))
}
pub fn hybrid_par_can_parallel_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    disjunct: bool,
    ranked: bool,
    k: i64,
    keyset: NodeOpt<'_>,
    queries: PgListRef<'_, sys::Node>,
    quals: PgListRef<'_, sys::Node>,
    clauses: PgListRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    let gf = query::guc_flags();
    if gf.format_version < u64::from(SIFT_F2_FMT_2_1) || disjunct || ranked || k > 0 || keyset.is_some() {
        return Ok(false);
    }
    let pi = query::planner_info(planner_node(&root.as_ptr().cast()));
    let par_mode_ok = (pi.parallel_ok & 1) != 0;
    let ri = query::rel_info(planner_node(&rel.as_ptr().cast()));
    let consider_par = (ri.parallel & 1) != 0;
    let reltarget_exprs = ri.target_exprs;
    if !par_mode_ok || !consider_par {
        return Ok(false);
    }
    let has_score = backend::run::path_properties::has_score(crate::pg::opt_abi(root), rel)?;
    if has_score {
        return Ok(false);
    }
    Ok((pg::parallel_safe(root.as_ptr().cast(), queries.as_ptr().cast())? != 0)
        && (pg::parallel_safe(root.as_ptr().cast(), quals.as_ptr().cast())? != 0)
        && (pg::parallel_safe(root.as_ptr().cast(), clauses.as_ptr().cast())? != 0)
        && (pg::parallel_safe(root.as_ptr().cast(), reltarget_exprs.cast())? != 0))
}
pub(crate) fn hybrid_par_add_partial_rs(
    lists: &mut crate::plan::host::pg::RelationPaths<'_>,
    text_ix: NodeOpt<'_>,
    serial: PgRef<'_, sift_pg_sys::pg::Path>,
    cost: f64,
    rows: f64,
) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let max_par = gf.max_workers as i32;
    let leader_part = (gf.flags & (1 << 7)) != 0;
    let rel_ref = lists.relation();
    let ri = query::rel_info(Some(rel_ref));
    let consider_par = (ri.parallel & 1) != 0;
    if max_par <= 0 || !consider_par {
        return Ok(());
    }
    let Some(ix_ref) = super::typed(text_ix) else {
        return Ok(());
    };
    let nworkers = backend::run::path_properties::parallel_workers(rel_ref, ix_ref, max_par)?;
    if nworkers <= 0 {
        return Ok(());
    }
    let (srows, sstart, stotal) = hybrid_par_scale(nworkers, leader_part, cost, rows);
    backend::run::path_properties::partial_path(lists, serial, nworkers, srows, sstart, stotal)
}
pub fn sift_text_qual_holds(q: &sift_abi::handles::SiftTextQual, bytes: &[u8]) -> bool {
    let len = bytes.len() as u32;
    unsafe {
        let tq = query::node_fields::text_qual_info(PgRef::from_raw(q.as_ptr().cast()));
        let like = (tq.flags & 1) != 0;
        let negate = (tq.flags & 2) != 0;
        let (shape, qlen) = (tq.shape as u32, tq.len as u32);
        let qbytes = tq.bytes.cast::<u8>();
        let needle = tq.needle;
        let hit = if like {
            let shape_enum = match shape {
                1 => SiftLikeShape::Contains,
                2 => SiftLikeShape::Prefix,
                3 => SiftLikeShape::Suffix,
                4 => SiftLikeShape::Equal,
                _ => SiftLikeShape::Other,
            };
            needle
                .cast::<sift_pg_core::shred::CSiftLikeNeedle>()
                .as_ref()
                .is_some_and(|n| n.view().shape_holds(shape_enum, bytes))
        } else if len != qlen {
            false
        } else if len == 0 {
            true
        } else {
            bytes == crate::guard::opt_slice(qbytes, len as usize)
        };
        hit != negate
    }
}
/// Reads `column op 'text'` into `q`: whether it did, and the column the clause compares with a text.
pub fn text_qual_of_rs<'a>(clause: Expr<'a>, relid: u32, q: NodeOpt<'_>) -> Result<(bool, Expr<'a>), SiftError> {
    let Some(call) = clause.and_then(PgRef::cast::<sys::OpExpr>) else {
        return Ok((false, None));
    };
    let (opno, opfuncid) = (u64::from(call.opno()), u64::from(call.opfuncid()));
    let inputcollid = u64::from(call.inputcollid());
    let args = call.args();
    if args.len() != 2 {
        return Ok((false, None));
    }
    let chk = backend::sift_range::text_operator(opno, opfuncid, inputcollid)?;
    let name_p = chk.name.cast::<c_char>();
    let bytes_eq = chk.bytes_equal != 0;
    if name_p.is_null() || !bytes_eq {
        return Ok((false, None));
    }
    let name_s = unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or("");
    let kind = text_qual_op_classify(name_s);
    if kind == 0 {
        return Ok((false, None));
    }
    let left = args.get(0).and_then(exprs::unrelabeled);
    let right = args.get(1).and_then(exprs::unrelabeled);
    let (Some(var), Some(text)) = (left.and_then(PgRef::cast::<sys::Var>), right.and_then(PgRef::cast::<sys::Const>))
    else {
        return Ok((false, None));
    };
    if text.constisnull() || text.consttype() != TEXTOID {
        return Ok((false, None));
    }
    let vartype = var.vartype();
    let bt = backend::sift_range::base_type(vartype.into())? as u32;
    if var.varno() as u32 != relid
        || var.varlevelsup() != 0
        || var.varattno() <= 0
        || (bt != TEXTOID && bt != VARCHAROID)
    {
        return Ok((false, left));
    }
    use sift_pg_base::pg::McxtOps as _;
    let cx = unsafe { sift_pg_base::pg::context(ptr::null_mut()) };
    let bytes = backend::run::literal_bytes(cx, text)?;
    if kind == 1 || kind == 2 {
        query::node_fields::write_text_qual(q, bytes, if kind == 2 { 2 } else { 0 }, 0);
        return Ok((true, left));
    }
    let pat = cx.alloc_zeroed_slice::<u8>(bytes.len().max(1))?;
    let mut pat_len = 0u32;
    let shape = unsafe {
        let shape = sift_like_parse(bytes.as_ptr(), bytes.len() as u32, pat.as_mut_ptr(), &raw mut pat_len) as u32;
        query::node_fields::write_text_qual(
            q,
            &pat[..pat_len as usize],
            1 | if kind == 4 { 2 } else { 0 },
            shape as u64,
        );
        let tq = query::node_fields::text_qual_info(q);
        if let Some(slot) = tq.needle.cast::<sift_pg_core::shred::CSiftLikeNeedle>().as_mut() {
            *slot = *SiftLikeNeedle::from_raw(pat.as_ptr(), pat_len, false).as_abi();
        }
        shape
    };
    Ok((shape != SIFT_LIKE_OTHER, left))
}
pub(super) fn oldest_memo_slot<'a>(
    ring: impl ExactSizeIterator<Item = query::node_fields::ScopeMemoEntry<'a>>,
) -> Result<Option<query::node_fields::ScopeMemoEntry<'a>>, SiftError> {
    let mut slots = Vec::with_capacity(ring.len());
    let mut pop = Vec::with_capacity(ring.len());
    let mut xact = Vec::with_capacity(ring.len());
    let mut ticks = Vec::with_capacity(ring.len());
    for slot in ring {
        pop.push(slot.context.is_some());
        xact.push(slot.context.is_some() && query::node_fields::used_in_transaction(slot.used)?);
        ticks.push(slot.used);
        slots.push(slot);
    }
    Ok(memo_ring_oldest_idx(&pop, &xact, &ticks).map(|i| slots.swap_remove(i)))
}
pub fn scope_memo_register_rs(registered: &mut bool, kind: NodeOpt<'_>) -> Result<(), SiftError> {
    if *registered {
        return Ok(());
    }
    backend::run::path_properties::register_cache(kind)?;
    *registered = true;
    Ok(())
}
