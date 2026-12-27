//! Split from `pb/rules.rs`: 23-pass CTE rewrite scheduler, grouping-sets
//! constant keys, `sift_pt_list_dispatch`, and all-rewrite / shared-reduce callbacks.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{pb_op1, pb_op2};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::{
    const_key_all_sets_have, const_key_same_set_presence, rewrite_apply_role, rewrite_pass_at,
};

use crate::plan::tail::plan_ops::sift_rs_pt_notnull_relkind_ok;

use super::rules::{
    agg_kind_rs, agg_kind_takes_col_rs, agg_kind_takes_rs, agg_kind_with_const_rs,
    arm_plan_note_rs, float_factor_sum_rs, normal_cost_rs, note_normal_rs, tid_qual_rs,
};
use super::{
    PB_TAG_AGGREF as TAG_AGGREF, PB_TAG_GROUPINGFUNC as TAG_GROUPINGFUNC,
    PB_TAG_JOINEXPR as TAG_JOINEXPR, PB_TAG_PHV as TAG_PHV, PB_TAG_QUERY as TAG_QUERY,
    PB_TAG_RTE as TAG_RTE, SiftPbLeafArgs, list_len, list_member_int, list_member_ptr, list_nth,
    list_nth_int, list_nth_oid, node_tag, pg_cat_oid, pg_cat_str, pg_check_interrupts,
    pg_copy_object, pg_equal, pg_expr_mut, pg_expr_walk, pg_lappend, pg_list_make1, pg_query_walk,
};
use crate::plan::consts::{TAG_CONST, TAG_SUBLINK};

use crate::plan::consts::{
    AGG_REFUSE_KEY, JOIN_LEFT, QFEAT_EX_DIST_AGG, QFEAT_EX_HAS_AGGS, QFEAT_EX_HAVING_AGGS,
    QFEAT_EX_MULTI_REL, QTW_EXAMINE_RTES_BEFORE, RTE_SUBQUERY_WORD as RTE_SUBQUERY,
};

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
    if tag == super::PB_TAG_LIST && list_len(node) > 0 && node_tag(list_nth(node, 0)) == TAG_CONST {
        return Ok(false);
    }
    if tag == TAG_QUERY {
        let qi = query::query_info(node);
        let flags = qi.flags;
        if (flags & (1 << 4)) != 0 {
            st.base |= 1 << 0; // hasSubLinks
        }
        if (flags & (1 << 1)) != 0 {
            st.base |= 1 << 4; // hasWindowFuncs
        }
        let ql = query::query_lists(node);
        if !ql.set_operations.is_null() {
            st.base |= 1 << 3; // setOperations
        }
        if !ql.distinct.is_null() {
            st.base |= 1 << 5; // distinctClause
        }
        if !ql.ctes.is_null() {
            st.base |= 1 << 7; // cteList
        }
        if (flags & (1 << 0)) != 0 {
            st.extra |= QFEAT_EX_HAS_AGGS;
            if !ql.having.is_null() {
                st.extra |= QFEAT_EX_HAVING_AGGS;
            }
        }
        let rtable = qi.rtable;
        let mut nreal = 0;
        for i in 0..list_len(rtable) {
            let r = list_nth(rtable, i);
            if crate::plan::host::inspect::group_entry(r) != 0 {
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
        let rti = query::rte_info(node);
        if rti.kind == RTE_SUBQUERY {
            st.base |= 1 << 1;
        }
        if (rti.flags & 2) != 0 {
            st.base |= 1 << 2; // lateral
        }
        return Ok(false);
    }
    if tag == TAG_AGGREF {
        let ai = query::tail::aggref_info(node);
        if !ai.distinct.is_null() {
            st.extra |= QFEAT_EX_DIST_AGG;
        }
    }
    if tag == TAG_SUBLINK {
        st.base |= 1 << 0;
    }
    if tag == TAG_JOINEXPR {
        if query::node_fields::join_type(node) == JOIN_LEFT {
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

pub fn cte_rewrite_rs(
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
                let gf = query::guc_flags();
                if (gf.flags & (1 << 3)) == 0 {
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
                    let rp = pb_op1(
                        backend::core_ops::path_properties::rewrite_pass,
                        pass_id as u64,
                        q,
                    )?;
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
        let rp = pb_op1(backend::core_ops::path_properties::rewrite_pass, 99, q)?;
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
    backend::core_ops::expr_build(&mut b)?;
    Ok(b.p[0])
}

fn const_of(mut e: *const c_void) -> *const c_void {
    while node_tag(e) == TAG_PHV {
        let mi = query::node_fields::placeholder_expr(e.cast_mut());
        e = mi;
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
    let tm = pb_op2(backend::core_ops::expr_extract, 17, gf, scan_tlist)?;
    Ok(if tm.p[0].is_null() {
        ptr::null_mut()
    } else {
        gf
    })
}

pub fn const_keys_as_written_rs(p: *const c_void) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let root = api.root;
    let spec = api.spec;
    let out_rel = api.output;
    let scan_tlist = api.scan_targets;

    let sp = query::node_fields::spec_info(spec);
    if sp.sets_count == 0 {
        return Ok(true);
    }
    let pi = query::planner_info(root);
    let ql = query::query_lists(pi.parse);
    let gsets = ql.grouping_sets;
    let ori = query::rel_info(out_rel);
    let target = ori.target;
    let exprs = ori.target_exprs;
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
        backend::core_ops::expr_extract(&mut sg)?;
        if !output_grouping(gsets, sg.u[0] as u32, k, scan_tlist)?.is_null() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn key_bit_of(p: *const c_void, ref_id: u32) -> i32 {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let pi = query::planner_info(api.root);
    let proc_gc = pi.group_clause;
    let key_bit = api.key_bit.cast::<i32>();
    for i in 0..list_len(proc_gc) {
        let si = query::tail::sgc_info(list_nth(proc_gc, i));
        if si.sort_ref as u32 == ref_id {
            // SAFETY: `key_bit` array covers `processed_groupClause`.
            return unsafe { *key_bit.add(i as usize) };
        }
    }
    -1
}

pub(super) fn const_grouping_ok_rs(p: *const c_void, gf: *const c_void) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let mut tm = SiftPbLeafArgs::default();
    tm.u[0] = 17;
    tm.p[0] = gf.cast_mut();
    tm.p[1] = api.scan_targets; // scan_tlist
    backend::core_ops::expr_extract(&mut tm)?;
    if tm.p[0].is_null() {
        return Ok(true);
    }
    let ti = query::tail::tle_info(tm.p[0]);
    let seen = ti.expr;
    if node_tag(seen) != TAG_GROUPINGFUNC {
        return Ok(true);
    }
    let s_refs = query::node_fields::grouping_refs(seen);
    let g_refs = query::node_fields::grouping_refs(gf.cast_mut());
    let n = list_len(s_refs);
    if n != list_len(g_refs) {
        return Ok(false);
    }
    let sp = query::node_fields::spec_info(api.spec);
    let nsets = sp.sets_count as usize;
    let masks_ptr = sp.sets.cast::<u32>();
    // SAFETY: `masks_ptr` holds `nsets` readable `u32` masks.
    let masks = if nsets > 0 {
        unsafe { core::slice::from_raw_parts(masks_ptr, nsets) }
    } else {
        &[]
    };
    for i in 0..n {
        let ba = key_bit_of(p, list_nth_int(s_refs, i) as u32);
        let bb = key_bit_of(p, list_nth_int(g_refs, i) as u32);
        if !const_key_same_set_presence(masks, ba, bb) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Direct C-ABI replacement for `sift_agg_const_keys_number` (non-throwing).
pub extern "C" fn sift_agg_const_keys_number(p: *mut c_void, nexprs: c_int) -> c_int {
    let api = query::node_fields::aggplan_info(p);
    let sp = query::node_fields::spec_info(api.spec);
    let nkeys = sp.keys as i32;
    let key_bit = api.key_bit.cast::<i32>();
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

pub(super) fn const_key_groupings_rs(
    p: *mut c_void,
    out: *mut *mut c_void,
) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p);
    let pi = query::planner_info(api.root);
    let proc_gc = pi.group_clause;
    let ql = query::query_lists(pi.parse);
    let tlist = ql.targets;
    let sp = query::node_fields::spec_info(api.spec);
    let nkeys = sp.keys as i32;
    let nsets = sp.sets_count as usize;
    let masks = if nsets > 0 {
        // SAFETY: `set_mask` has `nsets` entries.
        unsafe { core::slice::from_raw_parts(sp.sets.cast::<u32>(), nsets) }
    } else {
        &[]
    };
    let key_bit = api.key_bit.cast::<i32>();

    for i in 0..list_len(proc_gc) {
        // SAFETY: `key_bit` covers `proc_gc`.
        let kb = unsafe { *key_bit.add(i as usize) };
        if kb < nkeys {
            continue;
        }
        let sgc = list_nth(proc_gc, i);
        let ge = pb_op2(backend::core_ops::expr_extract, 15, sgc, tlist)?;
        let c = const_of(ge.p[0]);
        if c.is_null() {
            continue;
        }
        let ci = query::const_info(c.cast_mut());
        if ci.is_null != 0 || const_key_all_sets_have(masks, kb) {
            continue;
        }
        let si = query::tail::sgc_info(sgc);
        let gf = const_key_grouping(si.sort_ref as u32, c)?;
        // SAFETY: `out` is a valid writable `List **`.
        let cur_out = unsafe { *out };
        let mut dup = false;
        for j in 0..list_len(cur_out) {
            let seen = list_nth(cur_out, j);
            if !pg_equal(seen, gf)? {
                continue;
            }
            let sr = query::node_fields::grouping_refs(seen);
            let seen_ref = list_nth_int(sr, 0) as u32;
            if !const_key_same_set_presence(masks, key_bit_of(p, seen_ref), kb) {
                let mut ra = SiftPbLeafArgs::default();
                ra.u[0] = 23; // agg_refused_at(p, AGG_REFUSE_KEY, gf)
                ra.p[0] = p;
                ra.p[1] = gf;
                ra.u[1] = AGG_REFUSE_KEY as u64;
                backend::sift_range::op_sift_call(&mut ra)?;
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
        let nid = query::node_fields::placeholder_id(node);
        for i in 0..list_len(phvs) {
            let phv = list_nth(phvs, i);
            if query::node_fields::placeholder_id(phv) == nid {
                return pg_copy_object(phv);
            }
        }
    }
    pg_expr_mut(node, &mut |child| phv_mut(child, phvs))
}

pub(super) fn const_keys_output_rs(
    root: *mut c_void,
    tlist: *mut c_void,
    scan_tlist: *mut c_void,
    qual: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let pi = query::planner_info(root);
    let ql = query::query_lists(pi.parse);
    let gsets = ql.grouping_sets;
    if gsets.is_null() {
        return Ok(tlist);
    }
    let mut phvs: *mut c_void = ptr::null_mut();
    for i in 0..list_len(tlist) {
        let te = list_nth(tlist, i);
        let ti = query::tail::tle_info(te);
        let k = const_of(ti.expr);
        let gf = output_grouping(gsets, ti.sort_ref as u32, k, scan_tlist)?;
        if gf.is_null() {
            continue;
        }
        let b = pb_op2(backend::core_ops::expr_build, 1, gf, k.cast_mut())?;
        let mut out_expr = b.p[0];
        if node_tag(ti.expr) == TAG_PHV {
            let phv = pg_copy_object(ti.expr)?;
            query::node_fields::set_placeholder_expr(phv, out_expr);
            phvs = pg_lappend(phvs, phv)?;
            out_expr = phv;
        }
        query::node_fields::set_target_expr(te, out_expr);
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

pub fn pt_list_dispatch_rs(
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
        4 => pg_leaf::list_member(l, b_val as usize as *mut c_void)?,
        5 => u64::from(list_member_int(l, b_val as i64 as i32)),
        6 => u64::from(list_member_ptr(l, b_val as usize as *const c_void)),
        7 => pg_lappend(l, b_val as usize as *mut c_void)? as usize as u64,
        11 => pg_leaf::concat(l, b_val as usize as *mut c_void)? as usize as u64,
        12 => pg_leaf::copy_list(l)? as usize as u64,
        14 => pg_leaf::copy_tail(l, b_val as i64)? as usize as u64,
        17 => {
            let _ = pg_leaf::free_list(l)?;
            return Ok(());
        }
        18 => {
            crate::plan::host::client::list_replace(l, b_val as i64, c_val as usize as *mut c_void);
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
    let rti = query::rte_info(rte.cast_mut());
    let relid = rti.relid as u32;
    let inh = (rti.flags & 1) != 0;
    let colname = pg_cat_str(1, relid as u64, att as i64, ptr::null())?; // get_attname(..., true)
    if colname.is_null() {
        return Ok(false);
    }
    let rels = if inh {
        let mut fa = SiftPbLeafArgs::default();
        fa.u[0] = 24; // find_all_inheritors(relid, AccessShareLock, NULL)
        fa.u[1] = relid as u64;
        backend::sift_range::op_sift_call(&mut fa)?;
        fa.p[0]
    } else {
        pg_leaf::oid_list(relid as u64)?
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
            backend::core_ops::tail::cat_oid(&mut na)?;
            na.i[0] as i16
        };
        if !sift_rs_pt_notnull_relkind_ok(relkind, catt) {
            return Ok(false);
        }
        let mut sc = SiftPbLeafArgs::default();
        sc.u[0] = 2; // ATTNUM syscache + attnotnull + sift_att_notnull_validated
        sc.u[1] = oid as u64;
        sc.i[0] = catt as i64;
        backend::core_ops::tail::syscache(&mut sc)?;
        if sc.u[0] == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn all_rewrite_ext(
    _: u32,
    a: u64,
    b: u64,
    _: u64,
    _: i32,
    _: &[u64],
    _: &[i32],
) -> Result<[u64; 4], SiftError> {
    Ok([
        u64::from(rel_att_notnull(a as *const c_void, b as i16)?),
        0,
        0,
        0,
    ])
}

fn rel_att_unique_notnull(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let mut oa = SiftPbLeafArgs::default();
    oa.u[0] = 2; // table_open + check attnotnull + RelationGetIndexList
    oa.u[1] = relid as u64;
    oa.i[0] = attno as i64;
    backend::core_ops::tail::rel_open_close(&mut oa)?;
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
            match backend::core_ops::tail::syscache(&mut sc) {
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
    let _ca = pb_op2(backend::core_ops::tail::rel_open_close, 3, rel, indexes)?;
    loop_err?;
    Ok(ok)
}

pub fn shared_reduce_ext(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    u: &[u64],
    i: &[i32],
) -> Result<[u64; 4], SiftError> {
    let flag = match op {
        1 => rel_att_unique_notnull(a as u32, b as i16)?,
        2 => query::guc_flags().flags & (1 << 5) != 0,
        _ => return crate::plan::tail::order_push::shared_reduce_build_impl(a, b, c, d, u, i),
    };
    Ok([u64::from(flag), 0, 0, 0])
}

pub(super) fn export_note_normal(l: *mut c_void) -> Result<(), SiftError> {
    note_normal_rs(l)
}

pub(super) fn export_normal_cost(l: *mut c_void, k: f64) -> Result<f64, SiftError> {
    Ok(normal_cost_rs(l, k))
}

pub(super) fn export_arm_plan_note(
    ar: *mut c_void,
    p: *mut c_void,
    sc: f64,
    jr: f64,
) -> Result<(), SiftError> {
    arm_plan_note_rs(ar.cast(), p, sc, jr)
}

pub(super) fn export_tid_qual(p: *mut c_void, ri: *mut c_void) -> Result<u64, SiftError> {
    tid_qual_rs(p, ri).map(u64::from)
}

pub(super) fn export_float_factor_sum(a: *mut c_void) -> Result<u64, SiftError> {
    float_factor_sum_rs(a).map(u64::from)
}

pub(super) fn export_agg_kind(a: *mut c_void, k: *mut c_void) -> Result<u64, SiftError> {
    agg_kind_rs(a, k.cast()).map(u64::from)
}

pub(super) fn export_agg_kind_const(a: *mut c_void, g: *mut c_void) -> Result<u64, SiftError> {
    agg_kind_with_const_rs(a, g).map(u64::from)
}

pub(super) fn export_agg_kind_takes(k: u32, t: u32) -> Result<u64, SiftError> {
    agg_kind_takes_rs(k, t).map(u64::from)
}

pub(super) fn export_agg_kind_takes_col(a: *mut c_void, c: bool) -> Result<u64, SiftError> {
    agg_kind_takes_col_rs(a, c).map(u64::from)
}

pub(super) fn export_shared_flatten_vars(
    n: *mut c_void,
    rt: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    pb_op2(backend::sift_range::op_sift_call, 25, n, rt).map(|r| r.p[0])
}
