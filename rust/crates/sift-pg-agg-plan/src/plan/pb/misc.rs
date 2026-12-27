//! Replaces `src/host_pg/plan_bridge_misc.c`:
//! order slice cuts, hybrid parallel planning, byte-level text quals,
//! scope memo ring helpers, plan & arm identity helpers, date-shift helpers,
//! and window-subquery CTE reader primitives.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{pb_op_run, pb_op1, pb_op2};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_abi::pg::{INT4OID, TEXTOID, VARCHAROID};

use sift_host::SiftError;
use sift_plan_ir::text_qual_op_classify;
use sift_planner::{cut_decode, cut_encode, hybrid_par_scale, hybrid_par_shape_ok};
use sift_scope_plan::memo_ring_oldest_idx;

use crate::hooks::{sift_like_needle_borrow, sift_like_parse, sift_like_shape_holds};
use sift_pg_core::shred::SiftLikeShape;

use super::{
    PB_TAG_AGGREF as TAG_AGGREF, SiftPbLeafArgs, TAG_SUBSCR, bms_membership, list_len, list_nth,
    node_tag, pg_copy_object, pg_equal, pg_expr_walk, pg_lappend, pg_palloc,
};
use crate::plan::consts::{TAG_CONST, TAG_OPEXPR, TAG_VAR};

use crate::plan::consts::F_ARRAY_AGG_ANYNONARRAY_WORD as F_ARRAY_AGG_ANYNONARRAY;
use crate::plan::consts::{
    AGGKIND_NORMAL, BMS_SINGLETON, CMD_SELECT, RELOPT_BASEREL, RELOPT_OTHER_MEMBER_REL,
    RTE_RELATION_WORD as RTE_RELATION,
};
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

// ============================================================================
// 1. Order Cuts (`agg/order/ffi.h`)
// ============================================================================

pub fn cut_of_rs(a: *const c_void) -> CSiftCut {
    let ai = query::tail::aggref_info(a.cast_mut());
    let (kind, n) = cut_decode(ai.location as i32);
    CSiftCut { kind, n }
}

pub fn cut_mark_rs(a: *mut c_void, cut: CSiftCut) {
    let _ai = query::tail::aggref_set_loc(a, cut_encode(cut.kind, cut.n) as i64);
}

/// Direct C-ABI replacement for `sift_agg_cut_of`.
pub extern "C" fn sift_agg_cut_of(a: *const c_void) -> CSiftCut {
    cut_of_rs(a)
}

/// Direct C-ABI replacement for `sift_agg_cut_mark`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_cut_mark(a: *mut c_void, cut: CSiftCut) {
    cut_mark_rs(a, cut);
}

fn cuttable(a: *const c_void) -> bool {
    let ai = query::tail::aggref_info(a.cast_mut());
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

fn bound_of(e: *const c_void) -> i32 {
    if e.is_null() || node_tag(e) != TAG_CONST {
        return 0;
    }
    let ci = query::const_info(e.cast_mut());
    let consttype = ci.typid as u32;
    let isnull = ci.is_null != 0;
    if consttype == INT4OID && !isnull {
        ci.integer as i32
    } else {
        0
    }
}

fn first_n(s: *const c_void) -> i32 {
    let si = query::tail::subscr_info(s.cast_mut());
    let refassgnexpr = si.assignment;
    let refupper = si.upper;
    let reflower = si.lower;
    if !refassgnexpr.is_null() || list_len(refupper) != 1 {
        return 0;
    }
    if !reflower.is_null() {
        if list_len(reflower) != 1 {
            return 0;
        }
        let lo = list_nth(reflower, 0);
        if !lo.is_null() && bound_of(lo) != 1 {
            return 0;
        }
    }
    bound_of(list_nth(refupper, 0)).max(0)
}

fn uses_walk(node: *mut c_void, uses: &mut Vec<(*mut c_void, i32)>) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let tag = node_tag(node);
    if tag == TAG_SUBSCR {
        let si = query::tail::subscr_info(node);
        let refexpr = si.expr;
        if node_tag(refexpr) == TAG_AGGREF && cuttable(refexpr) {
            uses.push((refexpr, first_n(node)));
            return Ok(false);
        }
    }
    if tag == TAG_AGGREF {
        uses.push((node, 0));
        return Ok(false);
    }
    pg_expr_walk(node, &mut |child| uses_walk(child, uses))
}

fn cut_rows(uses: &[(*mut c_void, i32)], a: *const c_void) -> Result<i32, SiftError> {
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

pub fn cut_find_rs(cuts: *mut c_void, a: *mut c_void) -> Result<*mut c_void, SiftError> {
    for i in 0..list_len(cuts) {
        let c = list_nth(cuts, i);
        if pg_equal(c, a)? {
            return Ok(c);
        }
    }
    Ok(a)
}

pub fn slice_cuts_rs(exprs: *mut c_void, having: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut uses: Vec<(*mut c_void, i32)> = Vec::new();
    let _ = uses_walk(exprs, &mut uses)?;
    let _ = uses_walk(having, &mut uses)?;
    let mut cuts: *mut c_void = ptr::null_mut();
    for &(ua, _) in &uses {
        let n = cut_rows(&uses, ua)?;
        if n == 0 || n > SIFT_CUT_MAX || cut_find_rs(cuts, ua)? != ua {
            continue;
        }
        let copy = pg_copy_object(ua)?;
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

pub fn cut_desc_rs(buf: *mut c_void, a: *const c_void) -> Result<(), SiftError> {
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
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1; // appendBinaryStringInfo(buf, s, len)
    sa.p[0] = buf;
    sa.p[1] = s.as_ptr().cast_mut().cast();
    sa.u[1] = s.len() as u64;
    backend::core_ops::str(&mut sa)
}

// ============================================================================
// 2. Hybrid Parallel Scan Planner
// ============================================================================

pub fn hybrid_par_shape_ok_rs(
    root: *mut c_void,
    rel: *mut c_void,
    rte: *mut c_void,
    for_agg: bool,
) -> Result<bool, SiftError> {
    let gf = query::guc_flags();
    let enable_scan = (gf.flags & (1 << 2)) != 0;
    let fmt_ver = gf.format_version;

    let rti = query::rte_info(rte);
    let ri = query::rel_info(rel);
    let pi = query::planner_info(root);
    let qi = query::query_info(pi.parse);
    let secured = pb_op2(backend::core_ops::path_properties::hybrid_par, 0, root, rel)?.u[0] != 0;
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

#[allow(clippy::too_many_arguments)]
pub fn hybrid_par_can_parallel_rs(
    root: *mut c_void,
    rel: *mut c_void,
    disjunct: bool,
    ranked: bool,
    k: i64,
    keyset: *mut c_void,
    queries: *mut c_void,
    quals: *mut c_void,
    clauses: *mut c_void,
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
    let ri = query::rel_info(rel);
    let consider_par = (ri.parallel & 1) != 0;
    let reltarget_exprs = ri.target_exprs;
    if !par_mode_ok || !consider_par {
        return Ok(false);
    }
    let se = pb_op2(backend::core_ops::path_properties::hybrid_par, 1, root, rel)?;
    if se.u[0] != 0 {
        return Ok(false);
    }
    Ok((pg_leaf::parallel_safe(root, queries)? != 0)
        && (pg_leaf::parallel_safe(root, quals)? != 0)
        && (pg_leaf::parallel_safe(root, clauses)? != 0)
        && (pg_leaf::parallel_safe(root, reltarget_exprs)? != 0))
}

pub fn hybrid_par_add_partial_rs(
    _root: *mut c_void,
    rel: *mut c_void,
    text_ix: *mut c_void,
    serial: *const c_void,
    cost: f64,
    rows: f64,
) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let max_par = gf.max_workers as i32;
    let leader_part = (gf.flags & (1 << 7)) != 0;
    let ri = query::rel_info(rel);
    let consider_par = (ri.parallel & 1) != 0;
    if max_par <= 0 || !consider_par {
        return Ok(());
    }
    let mut cw = SiftPbLeafArgs::default();
    cw.u[0] = 2; // compute_parallel_worker(rel, -1, Max(text->pages, rel->pages), max_par)
    cw.p[0] = rel;
    cw.p[1] = text_ix;
    cw.i[0] = max_par as i64;
    backend::core_ops::path_properties::hybrid_par(&mut cw)?;
    let nworkers = cw.i[0] as i32;
    if nworkers <= 0 {
        return Ok(());
    }
    let (srows, sstart, stotal) = hybrid_par_scale(nworkers, leader_part, cost, rows);
    let mut ap = SiftPbLeafArgs::default();
    ap.u[0] = 3; // makeNode(CustomPath) + copy serial + set parallel fields + add_partial_path
    ap.p[0] = rel;
    ap.p[1] = serial.cast_mut();
    ap.i[0] = nworkers as i64;
    ap.d[0] = srows;
    ap.d[1] = sstart;
    ap.d[2] = stotal;
    backend::core_ops::path_properties::hybrid_par(&mut ap)
}

// ============================================================================
// 3. Byte-Level Text Quals (`agg/ffi.h`)
// ============================================================================

/// C-ABI mirror of `SiftTextQual` (`src/agg/ffi.h`) read via leaf query / direct fields.
pub fn text_qual_holds_rs(q: *const c_void, p: *const u8, len: u32) -> bool {
    let tq = query::node_fields::text_qual_info(q.cast_mut());
    let like = (tq.flags & 1) != 0;
    let negate = (tq.flags & 2) != 0;
    let shape = tq.shape as u32;
    let qlen = tq.len as u32;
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
        // SAFETY: `needle` and `p` are valid for `len` bytes.
        unsafe { sift_like_shape_holds(shape_enum, needle.cast(), p, len) }
    } else if len != qlen {
        false
    } else if len == 0 {
        true
    } else {
        // SAFETY: `p` and `qbytes` hold `len` readable bytes.
        unsafe {
            slice::from_raw_parts(p, len as usize) == slice::from_raw_parts(qbytes, len as usize)
        }
    };
    hit != negate
}

/// Direct C-ABI replacement for `sift_text_qual_holds`.
///
/// # Safety
/// `q` must be a valid `SiftTextQual *`; `p` must hold `len` readable bytes.
pub unsafe extern "C" fn sift_text_qual_holds(q: *const c_void, p: *const u8, len: u32) -> bool {
    text_qual_holds_rs(q, p, len)
}

pub fn text_qual_of_rs(
    clause: *const c_void,
    relid: u32,
    q: *mut c_void,
    col_out: *mut *const c_void,
) -> Result<bool, SiftError> {
    if node_tag(clause) != TAG_OPEXPR {
        return Ok(false);
    }
    let oi = query::tail::op_func_info(clause.cast_mut());
    let opno = oi.op_or_result_type;
    let opfuncid = oi.function;
    let inputcollid = oi.collation;
    let args = oi.args;
    if list_len(args) != 2 {
        return Ok(false);
    }
    let chk = pb_op_run(
        backend::sift_range::op_sift_call,
        SiftPbLeafArgs::default().with_u(&[4, opno, opfuncid, inputcollid]),
    )?;
    let name_p = chk.p[0].cast::<c_char>();
    let bytes_eq = chk.u[0] != 0;
    if name_p.is_null() || !bytes_eq {
        return Ok(false);
    }
    // SAFETY: `name_p` is NUL-terminated.
    let name_s = unsafe { CStr::from_ptr(name_p) }.to_str().unwrap_or("");
    let kind = text_qual_op_classify(name_s);
    if kind == 0 {
        return Ok(false);
    }
    let strip = pb_op2(
        backend::sift_range::op_sift_call,
        5,
        list_nth(args, 0),
        list_nth(args, 1),
    )?;
    let l = strip.p[0];
    let r = strip.p[1];
    if l.is_null() || r.is_null() || node_tag(l) != TAG_VAR || node_tag(r) != TAG_CONST {
        return Ok(false);
    }
    let ci = query::const_info(r);
    if ci.is_null != 0 || (ci.typid as u32) != TEXTOID {
        return Ok(false);
    }
    let vi = query::var_info(l);
    let varno = vi.varno as u32;
    let vartype = vi.typid as u32;
    let varlevelsup = vi.levelsup;
    let varattno = vi.attno as i16;
    // SAFETY: caller provides writable `col_out`.
    unsafe { *col_out = l };
    let mut bt_a = SiftPbLeafArgs::default();
    bt_a.u[0] = 6; // sift_base_type(vartype)
    bt_a.u[1] = vartype as u64;
    backend::sift_range::op_sift_call(&mut bt_a)?;
    let bt = bt_a.u[0] as u32;
    if varno != relid || varlevelsup != 0 || varattno <= 0 || (bt != TEXTOID && bt != VARCHAROID) {
        return Ok(false);
    }
    // Extract literal bytes via DatumGetTextPP + palloc copy
    let lit = pb_op1(backend::core_ops::tail::datum_op, 0, r)?;
    let lit_bytes = lit.p[0].cast::<u8>();
    let lit_len = lit.u[0] as u32;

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
    // SAFETY: `lit_bytes` and `pat` have at least `lit_len` bytes.
    let shape = unsafe { sift_like_parse(lit_bytes, lit_len, pat, &raw mut pat_len) } as u32;
    query::node_fields::write_text_qual(
        q,
        pat.cast(),
        1 | if kind == 4 { 2 } else { 0 },
        shape as u64,
        pat_len as u64,
    );
    let tq = query::node_fields::text_qual_info(q);
    // SAFETY: `tq.needle` points to `q->needle`, `pat` holds `pat_len` bytes.
    unsafe { sift_like_needle_borrow(tq.needle.cast(), pat, pat_len, false) };
    Ok(shape != SIFT_LIKE_OTHER)
}

// ============================================================================
// 4. Scope Memo Ring (`col/scope/ffi.h`)
// ============================================================================

fn oldest_memo_slot(ring_ptr: *const c_void) -> Result<(*mut c_void, usize), SiftError> {
    let (base, stride, n) = query::node_fields::memo_ring(ring_ptr.cast_mut());
    let base = base.cast::<u8>();
    let mut pop = Vec::with_capacity(n);
    let mut xact = Vec::with_capacity(n);
    let mut ticks = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: `base + i * stride` is a valid `SiftScopeMemoSlot`.
        let slot = unsafe { base.add(i * stride) }.cast::<c_void>();
        let (context, used) = query::node_fields::memo_slot(slot);
        let is_pop = !context.is_null();
        pop.push(is_pop);
        xact.push(is_pop && query::node_fields::used_in_transaction(used)?);
        ticks.push(used);
    }
    if let Some(i) = memo_ring_oldest_idx(&pop, &xact, &ticks) {
        // SAFETY: `0 <= i < n`.
        Ok((unsafe { base.add(i * stride) }.cast(), stride))
    } else {
        Ok((ptr::null_mut(), stride))
    }
}

pub fn scope_memo_publish_rs(slot: *mut c_void, cx: *mut c_void) -> Result<bool, SiftError> {
    let a = pb_op2(
        backend::core_ops::path_properties::scope_memo_pg,
        12,
        slot,
        cx,
    )?;
    Ok(a.u[0] != 0)
}

pub fn scope_memo_oldest_rs(ctx: *mut c_void) -> Result<u64, SiftError> {
    let (slot, _) = oldest_memo_slot(ctx)?;
    if slot.is_null() {
        return Ok(u64::MAX);
    }
    let (_, used) = query::node_fields::memo_slot(slot);
    Ok(used)
}

pub fn scope_memo_evict_oldest_rs(ctx: *mut c_void) -> Result<bool, SiftError> {
    let (slot, stride) = oldest_memo_slot(ctx)?;
    if slot.is_null() {
        return Ok(false);
    }
    let (context, _) = query::node_fields::memo_slot(slot);
    let mut ea = SiftPbLeafArgs::default();
    ea.u[0] = 13; // sift_cache_delete_context(cx) + memset(slot, 0, stride)
    ea.p[0] = context;
    ea.p[1] = slot;
    ea.u[1] = stride as u64;
    backend::core_ops::path_properties::scope_memo_pg(&mut ea)?;
    Ok(true)
}

pub fn scope_memo_register_rs(registered: *mut bool, kind: *const c_void) -> Result<(), SiftError> {
    // SAFETY: caller passes valid `registered` bool pointer.
    if unsafe { *registered } {
        return Ok(());
    }
    let _ra = pb_op1(
        backend::core_ops::path_properties::scope_memo_pg,
        14,
        kind.cast_mut(),
    )?;
    // SAFETY: caller passes valid `registered` bool pointer.
    unsafe { *registered = true };
    Ok(())
}
