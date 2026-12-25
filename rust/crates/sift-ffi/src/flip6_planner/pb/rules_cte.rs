//! Split from `pb/rules.rs`: 23-pass CTE rewrite scheduler, grouping-sets
//! constant keys, `sift_pt_list_dispatch`, and all-rewrite / shared-reduce callbacks.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::{
    const_key_all_sets_have, const_key_same_set_presence, rewrite_apply_role, rewrite_pass_at,
};

use crate::agg2_planner_ffi::plan_tail_ops_ffi::sift_rs_pt_notnull_relkind_ok;

use super::rules::{
    agg_kind_rs, agg_kind_takes_col_rs, agg_kind_takes_rs, agg_kind_with_const_rs,
    arm_plan_note_rs, float_factor_sum_rs, normal_cost_rs, note_normal_rs, tid_bounds_rs,
    tid_qual_rs,
};
use super::{
    PB_CALL_AGG_KIND, PB_CALL_AGG_KIND_CONST, PB_CALL_AGG_KIND_TAKES, PB_CALL_AGG_KIND_TAKES_COL,
    PB_CALL_ARM_PLAN_NOTE, PB_CALL_CONST_GROUPING_OK, PB_CALL_CONST_KEY_GROUPINGS,
    PB_CALL_CONST_KEYS_AS_WRITTEN, PB_CALL_CONST_KEYS_OUTPUT, PB_CALL_FLOAT_FACTOR_SUM,
    PB_CALL_NORMAL_COST, PB_CALL_NOTE_NORMAL, PB_CALL_PT_LIST_DISPATCH,
    PB_CALL_SHARED_FLATTEN_VARS, PB_CALL_TID_QUAL, PBO_CAT_OID, PBO_EXPR_BUILD, PBO_EXPR_EXTRACT,
    PBO_LIST, PBO_REL_OPEN_CLOSE, PBO_REWRITE_PASS, PBO_SHARED_REDUCE_EXT, PBO_SIFT_PLAN_CALL,
    PBO_SYSCACHE, PBQ_AGGPLAN_INFO, PBQ_AGGREF_INFO, PBQ_CONST_INFO, PBQ_GUC_FLAGS,
    PBQ_LIST_SET_NTH, PBQ_MISC_NODE_INFO, PBQ_NODE_SET_PTR, PBQ_PLANNER_INFO, PBQ_QUERY_INFO,
    PBQ_QUERY_LISTS, PBQ_REL_INFO, PBQ_RTE_INFO, PBQ_RTE_IS_GROUP, PBQ_SGC_INFO, PBQ_SPEC_INFO,
    PBQ_TLE_INFO, SiftPbLeafArgs, TAG_AGGREF, TAG_CONST, TAG_GROUPINGFUNC, TAG_JOINEXPR, TAG_LIST,
    TAG_PHV, TAG_QUERY, TAG_RTE, TAG_SUBLINK, list_len, list_member_int, list_member_ptr, list_nth,
    list_nth_int, list_nth_oid, node_tag, pb_op, pb_q, pg_cat_oid, pg_cat_str, pg_check_interrupts,
    pg_copy_object, pg_equal, pg_expr_mut, pg_expr_walk, pg_lappend, pg_list_make1, pg_list_make2,
    pg_list_make3, pg_list_op, pg_pred, pg_query_walk,
};

const RTE_SUBQUERY: u64 = 1;
const JOIN_LEFT: u64 = 1;
const QTW_EXAMINE_RTES_BEFORE: i32 = 1 << 4;
const AGG_REFUSE_KEY: u32 = 5;
const QFEAT_EX_HAVING_AGGS: u8 = 1 << 0;
const QFEAT_EX_DIST_AGG: u8 = 1 << 1;
const QFEAT_EX_MULTI_REL: u8 = 1 << 2;
const QFEAT_EX_HAS_AGGS: u8 = 1 << 3;

// ============================================================================
// 4. 23-Pass CTE Rewrite Scheduler
// ============================================================================

#[derive(Copy, Clone, Default)]
struct QueryFeatState {
    base: u8,
    extra: u8,
}

fn query_features_walk(node: *mut c_void, st: &mut QueryFeatState) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    pg_check_interrupts()?;
    let tag = node_tag(node);
    if tag == super::TAG_LIST && list_len(node) > 0 && node_tag(list_nth(node, 0)) == TAG_CONST {
        return Ok(false);
    }
    if tag == TAG_QUERY {
        let qi = super::pb_q1(PBQ_QUERY_INFO, node);
        let flags = qi.u[1];
        if (flags & (1 << 4)) != 0 {
            st.base |= 1 << 0; // hasSubLinks
        }
        if (flags & (1 << 1)) != 0 {
            st.base |= 1 << 4; // hasWindowFuncs
        }
        let ql = super::pb_q1(PBQ_QUERY_LISTS, node);
        if !ql.p[7].is_null() {
            st.base |= 1 << 3; // setOperations
        }
        if !ql.p[3].is_null() {
            st.base |= 1 << 5; // distinctClause
        }
        if !ql.p[5].is_null() {
            st.base |= 1 << 7; // cteList
        }
        if (flags & (1 << 0)) != 0 {
            st.extra |= QFEAT_EX_HAS_AGGS;
            if !ql.p[4].is_null() {
                st.extra |= QFEAT_EX_HAVING_AGGS;
            }
        }
        let rtable = qi.p[0];
        let mut nreal = 0;
        for i in 0..list_len(rtable) {
            let r = list_nth(rtable, i);
            let mut rg = SiftPbLeafArgs::default();
            rg.p[0] = r;
            if pb_q(PBQ_RTE_IS_GROUP, &mut rg) != 0 {
                continue;
            }
            nreal += 1;
            if nreal >= 2 {
                st.extra |= QFEAT_EX_MULTI_REL;
                break;
            }
        }
        return pg_query_walk(node, QTW_EXAMINE_RTES_BEFORE, &mut |child| {
            query_features_walk(child, st)
        });
    }
    if tag == TAG_RTE {
        let rti = super::pb_q1(PBQ_RTE_INFO, node);
        if rti.u[0] == RTE_SUBQUERY {
            st.base |= 1 << 1;
        }
        if (rti.u[2] & 2) != 0 {
            st.base |= 1 << 2; // lateral
        }
        return Ok(false);
    }
    if tag == TAG_AGGREF {
        let ai = super::pb_q1(PBQ_AGGREF_INFO, node);
        if !ai.p[2].is_null() {
            st.extra |= QFEAT_EX_DIST_AGG;
        }
    }
    if tag == TAG_SUBLINK {
        st.base |= 1 << 0;
    }
    if tag == TAG_JOINEXPR {
        let mut mi = SiftPbLeafArgs::default();
        mi.p[0] = node;
        mi.u[0] = 6; // JoinExpr.jointype
        if pb_q(PBQ_MISC_NODE_INFO, &mut mi) == JOIN_LEFT {
            st.base |= 1 << 6;
        }
    }
    pg_expr_walk(node, &mut |child| query_features_walk(child, st))
}

fn pass_extra_eligible(pass_id: u8, st: QueryFeatState) -> bool {
    match pass_id {
        2 => (st.extra & QFEAT_EX_HAVING_AGGS) != 0,
        3 => (st.extra & QFEAT_EX_DIST_AGG) != 0,
        8 => {
            (st.base & ((1 << 0) | (1 << 1) | (1 << 2))) != 0
                || (st.extra & QFEAT_EX_MULTI_REL) != 0
        }
        13 => (st.extra & QFEAT_EX_HAS_AGGS) != 0,
        19 => (st.base & (1 << 1)) != 0,
        20 => {
            (st.extra & QFEAT_EX_MULTI_REL) != 0
                || (st.base & ((1 << 0) | (1 << 1) | (1 << 7))) != 0
        }
        _ => true,
    }
}

pub(crate) fn cte_rewrite_rs(
    q: *mut c_void,
    inlined: i32,
    scope_keys: i32,
    union_collapsed: bool,
) -> Result<(bool, bool, bool, bool, bool), SiftError> {
    let mut rows = scope_keys > 0;
    let mut priced = union_collapsed || inlined > scope_keys;
    let mut keyed = false;
    let mut scoped = false;
    let mut left_partials = false;
    let mut feats = QueryFeatState::default();
    let mut dirty = true;

    for _round in 0..3 {
        let mut round_changed = false;
        let mut idx = 0usize;
        while let Some(desc) = rewrite_pass_at(idx) {
            let (pass_id, role, req) = (desc.pass_id, desc.role, desc.required_features);
            idx += 1;
            pg_check_interrupts()?;
            if role == 3 {
                let gf = super::pb_q0(PBQ_GUC_FLAGS);
                if (gf.u[0] & (1 << 3)) == 0 {
                    continue;
                }
            }
            if dirty {
                feats = QueryFeatState::default();
                let _ = query_features_walk(q, &mut feats)?;
                dirty = false;
            }
            if (feats.base & req) != req || !pass_extra_eligible(pass_id, feats) {
                continue;
            }
            let hit = match pass_id {
                13 => super::gsets::factor_constants_rs(q)?,
                21 => super::range_win::scope_rewrite_rs(q)?,
                _ => {
                    let rp = super::pb_op1(PBO_REWRITE_PASS, pass_id as u64, q)?;
                    rp.u[0] != 0
                }
            };
            if !hit {
                continue;
            }
            dirty = true;
            round_changed = true;
            rewrite_apply_role(
                pass_id,
                role,
                scope_keys,
                &mut rows,
                &mut priced,
                &mut keyed,
                &mut scoped,
                &mut left_partials,
            );
        }
        if !round_changed {
            break;
        }
    }
    if dirty || (feats.base & (1 << 7)) != 0 {
        let rp = super::pb_op1(PBO_REWRITE_PASS, 99, q)?;
        if rp.u[0] != 0 {
            priced = true;
        }
    }
    priced |= scoped | keyed;
    Ok((rows, priced, keyed, scoped, left_partials))
}

// ============================================================================
// 5. Grouping-Sets Constant Keys
// ============================================================================

fn const_key_grouping(ref_id: u32, c: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut b = SiftPbLeafArgs::default();
    b.u[0] = 0; // make GroupingFunc { args=[copyObject(c)], refs=[ref_id], location=-1 }
    b.u[1] = ref_id as u64;
    b.p[0] = c.cast_mut();
    pb_op(PBO_EXPR_BUILD, &mut b)?;
    Ok(b.p[0])
}

fn const_of(mut e: *const c_void) -> *const c_void {
    while node_tag(e) == TAG_PHV {
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, e.cast_mut(), 7);
        e = mi.p[0];
    }
    if node_tag(e) == TAG_CONST {
        e
    } else {
        ptr::null()
    }
}

fn ref_in_all_sets(sets: *const c_void, ref_id: u32) -> bool {
    if sets.is_null() {
        return false;
    }
    for i in 0..list_len(sets) {
        if !list_member_int(list_nth(sets, i), ref_id as i32) {
            return false;
        }
    }
    true
}

fn output_grouping(
    sets: *const c_void,
    ref_id: u32,
    key: *const c_void,
    scan_tlist: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if ref_id == 0 || key.is_null() || ref_in_all_sets(sets, ref_id) {
        return Ok(ptr::null_mut());
    }
    let gf = const_key_grouping(ref_id, key)?;
    let tm = super::pb_op2(PBO_EXPR_EXTRACT, 17, gf, scan_tlist)?;
    Ok(if tm.p[0].is_null() {
        ptr::null_mut()
    } else {
        gf
    })
}

pub(crate) fn const_keys_as_written_rs(p: *const c_void) -> Result<bool, SiftError> {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p.cast_mut());
    let root = api.p[0];
    let spec = api.p[2];
    let out_rel = api.p[3];
    let scan_tlist = api.p[5];

    let sp = super::pb_q1(PBQ_SPEC_INFO, spec);
    if sp.i[2] == 0 {
        return Ok(true);
    }
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let ql = super::pb_q1(PBQ_QUERY_LISTS, pi.p[0]);
    let gsets = ql.p[2];
    let ori = super::pb_q1(PBQ_REL_INFO, out_rel);
    let target = ori.p[1];
    let exprs = ori.p[7];
    for i in 0..list_len(exprs) {
        let e = list_nth(exprs, i);
        let k = const_of(e);
        if k.is_null() {
            continue;
        }
        let mut sg = SiftPbLeafArgs::default();
        sg.u[0] = 18; // get_pathtarget_sortgroupref(target, i)
        sg.p[0] = target;
        sg.i[0] = i as i64;
        pb_op(PBO_EXPR_EXTRACT, &mut sg)?;
        if !output_grouping(gsets, sg.u[0] as u32, k, scan_tlist)?.is_null() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn key_bit_of(p: *const c_void, ref_id: u32) -> i32 {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p.cast_mut());
    let pi = super::pb_q1(PBQ_PLANNER_INFO, api.p[0]);
    let proc_gc = pi.p[2];
    let key_bit = api.p[6].cast::<i32>();
    for i in 0..list_len(proc_gc) {
        let si = super::pb_q1(PBQ_SGC_INFO, list_nth(proc_gc, i));
        if si.u[0] as u32 == ref_id {
            // SAFETY: `key_bit` array covers `processed_groupClause`.
            return unsafe { *key_bit.add(i as usize) };
        }
    }
    -1
}

fn const_grouping_ok_rs(p: *const c_void, gf: *const c_void) -> Result<bool, SiftError> {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p.cast_mut());
    let mut tm = SiftPbLeafArgs::default();
    tm.u[0] = 17;
    tm.p[0] = gf.cast_mut();
    tm.p[1] = api.p[5]; // scan_tlist
    pb_op(PBO_EXPR_EXTRACT, &mut tm)?;
    if tm.p[0].is_null() {
        return Ok(true);
    }
    let ti = super::pb_q1(PBQ_TLE_INFO, tm.p[0]);
    let seen = ti.p[0];
    if node_tag(seen) != TAG_GROUPINGFUNC {
        return Ok(true);
    }
    let (mut s_refs, mut g_refs) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    s_refs.p[0] = seen;
    s_refs.u[0] = 8; // GroupingFunc.refs
    g_refs.p[0] = gf.cast_mut();
    g_refs.u[0] = 8;
    pb_q(PBQ_MISC_NODE_INFO, &mut s_refs);
    pb_q(PBQ_MISC_NODE_INFO, &mut g_refs);
    let n = list_len(s_refs.p[0]);
    if n != list_len(g_refs.p[0]) {
        return Ok(false);
    }
    let sp = super::pb_q1(PBQ_SPEC_INFO, api.p[2]);
    let nsets = sp.i[2] as usize;
    let masks_ptr = sp.p[0].cast::<u32>();
    // SAFETY: `masks_ptr` holds `nsets` readable `u32` masks.
    let masks = if nsets > 0 {
        unsafe { core::slice::from_raw_parts(masks_ptr, nsets) }
    } else {
        &[]
    };
    for i in 0..n {
        let ba = key_bit_of(p, list_nth_int(s_refs.p[0], i) as u32);
        let bb = key_bit_of(p, list_nth_int(g_refs.p[0], i) as u32);
        if !const_key_same_set_presence(masks, ba, bb) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Direct C-ABI replacement for `sift_agg_const_keys_number` (non-throwing).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_const_keys_number(p: *mut c_void, nexprs: c_int) -> c_int {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p);
    let sp = super::pb_q1(PBQ_SPEC_INFO, api.p[2]);
    let nkeys = sp.i[0] as i32;
    let key_bit = api.p[6].cast::<i32>();
    let mut nconst = 0i32;
    for i in 0..nexprs {
        // SAFETY: `key_bit` has at least `nexprs` entries.
        let slot = unsafe { &mut *key_bit.add(i as usize) };
        if *slot == -2 {
            *slot = nkeys + nconst;
            nconst += 1;
        }
    }
    nconst
}

fn const_key_groupings_rs(p: *mut c_void, out: *mut *mut c_void) -> Result<bool, SiftError> {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p);
    let pi = super::pb_q1(PBQ_PLANNER_INFO, api.p[0]);
    let proc_gc = pi.p[2];
    let ql = super::pb_q1(PBQ_QUERY_LISTS, pi.p[0]);
    let tlist = ql.p[0];
    let sp = super::pb_q1(PBQ_SPEC_INFO, api.p[2]);
    let nkeys = sp.i[0] as i32;
    let nsets = sp.i[2] as usize;
    let masks = if nsets > 0 {
        // SAFETY: `set_mask` has `nsets` entries.
        unsafe { core::slice::from_raw_parts(sp.p[0].cast::<u32>(), nsets) }
    } else {
        &[]
    };
    let key_bit = api.p[6].cast::<i32>();

    for i in 0..list_len(proc_gc) {
        // SAFETY: `key_bit` covers `proc_gc`.
        let kb = unsafe { *key_bit.add(i as usize) };
        if kb < nkeys {
            continue;
        }
        let sgc = list_nth(proc_gc, i);
        let ge = super::pb_op2(PBO_EXPR_EXTRACT, 15, sgc, tlist)?;
        let c = const_of(ge.p[0]);
        if c.is_null() {
            continue;
        }
        let ci = super::pb_q1(PBQ_CONST_INFO, c.cast_mut());
        if ci.u[1] != 0 || const_key_all_sets_have(masks, kb) {
            continue;
        }
        let si = super::pb_q1(PBQ_SGC_INFO, sgc);
        let gf = const_key_grouping(si.u[0] as u32, c)?;
        // SAFETY: `out` is a valid writable `List **`.
        let cur_out = unsafe { *out };
        let mut dup = false;
        for j in 0..list_len(cur_out) {
            let seen = list_nth(cur_out, j);
            if !pg_equal(seen, gf)? {
                continue;
            }
            let sr = super::pb_q_sub(PBQ_MISC_NODE_INFO, seen, 8);
            let seen_ref = list_nth_int(sr.p[0], 0) as u32;
            if !const_key_same_set_presence(masks, key_bit_of(p, seen_ref), kb) {
                let mut ra = SiftPbLeafArgs::default();
                ra.u[0] = 23; // agg_refused_at(p, AGG_REFUSE_KEY, gf)
                ra.p[0] = p;
                ra.p[1] = gf;
                ra.u[1] = AGG_REFUSE_KEY as u64;
                pb_op(PBO_SIFT_PLAN_CALL, &mut ra)?;
                return Ok(ra.u[0] != 0);
            }
            dup = true;
            break;
        }
        if !dup {
            let next = pg_lappend(cur_out, gf)?;
            // SAFETY: `out` is writable.
            unsafe { *out = next };
        }
    }
    Ok(true)
}

fn phv_mut(node: *mut c_void, phvs: *mut c_void) -> Result<*mut c_void, SiftError> {
    if !node.is_null() && node_tag(node) == TAG_PHV {
        let mut ni = SiftPbLeafArgs::default();
        ni.p[0] = node;
        ni.u[0] = 9; // PlaceHolderVar.phid
        let nid = pb_q(PBQ_MISC_NODE_INFO, &mut ni);
        for i in 0..list_len(phvs) {
            let phv = list_nth(phvs, i);
            let mut pi = SiftPbLeafArgs::default();
            pi.p[0] = phv;
            pi.u[0] = 9;
            if pb_q(PBQ_MISC_NODE_INFO, &mut pi) == nid {
                return pg_copy_object(phv);
            }
        }
    }
    pg_expr_mut(node, &mut |child| phv_mut(child, phvs))
}

fn const_keys_output_rs(
    root: *mut c_void,
    tlist: *mut c_void,
    scan_tlist: *mut c_void,
    qual: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let ql = super::pb_q1(PBQ_QUERY_LISTS, pi.p[0]);
    let gsets = ql.p[2];
    if gsets.is_null() {
        return Ok(tlist);
    }
    let mut phvs: *mut c_void = ptr::null_mut();
    for i in 0..list_len(tlist) {
        let te = list_nth(tlist, i);
        let ti = super::pb_q1(PBQ_TLE_INFO, te);
        let k = const_of(ti.p[0]);
        let gf = output_grouping(gsets, ti.u[0] as u32, k, scan_tlist)?;
        if gf.is_null() {
            continue;
        }
        let b = super::pb_op2(PBO_EXPR_BUILD, 1, gf, k.cast_mut())?;
        let mut out_expr = b.p[0];
        if node_tag(ti.p[0]) == TAG_PHV {
            let phv = pg_copy_object(ti.p[0])?;
            let mut sp = SiftPbLeafArgs::default();
            sp.u[0] = 1; // PlaceHolderVar.phexpr = out_expr
            sp.p[0] = phv;
            sp.p[1] = out_expr;
            pb_q(PBQ_NODE_SET_PTR, &mut sp);
            phvs = pg_lappend(phvs, phv)?;
            out_expr = phv;
        }
        let mut st = SiftPbLeafArgs::default();
        st.u[0] = 0; // TargetEntry.expr = out_expr
        st.p[0] = te;
        st.p[1] = out_expr;
        pb_q(PBQ_NODE_SET_PTR, &mut st);
    }
    // SAFETY: `qual` is a valid `List **`.
    let q_in = unsafe { *qual };
    let q_out = phv_mut(q_in, phvs)?;
    // SAFETY: `qual` is writable.
    unsafe { *qual = q_out };
    phv_mut(tlist, phvs)
}

// ============================================================================
// 6. Plan-Tail List Dispatch & All-Rewrite / Shared-Reduce Callbacks
// ============================================================================

pub(crate) fn pt_list_dispatch_rs(
    a_val: u64,
    b_val: u64,
    c_val: u64,
    d: i32,
    out: *mut u64,
) -> Result<(), SiftError> {
    let l = a_val as usize as *mut c_void;
    let res: u64 = match d {
        0 => list_len(l) as u64,
        1 => list_nth(l, b_val as i32) as usize as u64,
        2 => list_nth_int(l, b_val as i32) as i64 as u64,
        3 => list_nth_oid(l, b_val as i32) as u64,
        4 => u64::from(pg_pred(10, l, b_val as usize as *const c_void, 0)?),
        5 => u64::from(list_member_int(l, b_val as i64 as i32)),
        6 => u64::from(list_member_ptr(l, b_val as usize as *const c_void)),
        7 => pg_lappend(l, b_val as usize as *mut c_void)? as usize as u64,
        11 => pg_list_op(4, l, b_val as usize as *mut c_void)? as usize as u64,
        12 => pg_list_op(3, l, ptr::null_mut())? as usize as u64,
        14 => {
            let mut la = SiftPbLeafArgs::default();
            la.u[0] = 17; // list_copy_tail
            la.p[0] = l;
            la.i[0] = b_val as i64;
            pb_op(PBO_LIST, &mut la)?;
            la.p[0] as usize as u64
        }
        17 => {
            let _ = pg_list_op(9, l, ptr::null_mut())?;
            return Ok(());
        }
        18 => {
            let mut sa = SiftPbLeafArgs::default();
            sa.p[0] = l;
            sa.i[0] = b_val as i64;
            sa.p[1] = c_val as usize as *mut c_void;
            pb_q(super::PBQ_LIST_SET_NTH, &mut sa);
            return Ok(());
        }
        20 => pg_list_make1(l)? as usize as u64,
        21 => super::pg_list_make2(l, b_val as usize as *mut c_void)? as usize as u64,
        22 => super::pg_list_make3(
            l,
            b_val as usize as *mut c_void,
            c_val as usize as *mut c_void,
        )? as usize as u64,
        _ => return Ok(()),
    };
    // SAFETY: caller provides valid writable `out`.
    unsafe { *out = res };
    Ok(())
}

fn rel_att_notnull(rte: *const c_void, att: i16) -> Result<bool, SiftError> {
    if att < 0 {
        return Ok(true);
    }
    if att == 0 {
        return Ok(false);
    }
    let rti = super::pb_q1(PBQ_RTE_INFO, rte.cast_mut());
    let relid = rti.u[3] as u32;
    let inh = (rti.u[2] & 1) != 0;
    let colname = pg_cat_str(1, relid as u64, att as i64, ptr::null())?; // get_attname(..., true)
    if colname.is_null() {
        return Ok(false);
    }
    let rels = if inh {
        let mut fa = SiftPbLeafArgs::default();
        fa.u[0] = 24; // find_all_inheritors(relid, AccessShareLock, NULL)
        fa.u[1] = relid as u64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut fa)?;
        fa.p[0]
    } else {
        let mut la = SiftPbLeafArgs::default();
        la.u[0] = 15; // list_make1_oid(relid)
        la.u[1] = relid as u64;
        pb_op(PBO_LIST, &mut la)?;
        la.p[0]
    };
    for i in 0..list_len(rels) {
        let oid = list_nth_oid(rels, i);
        let relkind = pg_cat_oid(8, oid as u64, 0, 0, 0)? as c_char;
        let catt = if oid == relid {
            att
        } else {
            let mut na = SiftPbLeafArgs::default();
            na.u[0] = 6; // get_attnum(oid, colname)
            na.u[1] = oid as u64;
            na.p[0] = colname.cast();
            pb_op(PBO_CAT_OID, &mut na)?;
            na.i[0] as i16
        };
        if !sift_rs_pt_notnull_relkind_ok(relkind, catt) {
            return Ok(false);
        }
        let mut sc = SiftPbLeafArgs::default();
        sc.u[0] = 2; // ATTNUM syscache + attnotnull + sift_att_notnull_validated
        sc.u[1] = oid as u64;
        sc.i[0] = catt as i64;
        pb_op(PBO_SYSCACHE, &mut sc)?;
        if sc.u[0] == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn all_rewrite_ext_cb(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    if a.u[0] == 1 {
        let ok = rel_att_notnull(a.u[1] as usize as *const c_void, a.u[2] as i64 as i16)?;
        // SAFETY: `a.p[4]` points to caller's `uint64 *out`.
        unsafe { *a.p[4].cast::<u64>() = u64::from(ok) };
    }
    Ok(())
}

fn rel_att_unique_notnull(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let mut oa = SiftPbLeafArgs::default();
    oa.u[0] = 2; // table_open + check attnotnull + RelationGetIndexList
    oa.u[1] = relid as u64;
    oa.i[0] = attno as i64;
    pb_op(PBO_REL_OPEN_CLOSE, &mut oa)?;
    let rel = oa.p[0];
    let att_ok = oa.u[0] != 0;
    let indexes = oa.p[1];
    let mut ok = false;
    let mut loop_err = Ok(());
    if att_ok {
        for i in 0..list_len(indexes) {
            let idxoid = list_nth_oid(indexes, i);
            let mut sc = SiftPbLeafArgs::default();
            sc.u[0] = 3; // check single-col unique valid non-partial non-expr index on attno
            sc.u[1] = idxoid as u64;
            sc.i[0] = attno as i64;
            match pb_op(PBO_SYSCACHE, &mut sc) {
                Ok(()) => {
                    if sc.u[0] != 0 {
                        ok = true;
                        break;
                    }
                }
                Err(e) => {
                    loop_err = Err(e);
                    break;
                }
            }
        }
    }
    let ca = super::pb_op2(PBO_REL_OPEN_CLOSE, 3, rel, indexes)?;
    loop_err?;
    Ok(ok)
}

pub(crate) fn shared_reduce_ext_cb(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let op = a.u[0];
    let out = a.p[4].cast::<u64>();
    if op == 1 {
        let ok = rel_att_unique_notnull(a.u[1] as u32, a.u[2] as i64 as i16)?;
        // SAFETY: `out` points to caller's output buffer.
        unsafe { *out = u64::from(ok) };
        return Ok(());
    }
    if op == 2 {
        let gf = super::pb_q0(PBQ_GUC_FLAGS);
        // SAFETY: `out` points to caller's output buffer.
        unsafe { *out = u64::from((gf.u[0] & (1 << 5)) != 0) };
        return Ok(());
    }
    if op == 3 {
        pb_op(PBO_SHARED_REDUCE_EXT, a)?;
    }
    Ok(())
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_NOTE_NORMAL => note_normal_rs(a.p[0]),
        PB_CALL_NORMAL_COST => {
            a.d[0] = normal_cost_rs(a.p[0], a.d[0]);
            Ok(())
        }
        PB_CALL_ARM_PLAN_NOTE => arm_plan_note_rs(a.p[0].cast(), a.p[1], a.d[0], a.d[1]),
        PB_CALL_TID_QUAL => super::set_b(a, tid_qual_rs(a.p[0], a.p[1])),
        PB_CALL_FLOAT_FACTOR_SUM => super::set_b(a, float_factor_sum_rs(a.p[0])),
        PB_CALL_AGG_KIND => super::set_u(a, agg_kind_rs(a.p[0], a.p[1].cast()).map(u64::from)),
        PB_CALL_AGG_KIND_CONST => {
            super::set_u(a, agg_kind_with_const_rs(a.p[0], a.p[1]).map(u64::from))
        }
        PB_CALL_AGG_KIND_TAKES => super::set_b(a, agg_kind_takes_rs(a.u[0] as u32, a.u[1] as u32)),
        PB_CALL_AGG_KIND_TAKES_COL => super::set_b(a, agg_kind_takes_col_rs(a.p[0], a.u[0] != 0)),
        PB_CALL_CONST_KEYS_AS_WRITTEN => super::set_b(a, const_keys_as_written_rs(a.p[0])),
        PB_CALL_CONST_GROUPING_OK => super::set_b(a, const_grouping_ok_rs(a.p[0], a.p[1])),
        PB_CALL_CONST_KEY_GROUPINGS => {
            super::set_b(a, const_key_groupings_rs(a.p[0], a.p[1].cast()))
        }
        PB_CALL_CONST_KEYS_OUTPUT => super::set_p(
            a,
            const_keys_output_rs(a.p[0], a.p[1], a.p[2], a.p[3].cast()),
        ),
        PB_CALL_PT_LIST_DISPATCH => {
            pt_list_dispatch_rs(a.u[0], a.u[1], a.u[2], a.i[0] as i32, a.p[0].cast())
        }
        PB_CALL_SHARED_FLATTEN_VARS => super::set_p(
            a,
            super::pb_op2(PBO_SIFT_PLAN_CALL, 25, a.p[0], a.p[1]).map(|r| r.p[0]),
        ),
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown rules op {op}"),
        }),
    }
}
