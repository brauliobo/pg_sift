//! Replaces `src/host_pg/plan_bridge_misc.c`:
//! order slice cuts, hybrid parallel planning, byte-level text quals,
//! scope memo ring helpers, plan & arm identity helpers, date-shift helpers,
//! and window-subquery CTE reader primitives.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_abi::pg::{DATEOID, INT4OID, TEXTOID, VARCHAROID};

use sift_host::SiftError;
use sift_plan_ir::{plan_arm_from_name, text_qual_op_classify};
use sift_planner::{cut_decode, cut_encode, hybrid_par_scale, hybrid_par_shape_ok};
use sift_scope_plan::memo_ring_oldest_idx;

use crate::agg2_planner_ffi::plan_tail_ops_ffi::sift_rs_pt_date_shift_place_keys;
use crate::flip6_planner::plan_tail_ffi::sift_rs_pt_run;
use crate::planner_ir_ffi::cte_window_ffi::sift_rs_cte_window_subquery_props;
use crate::shred::{
    SiftLikeShape, sift_like_needle_borrow, sift_like_parse, sift_like_shape_holds,
};

use super::{
    PB_CALL_CTE_WINDOW_SUBQ_PROPS, PB_CALL_CUT_DESC, PB_CALL_CUT_FIND,
    PB_CALL_HYBRID_PAR_ADD_PARTIAL, PB_CALL_HYBRID_PAR_CAN_PAR, PB_CALL_HYBRID_PAR_SHAPE_OK,
    PB_CALL_MAKE_DATE_PLI, PB_CALL_PLACE_DATE_SHIFT_KEY, PB_CALL_SCOPE_MEMO_EVICT,
    PB_CALL_SCOPE_MEMO_OLDEST, PB_CALL_SCOPE_MEMO_PUBLISH, PB_CALL_SCOPE_MEMO_REGISTER,
    PB_CALL_SLICE_CUTS, PB_CALL_TEXT_QUAL_OF, PB_CALL_UNION_DAY_SHIFTS, PBO_CAT_OID,
    PBO_DATE_SHIFT_EXT, PBO_DATUM_OP, PBO_EXPR_BUILD, PBO_EXPR_EXTRACT, PBO_HYBRID_PAR, PBO_MEM,
    PBO_PRED, PBO_SCOPE_MEMO_PG, PBO_SIFT_PLAN_CALL, PBO_STR, PBO_WIN_PG_OP, PBQ_AGGREF_INFO,
    PBQ_AGGREF_SET_LOC, PBQ_CATALOG_OIDS, PBQ_CONST_INFO, PBQ_GUC_FLAGS, PBQ_MEMO_SLOT_INFO,
    PBQ_OP_FUNC_INFO, PBQ_PLAN_EXTRA, PBQ_PLAN_INFO, PBQ_PLANNER_INFO, PBQ_PSTMT_INFO,
    PBQ_QUERY_INFO, PBQ_REL_INFO, PBQ_RTE_INFO, PBQ_SIFT_ID_CHECK, PBQ_SUBSCR_INFO,
    PBQ_TEXT_QUAL_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_AGG, TAG_AGGREF, TAG_APPEND,
    TAG_BITMAP_AND, TAG_BITMAP_OR, TAG_CONST, TAG_CUSTOM_SCAN, TAG_GATHER, TAG_GATHER_MERGE,
    TAG_GROUP, TAG_INCSORT, TAG_LIMIT, TAG_MATERIAL, TAG_MERGE_APPEND, TAG_OPEXPR, TAG_PROJECTSET,
    TAG_RESULT, TAG_SORT, TAG_SUBQUERY_SCAN, TAG_SUBSCR, TAG_UNIQUE, TAG_VAR, TAG_WINDOWAGG,
    bms_membership, list_len, list_nth, list_nth_oid, node_tag, pb_op, pb_q, pg_copy_object,
    pg_equal, pg_expr_walk, pg_lappend, pg_mcxt_delete, pg_mcxt_reset, pg_mcxt_switch, pg_palloc,
    pg_pred,
};

const F_ARRAY_AGG_ANYNONARRAY: u64 = 2335;
const AGGKIND_NORMAL: u64 = b'n' as u64;
const SIFT_CUT_NONE: u32 = 0;
const SIFT_CUT_ROWS: u32 = 1;
const SIFT_CUT_RANK: u32 = 2;
const SIFT_CUT_MAX: i32 = i32::MAX >> 3;
const SIFT_LIKE_OTHER: u32 = 0;
const RTE_RELATION: u64 = 0;
const RELKIND_RELATION: u64 = b'r' as u64;
const CMD_SELECT: u64 = 1;
const RELOPT_BASEREL: u64 = 0;
const RELOPT_OTHER_MEMBER_REL: u64 = 3;
const BMS_SINGLETON: u64 = 1;

/// C-ABI mirror of `SiftCut` (`src/agg/order/cut.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCut {
    pub kind: u32,
    pub n: i32,
}

// ============================================================================
// 1. Order Cuts (`agg/order/cut.h`)
// ============================================================================

pub(crate) fn cut_of_rs(a: *const c_void) -> CSiftCut {
    let ai = super::pb_q1(PBQ_AGGREF_INFO, a.cast_mut());
    let (kind, n) = cut_decode(ai.i[0] as i32);
    CSiftCut { kind, n }
}

pub(crate) fn cut_mark_rs(a: *mut c_void, cut: CSiftCut) {
    let ai = super::pb_q_i0(PBQ_AGGREF_SET_LOC, a, cut_encode(cut.kind, cut.n) as i64);
}

/// Direct C-ABI replacement for `sift_agg_cut_of`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_cut_of(a: *const c_void) -> CSiftCut {
    cut_of_rs(a)
}

/// Direct C-ABI replacement for `sift_agg_cut_mark`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_cut_mark(a: *mut c_void, cut: CSiftCut) {
    cut_mark_rs(a, cut);
}

fn cuttable(a: *const c_void) -> bool {
    let ai = super::pb_q1(PBQ_AGGREF_INFO, a.cast_mut());
    let aggfnoid = ai.u[0];
    let aggkind = ai.u[1];
    let agglevelsup = ai.u[2];
    let aggorder = ai.p[1];
    let aggdistinct = ai.p[2];
    let (ck, _) = cut_decode(ai.i[0] as i32);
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
    let ci = super::pb_q1(PBQ_CONST_INFO, e.cast_mut());
    let consttype = ci.u[0] as u32;
    let isnull = ci.u[1] != 0;
    if consttype == INT4OID && !isnull {
        ci.i[0] as i32
    } else {
        0
    }
}

fn first_n(s: *const c_void) -> i32 {
    let si = super::pb_q1(PBQ_SUBSCR_INFO, s.cast_mut());
    let refassgnexpr = si.p[1];
    let refupper = si.p[2];
    let reflower = si.p[3];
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
        let si = super::pb_q1(PBQ_SUBSCR_INFO, node);
        let refexpr = si.p[0];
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

pub(crate) fn cut_find_rs(cuts: *mut c_void, a: *mut c_void) -> Result<*mut c_void, SiftError> {
    for i in 0..list_len(cuts) {
        let c = list_nth(cuts, i);
        if pg_equal(c, a)? {
            return Ok(c);
        }
    }
    Ok(a)
}

pub(crate) fn slice_cuts_rs(
    exprs: *mut c_void,
    having: *mut c_void,
) -> Result<*mut c_void, SiftError> {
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

pub(crate) fn cut_desc_rs(buf: *mut c_void, a: *const c_void) -> Result<(), SiftError> {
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
    pb_op(PBO_STR, &mut sa)
}

// ============================================================================
// 2. Hybrid Parallel Scan Planner
// ============================================================================

pub(crate) fn hybrid_par_shape_ok_rs(
    root: *mut c_void,
    rel: *mut c_void,
    rte: *mut c_void,
    for_agg: bool,
) -> Result<bool, SiftError> {
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let enable_scan = (gf.u[0] & (1 << 2)) != 0;
    let fmt_ver = gf.u[1];

    let rti = super::pb_q1(PBQ_RTE_INFO, rte);
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let qi = super::pb_q1(PBQ_QUERY_INFO, pi.p[0]);
    let secured = super::pb_op2(PBO_HYBRID_PAR, 0, root, rel)?.u[0] != 0;
    let (rtekind, relkind, inh, tablesample, security_quals) =
        (rti.u[0], rti.u[1], (rti.u[2] & 1) != 0, rti.p[0], rti.p[1]);
    let (reloptkind, lateral_relids, indexlist) = (ri.u[0], ri.p[2], ri.p[4]);
    let (all_baserels, row_marks, cmd_type) = (pi.p[1], pi.p[3], qi.u[0]);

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
pub(crate) fn hybrid_par_can_parallel_rs(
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
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    if gf.u[1] < u64::from(SIFT_F2_FMT_2_1) || disjunct || ranked || k > 0 || !keyset.is_null() {
        return Ok(false);
    }
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let par_mode_ok = (pi.u[0] & 1) != 0;
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let consider_par = (ri.u[2] & 1) != 0;
    let reltarget_exprs = ri.p[7];
    if !par_mode_ok || !consider_par {
        return Ok(false);
    }
    let se = super::pb_op2(PBO_HYBRID_PAR, 1, root, rel)?;
    if se.u[0] != 0 {
        return Ok(false);
    }
    Ok(pg_pred(7, root, queries, 0)?
        && pg_pred(7, root, quals, 0)?
        && pg_pred(7, root, clauses, 0)?
        && pg_pred(7, root, reltarget_exprs, 0)?)
}

pub(crate) fn hybrid_par_add_partial_rs(
    _root: *mut c_void,
    rel: *mut c_void,
    text_ix: *mut c_void,
    serial: *const c_void,
    cost: f64,
    rows: f64,
) -> Result<(), SiftError> {
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let max_par = gf.i[0] as i32;
    let leader_part = (gf.u[0] & (1 << 7)) != 0;
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let consider_par = (ri.u[2] & 1) != 0;
    if max_par <= 0 || !consider_par {
        return Ok(());
    }
    let mut cw = SiftPbLeafArgs::default();
    cw.u[0] = 2; // compute_parallel_worker(rel, -1, Max(text->pages, rel->pages), max_par)
    cw.p[0] = rel;
    cw.p[1] = text_ix;
    cw.i[0] = max_par as i64;
    pb_op(PBO_HYBRID_PAR, &mut cw)?;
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
    pb_op(PBO_HYBRID_PAR, &mut ap)
}

// ============================================================================
// 3. Byte-Level Text Quals (`agg/text_qual.h`)
// ============================================================================

/// C-ABI mirror of `SiftTextQual` (`src/agg/text_qual.h`) read via leaf query / direct fields.
pub(crate) fn text_qual_holds_rs(q: *const c_void, p: *const u8, len: u32) -> bool {
    let tq = super::pb_q1(PBQ_TEXT_QUAL_INFO, q.cast_mut());
    let like = (tq.u[0] & 1) != 0;
    let negate = (tq.u[0] & 2) != 0;
    let shape = tq.u[1] as u32;
    let qlen = tq.u[2] as u32;
    let qbytes = tq.p[0].cast::<u8>();
    let needle = tq.p[1];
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_text_qual_holds(q: *const c_void, p: *const u8, len: u32) -> bool {
    text_qual_holds_rs(q, p, len)
}

pub(crate) fn text_qual_of_rs(
    clause: *const c_void,
    relid: u32,
    q: *mut c_void,
    col_out: *mut *const c_void,
) -> Result<bool, SiftError> {
    if node_tag(clause) != TAG_OPEXPR {
        return Ok(false);
    }
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, clause.cast_mut());
    let opno = oi.u[0];
    let opfuncid = oi.u[1];
    let inputcollid = oi.u[2];
    let args = oi.p[0];
    if list_len(args) != 2 {
        return Ok(false);
    }
    let mut chk = SiftPbLeafArgs::default();
    chk.u[0] = 4; // sift_pg_catalog_opname + sift_text_bytes_equal
    chk.u[1] = opno;
    chk.u[2] = opfuncid;
    chk.u[3] = inputcollid;
    pb_op(PBO_SIFT_PLAN_CALL, &mut chk)?;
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
    let strip = super::pb_op2(PBO_SIFT_PLAN_CALL, 5, list_nth(args, 0), list_nth(args, 1))?;
    let l = strip.p[0];
    let r = strip.p[1];
    if l.is_null() || r.is_null() || node_tag(l) != TAG_VAR || node_tag(r) != TAG_CONST {
        return Ok(false);
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, r);
    if ci.u[1] != 0 || (ci.u[0] as u32) != TEXTOID {
        return Ok(false);
    }
    let vi = super::pb_q1(PBQ_VAR_INFO, l);
    let varno = vi.u[0] as u32;
    let vartype = vi.u[1] as u32;
    let varlevelsup = vi.u[2];
    let varattno = vi.i[0] as i16;
    // SAFETY: caller provides writable `col_out`.
    unsafe { *col_out = l };
    let mut bt_a = SiftPbLeafArgs::default();
    bt_a.u[0] = 6; // sift_base_type(vartype)
    bt_a.u[1] = vartype as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut bt_a)?;
    let bt = bt_a.u[0] as u32;
    if varno != relid || varlevelsup != 0 || varattno <= 0 || (bt != TEXTOID && bt != VARCHAROID) {
        return Ok(false);
    }
    // Extract literal bytes via DatumGetTextPP + palloc copy
    let lit = super::pb_op1(PBO_DATUM_OP, 0, r)?;
    let lit_bytes = lit.p[0].cast::<u8>();
    let lit_len = lit.u[0] as u32;

    if kind == 1 || kind == 2 {
        let mut wr = SiftPbLeafArgs::default();
        wr.p[0] = q;
        wr.p[1] = lit_bytes.cast();
        wr.u[0] = if kind == 2 { 2 } else { 0 }; // flags: like=0, negate=(kind==2)
        wr.u[1] = 0; // shape
        wr.u[2] = lit_len as u64;
        pb_q(PBQ_TEXT_QUAL_INFO | 0x8000, &mut wr);
        return Ok(true);
    }
    let pat = pg_palloc((lit_len as usize).max(1), false)?.cast::<u8>();
    let mut pat_len = 0u32;
    // SAFETY: `lit_bytes` and `pat` have at least `lit_len` bytes.
    let shape = unsafe { sift_like_parse(lit_bytes, lit_len, pat, &raw mut pat_len) } as u32;
    let mut wr = SiftPbLeafArgs::default();
    wr.p[0] = q;
    wr.p[1] = pat.cast();
    wr.u[0] = 1 | if kind == 4 { 2 } else { 0 }; // like=1, negate=(kind==4)
    wr.u[1] = shape as u64;
    wr.u[2] = pat_len as u64;
    pb_q(PBQ_TEXT_QUAL_INFO | 0x8000, &mut wr);
    let tq = super::pb_q1(PBQ_TEXT_QUAL_INFO, q);
    // SAFETY: `tq.p[1]` points to `q->needle`, `pat` holds `pat_len` bytes.
    unsafe { sift_like_needle_borrow(tq.p[1].cast(), pat, pat_len, false) };
    Ok(shape != SIFT_LIKE_OTHER)
}

// ============================================================================
// 4. Scope Memo Ring (`col/scope/memo.h`)
// ============================================================================

fn oldest_memo_slot(ring_ptr: *const c_void) -> Result<(*mut c_void, usize), SiftError> {
    let ri = super::pb_q_sub(PBQ_MEMO_SLOT_INFO, ring_ptr.cast_mut(), 0);
    let base = ri.p[0].cast::<u8>();
    let stride = ri.u[0] as usize;
    let n = ri.i[0] as usize;
    let mut pop = Vec::with_capacity(n);
    let mut xact = Vec::with_capacity(n);
    let mut ticks = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: `base + i * stride` is a valid `SiftScopeMemoSlot`.
        let slot = unsafe { base.add(i * stride) }.cast::<c_void>();
        let si = super::pb_q_sub(PBQ_MEMO_SLOT_INFO, slot, 1);
        let is_pop = !si.p[0].is_null();
        pop.push(is_pop);
        xact.push(is_pop && si.u[1] != 0);
        ticks.push(si.u[0]);
    }
    if let Some(i) = memo_ring_oldest_idx(&pop, &xact, &ticks) {
        // SAFETY: `0 <= i < n`.
        Ok((unsafe { base.add(i * stride) }.cast(), stride))
    } else {
        Ok((ptr::null_mut(), stride))
    }
}

pub(crate) fn scope_memo_publish_rs(slot: *mut c_void, cx: *mut c_void) -> Result<bool, SiftError> {
    let a = super::pb_op2(PBO_SCOPE_MEMO_PG, 12, slot, cx)?;
    Ok(a.u[0] != 0)
}

pub(crate) fn scope_memo_oldest_rs(ctx: *mut c_void) -> Result<u64, SiftError> {
    let (slot, _) = oldest_memo_slot(ctx)?;
    if slot.is_null() {
        return Ok(u64::MAX);
    }
    let si = super::pb_q_sub(PBQ_MEMO_SLOT_INFO, slot, 1);
    Ok(si.u[0])
}

pub(crate) fn scope_memo_evict_oldest_rs(ctx: *mut c_void) -> Result<bool, SiftError> {
    let (slot, stride) = oldest_memo_slot(ctx)?;
    if slot.is_null() {
        return Ok(false);
    }
    let si = super::pb_q_sub(PBQ_MEMO_SLOT_INFO, slot, 1);
    let mut ea = SiftPbLeafArgs::default();
    ea.u[0] = 13; // sift_cache_delete_context(cx) + memset(slot, 0, stride)
    ea.p[0] = si.p[0];
    ea.p[1] = slot;
    ea.u[1] = stride as u64;
    pb_op(PBO_SCOPE_MEMO_PG, &mut ea)?;
    Ok(true)
}

pub(crate) fn scope_memo_register_rs(
    registered: *mut bool,
    kind: *const c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller passes valid `registered` bool pointer.
    if unsafe { *registered } {
        return Ok(());
    }
    let ra = super::pb_op1(PBO_SCOPE_MEMO_PG, 14, kind.cast_mut())?;
    // SAFETY: caller passes valid `registered` bool pointer.
    unsafe { *registered = true };
    Ok(())
}
