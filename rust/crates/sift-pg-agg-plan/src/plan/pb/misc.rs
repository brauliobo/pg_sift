use super::PB_TAG_AGGREF as TAG_AGGREF;
use super::backend;
use super::backend::query;
use super::{
    TAG_SUBSCR, bms_membership, list_len, list_nth, node_tag, pg_copy_object, pg_equal,
    pg_expr_walk, pg_lappend, pg_palloc,
};
use crate::hooks::{sift_like_needle_borrow, sift_like_parse, sift_like_shape_holds};
use crate::plan::consts::F_ARRAY_AGG_ANYNONARRAY_WORD as F_ARRAY_AGG_ANYNONARRAY;
use crate::plan::consts::RTE_RELATION_WORD as RTE_RELATION;
use crate::plan::consts::{
    AGGKIND_NORMAL, BMS_SINGLETON, CMD_SELECT, RELOPT_BASEREL, RELOPT_OTHER_MEMBER_REL, TAG_CONST,
    TAG_OPEXPR, TAG_VAR,
};
use crate::plan::host::pg;
use core::ffi::{CStr, c_char};
use core::{ptr, slice};
use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_abi::handles::Aggref;
use sift_abi::pg::{INT4OID, TEXTOID, VARCHAROID};
use sift_host::SiftError;
use sift_pg_core::shred::SiftLikeShape;
use sift_plan_ir::text_qual_op_classify;
use sift_planner::{cut_decode, cut_encode, hybrid_par_scale, hybrid_par_shape_ok};
use sift_scope_plan::memo_ring_oldest_idx;
const SIFT_CUT_NONE: u32 = 0;
const SIFT_CUT_ROWS: u32 = 1;
use sift_pg_base::abi::consts::SIFT_CUT_RANK;
const SIFT_CUT_MAX: i32 = i32::MAX >> 3;
use crate::plan::consts::RELKIND_RELATION_WORD as RELKIND_RELATION;
use crate::plan::consts::SIFT_LIKE_OTHER;
/// C-ABI mirror of `SiftCut` (`src/agg/order/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCut {
    pub kind: u32,
    pub n: i32,
}
pub fn cut_of_rs(a: *const sift_abi::PgNode) -> CSiftCut {
    let ai = query::tail::aggref_info(a.cast_mut().cast());
    let (kind, n) = cut_decode(ai.location as i32);
    CSiftCut { kind, n }
}
pub fn cut_mark_rs(a: *mut sift_abi::PgNode, cut: CSiftCut) {
    let _ai = query::tail::aggref_set_loc(a, cut_encode(cut.kind, cut.n) as i64);
}
pub extern "C" fn sift_agg_cut_of(a: *const sift_abi::handles::Aggref) -> CSiftCut {
    cut_of_rs(a.cast())
}
pub extern "C" fn sift_agg_cut_mark(a: *mut Aggref, cut: CSiftCut) {
    cut_mark_rs(a.cast(), cut);
}
fn cuttable(a: *const sift_abi::PgNode) -> bool {
    let ai = query::tail::aggref_info(a.cast_mut().cast());
    let aggfnoid = ai.function;
    let aggkind = ai.kind;
    let agglevelsup = ai.levelsup;
    let aggorder = ai.order;
    let aggdistinct = ai.distinct;
    let (ck, _) = cut_decode(ai.location as i32);
    aggfnoid == F_ARRAY_AGG_ANYNONARRAY
        && aggkind == AGGKIND_NORMAL
        && agglevelsup == 0
        && !aggorder.is_null()
        && aggdistinct.is_null()
        && ck == SIFT_CUT_NONE
}
fn bound_of(e: *const sift_abi::PgNode) -> i32 {
    if e.is_null() || node_tag(e.cast()) != TAG_CONST {
        return 0;
    }
    let ci = query::const_info(e.cast_mut().cast());
    let consttype = ci.typid as u32;
    let isnull = ci.is_null != 0;
    if consttype == INT4OID && !isnull {
        ci.integer as i32
    } else {
        0
    }
}
fn first_n(s: *const sift_abi::handles::SubscriptingRef) -> i32 {
    let si = query::tail::subscr_info(s.cast_mut().cast());
    let refassgnexpr = si.assignment;
    let refupper = si.upper;
    let reflower = si.lower;
    if !refassgnexpr.is_null() || list_len(refupper.cast()) != 1 {
        return 0;
    }
    if !reflower.is_null() {
        if list_len(reflower.cast()) != 1 {
            return 0;
        }
        let lo = list_nth(reflower.cast(), 0);
        if !lo.is_null() && bound_of(lo.cast()) != 1 {
            return 0;
        }
    }
    bound_of(list_nth(refupper.cast(), 0).cast()).max(0)
}
fn uses_walk(
    node: *mut sift_abi::PgNode,
    uses: &mut Vec<(*mut sift_abi::PgNode, i32)>,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let tag = node_tag(node.cast());
    if tag == TAG_SUBSCR {
        let si = query::tail::subscr_info(node.cast());
        let refexpr = si.expr;
        if node_tag(refexpr.cast()) == TAG_AGGREF && cuttable(refexpr.cast()) {
            uses.push((refexpr.cast(), first_n(node.cast())));
            return Ok(false);
        }
    }
    if tag == TAG_AGGREF {
        uses.push((node.cast(), 0));
        return Ok(false);
    }
    pg_expr_walk(node.cast(), &mut |child| uses_walk(child.cast(), uses))
}
fn cut_rows(
    uses: &[(*mut sift_abi::PgNode, i32)],
    a: *const sift_abi::PgNode,
) -> Result<i32, SiftError> {
    let mut n = 0i32;
    for &(ua, un) in uses {
        if pg_equal(ua, a)? {
            if un == 0 || !cuttable(ua) {
                return Ok(0);
            }
            n = n.max(un);
        }
    }
    Ok(n)
}
pub fn cut_find_rs(
    cuts: *mut sift_abi::PgList,
    a: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    for i in 0..list_len(cuts.cast_const().cast()) {
        let c = list_nth(cuts.cast_const().cast(), i);
        if pg_equal(c, a)? {
            return Ok(c);
        }
    }
    Ok(a)
}
pub fn slice_cuts_rs(
    exprs: *mut sift_abi::PgList,
    having: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut uses: Vec<(*mut sift_abi::PgNode, i32)> = Vec::new();
    let _ = uses_walk(exprs.cast(), &mut uses)?;
    let _ = uses_walk(having.cast(), &mut uses)?;
    let mut cuts: *mut sift_abi::PgNode = ptr::null_mut();
    for &(ua, _) in &uses {
        let n = cut_rows(&uses, ua)?;
        if n == 0 || n > SIFT_CUT_MAX || cut_find_rs(cuts.cast(), ua)? != ua {
            continue;
        }
        let copy = pg_copy_object(ua.cast())?;
        cut_mark_rs(
            copy,
            CSiftCut {
                kind: SIFT_CUT_ROWS,
                n,
            },
        );
        cuts = pg_lappend(cuts, copy)?;
    }
    Ok(cuts)
}
pub fn cut_desc_rs(buf: *mut u8, a: *const sift_abi::PgNode) -> Result<(), SiftError> {
    let cut = cut_of_rs(a);
    let s = if cut.kind == SIFT_CUT_ROWS {
        format!("[1:{}]", cut.n)
    } else if cut.kind != SIFT_CUT_NONE {
        let lbl = if cut.kind == SIFT_CUT_RANK {
            "rank"
        } else {
            "dense_rank"
        };
        format!("[{lbl} <= {}]", cut.n)
    } else {
        return Ok(());
    };
    backend::run::append_bytes(buf.cast(), s.as_bytes())
}
pub fn hybrid_par_shape_ok_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut sift_abi::PgNode,
    for_agg: bool,
) -> Result<bool, SiftError> {
    let gf = query::guc_flags();
    let enable_scan = (gf.flags & (1 << 2)) != 0;
    let fmt_ver = gf.format_version;
    let rti = query::rte_info(rte.cast());
    let ri = query::rel_info(rel.cast());
    let pi = query::planner_info(root);
    let qi = query::query_info(pi.parse.cast());
    let secured = backend::run::path_properties::secured(root.cast(), rel)?;
    let (rtekind, relkind, inh, tablesample, security_quals) = (
        rti.kind,
        rti.relkind,
        (rti.flags & 1) != 0,
        rti.sample,
        rti.security_quals,
    );
    let (reloptkind, lateral_relids, indexlist) = (ri.kind, ri.lateral_relids, ri.indexes);
    let (all_baserels, row_marks, cmd_type) = (pi.base_rels, pi.row_marks, qi.command);
    let base_ok = enable_scan
        && rtekind == RTE_RELATION
        && relkind == RELKIND_RELATION
        && !inh
        && tablesample.is_null()
        && security_quals.is_null()
        && lateral_relids.is_null()
        && !indexlist.is_null()
        && cmd_type == CMD_SELECT
        && row_marks.is_null()
        && !secured;
    Ok(hybrid_par_shape_ok(
        base_ok,
        for_agg,
        reloptkind == RELOPT_BASEREL,
        reloptkind == RELOPT_OTHER_MEMBER_REL,
        bms_membership(all_baserels) == BMS_SINGLETON,
        fmt_ver >= u64::from(SIFT_F2_FMT_2_1),
    ))
}
#[derive(Debug)]
pub struct HybridParCanParallelRsArgs {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub rel: *mut sift_abi::HostRelOptInfo,
    pub disjunct: bool,
    pub ranked: bool,
    pub k: i64,
    pub keyset: *mut sift_abi::PgNode,
    pub queries: *mut sift_abi::PgList,
    pub quals: *mut sift_abi::PgList,
    pub clauses: *mut sift_abi::PgList,
}
pub fn hybrid_par_can_parallel_rs(
    HybridParCanParallelRsArgs {
        root,
        rel,
        disjunct,
        ranked,
        k,
        keyset,
        queries,
        quals,
        clauses,
    }: HybridParCanParallelRsArgs,
) -> Result<bool, SiftError> {
    let gf = query::guc_flags();
    if gf.format_version < u64::from(SIFT_F2_FMT_2_1)
        || disjunct
        || ranked
        || k > 0
        || !keyset.is_null()
    {
        return Ok(false);
    }
    let pi = query::planner_info(root);
    let par_mode_ok = (pi.parallel_ok & 1) != 0;
    let ri = query::rel_info(rel.cast());
    let consider_par = (ri.parallel & 1) != 0;
    let reltarget_exprs = ri.target_exprs;
    if !par_mode_ok || !consider_par {
        return Ok(false);
    }
    let has_score = backend::run::path_properties::has_score(root.cast(), rel)?;
    if has_score {
        return Ok(false);
    }
    Ok((pg::parallel_safe(root.cast(), queries.cast())? != 0)
        && (pg::parallel_safe(root.cast(), quals.cast())? != 0)
        && (pg::parallel_safe(root.cast(), clauses.cast())? != 0)
        && (pg::parallel_safe(root.cast(), reltarget_exprs.cast())? != 0))
}
pub fn hybrid_par_add_partial_rs(
    _root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    text_ix: *mut sift_abi::PgNode,
    serial: *const sift_abi::PgNode,
    cost: f64,
    rows: f64,
) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let max_par = gf.max_workers as i32;
    let leader_part = (gf.flags & (1 << 7)) != 0;
    let ri = query::rel_info(rel.cast());
    let consider_par = (ri.parallel & 1) != 0;
    if max_par <= 0 || !consider_par {
        return Ok(());
    }
    let nworkers = backend::run::path_properties::parallel_workers(rel, text_ix.cast(), max_par)?;
    if nworkers <= 0 {
        return Ok(());
    }
    let (srows, sstart, stotal) = hybrid_par_scale(nworkers, leader_part, cost, rows);
    backend::run::path_properties::partial_path(
        rel,
        serial.cast_mut(),
        nworkers,
        srows,
        sstart,
        stotal,
    )
}
pub fn text_qual_holds_rs(q: *const sift_abi::PgNode, p: *const u8, len: u32) -> bool {
    unsafe {
        let tq = query::node_fields::text_qual_info(q.cast_mut());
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
            sift_like_shape_holds(shape_enum, needle.cast(), p, len)
        } else if len != qlen {
            false
        } else if len == 0 {
            true
        } else {
            slice::from_raw_parts(p, len as usize) == slice::from_raw_parts(qbytes, len as usize)
        };
        hit != negate
    }
}
pub unsafe fn sift_text_qual_holds(
    q: *const sift_abi::handles::SiftTextQual,
    p: *const u8,
    len: u32,
) -> bool {
    text_qual_holds_rs(q.cast(), p, len)
}
pub fn text_qual_of_rs(
    clause: *const sift_abi::PgNode,
    relid: u32,
    q: *mut sift_abi::PgNode,
    col_out: *mut *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if node_tag(clause.cast()) != TAG_OPEXPR {
        return Ok(false);
    }
    let oi = query::tail::op_func_info(clause.cast_mut().cast());
    let opno = oi.op_or_result_type;
    let opfuncid = oi.function;
    let inputcollid = oi.collation;
    let args = oi.args;
    if list_len(args.cast()) != 2 {
        return Ok(false);
    }
    let chk = backend::sift_range::text_operator(opno, opfuncid, inputcollid)?;
    let name_p = chk.name.cast::<c_char>();
    let bytes_eq = chk.bytes_equal != 0;
    if name_p.is_null() || !bytes_eq {
        return Ok(false);
    }
    let name_s = unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or("");
    let kind = text_qual_op_classify(name_s);
    if kind == 0 {
        return Ok(false);
    }
    let strip =
        backend::sift_range::strip_operands(list_nth(args.cast(), 0), list_nth(args.cast(), 1))?;
    let l = strip.left;
    let r = strip.right;
    if l.is_null()
        || r.is_null()
        || node_tag(l.cast()) != TAG_VAR
        || node_tag(r.cast()) != TAG_CONST
    {
        return Ok(false);
    }
    let ci = query::const_info(r.cast());
    if ci.is_null != 0 || (ci.typid as u32) != TEXTOID {
        return Ok(false);
    }
    let vi = query::var_info(l.cast());
    let varno = vi.varno as u32;
    let vartype = vi.typid as u32;
    let varlevelsup = vi.levelsup;
    let varattno = vi.attno as i16;
    unsafe { *col_out = l };
    let bt_a = backend::sift_range::base_type(vartype as u64)?;
    let bt = bt_a as u32;
    if varno != relid || varlevelsup != 0 || varattno <= 0 || (bt != TEXTOID && bt != VARCHAROID) {
        return Ok(false);
    }
    let (lit_bytes, lit_len) = backend::run::tail::literal_bytes(r)?;
    if kind == 1 || kind == 2 {
        query::node_fields::write_text_qual(
            q,
            lit_bytes.cast(),
            if kind == 2 { 2 } else { 0 },
            0,
            lit_len as u64,
        );
        return Ok(true);
    }
    let pat = pg_palloc((lit_len as usize).max(1), false)?.cast::<u8>();
    let mut pat_len = 0u32;
    let shape = unsafe { sift_like_parse(lit_bytes, lit_len, pat, &raw mut pat_len) } as u32;
    query::node_fields::write_text_qual(
        q,
        pat.cast(),
        1 | if kind == 4 { 2 } else { 0 },
        shape as u64,
        pat_len as u64,
    );
    let tq = query::node_fields::text_qual_info(q);
    unsafe { sift_like_needle_borrow(tq.needle.cast(), pat, pat_len, false) };
    Ok(shape != SIFT_LIKE_OTHER)
}
fn oldest_memo_slot(
    ring_ptr: *const sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, usize), SiftError> {
    unsafe {
        let (base, stride, n) = query::node_fields::memo_ring(ring_ptr.cast_mut());
        let base = base.cast::<u8>();
        let mut pop = Vec::with_capacity(n);
        let mut xact = Vec::with_capacity(n);
        let mut ticks = Vec::with_capacity(n);
        for i in 0..n {
            let slot = (base.add(i * stride)).cast::<u8>();
            let (context, used) = query::node_fields::memo_slot(slot.cast());
            let is_pop = !context.is_null();
            pop.push(is_pop);
            xact.push(is_pop && query::node_fields::used_in_transaction(used)?);
            ticks.push(used);
        }
        if let Some(i) = memo_ring_oldest_idx(&pop, &xact, &ticks) {
            Ok(((base.add(i * stride)).cast(), stride))
        } else {
            Ok((ptr::null_mut(), stride))
        }
    }
}
pub fn scope_memo_publish_rs(
    slot: *mut sift_abi::HostSlot,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<bool, SiftError> {
    let matches = backend::run::path_properties::memo_matches(slot.cast(), cx.cast())?;
    Ok(matches)
}
pub fn scope_memo_oldest_rs(ctx: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let (slot, _) = oldest_memo_slot(ctx)?;
    if slot.is_null() {
        return Ok(u64::MAX);
    }
    let (_, used) = query::node_fields::memo_slot(slot.cast());
    Ok(used)
}
pub fn scope_memo_evict_oldest_rs(ctx: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let (slot, stride) = oldest_memo_slot(ctx)?;
    if slot.is_null() {
        return Ok(false);
    }
    let (context, _) = query::node_fields::memo_slot(slot.cast());
    backend::run::path_properties::clear_memo(context.cast(), slot.cast(), stride)?;
    Ok(true)
}
pub fn scope_memo_register_rs(
    registered: *mut bool,
    kind: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    if unsafe { *registered } {
        return Ok(());
    }
    backend::run::path_properties::register_cache(kind.cast_mut())?;
    unsafe { *registered = true };
    Ok(())
}
