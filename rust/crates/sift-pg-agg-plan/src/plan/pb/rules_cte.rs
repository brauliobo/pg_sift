use super::backend;
use super::backend::query;
use super::rules::{
    agg_kind_rs, agg_kind_takes_col_rs, agg_kind_takes_rs, agg_kind_with_const_rs,
    float_factor_sum_rs, normal_cost_rs, tid_qual_rs,
};
use super::{
    PB_TAG_AGGREF as TAG_AGGREF, PB_TAG_GROUPINGFUNC as TAG_GROUPINGFUNC,
    PB_TAG_JOINEXPR as TAG_JOINEXPR, PB_TAG_PHV as TAG_PHV, PB_TAG_QUERY as TAG_QUERY,
    PB_TAG_RTE as TAG_RTE, WalkCtrl, list_len, list_member_int, list_nth, list_nth_int, node_tag,
    pg_check_interrupts, pg_copy_object, pg_equal, pg_expr_mut, pg_lappend, walk_query_tree,
};
use crate::plan::consts::{
    AGG_REFUSE_KEY, JOIN_LEFT, QFEAT_EX_DIST_AGG, QFEAT_EX_HAS_AGGS, QFEAT_EX_HAVING_AGGS,
    QFEAT_EX_MULTI_REL, QTW_EXAMINE_RTES_BEFORE, RTE_SUBQUERY_WORD as RTE_SUBQUERY,
};
use crate::plan::consts::{TAG_CONST, TAG_SUBLINK};
use crate::plan::cte::leaf::{PG_SL_ALL, PG_SL_ANY, PG_SL_EXISTS, PG_SL_EXPR};
use crate::plan::host::client::read;
use crate::plan::host::rewrite::throwing;
use crate::plan::host::{inspect, pg};
use crate::plan::tail::order_push;
use crate::plan::tail::plan::sift_rs_pt_notnull_relkind_ok;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_planner::{
    RewriteApplyRoleArgs, const_key_all_sets_have, const_key_same_set_presence, rewrite_apply_role,
    rewrite_pass_at,
};
#[derive(Copy, Clone, Default)]
struct QueryFeatState {
    base: u8,
    extra: u8,
    grouped_sublink: bool,
    all: bool,
    any: bool,
    exists: bool,
    scalar: bool,
}
fn query_features(
    node: *mut sift_abi::PgNode,
    tag: u64,
    st: &mut QueryFeatState,
) -> Result<WalkCtrl, SiftError> {
    if throwing::is_const_list(node) {
        return Ok(WalkCtrl::Skip);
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
        st.grouped_sublink |=
            (flags & (1 << 4)) != 0 && !ql.groups.is_null() && ql.grouping_sets.is_null();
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
        let (rtable, mut nreal) = (qi.rtable, 0);
        for r in
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((rtable).cast()) }
        {
            if inspect::group_entry(r) != 0 {
                continue;
            }
            nreal += 1;
            if nreal >= 2 {
                st.extra |= QFEAT_EX_MULTI_REL;
                break;
            }
        }
        return Ok(WalkCtrl::Recurse);
    }
    if tag == TAG_RTE {
        let rti = query::rte_info(node);
        if rti.kind == RTE_SUBQUERY {
            st.base |= 1 << 1;
        }
        if (rti.flags & 2) != 0 {
            st.base |= 1 << 2; // lateral
        }
        return Ok(WalkCtrl::Skip);
    }
    if tag == TAG_AGGREF {
        let ai = query::tail::aggref_info(node);
        if !ai.distinct.is_null() {
            st.extra |= QFEAT_EX_DIST_AGG;
        }
    }
    if tag == TAG_SUBLINK {
        st.base |= 1 << 0;
        match read::sublink_type(node) {
            PG_SL_ALL => st.all = true,
            PG_SL_ANY => st.any = true,
            PG_SL_EXISTS => st.exists = true,
            PG_SL_EXPR => st.scalar = true,
            _ => {}
        }
    }
    if tag == TAG_JOINEXPR {
        if query::node_fields::join_type(node) == JOIN_LEFT {
            st.base |= 1 << 6;
        }
    }
    Ok(WalkCtrl::Recurse)
}
fn pass_extra_eligible(pass_id: u8, st: QueryFeatState) -> bool {
    match pass_id {
        0 => st.all,
        1 => st.grouped_sublink,
        2 => (st.extra & QFEAT_EX_HAVING_AGGS) != 0,
        3 => (st.extra & QFEAT_EX_DIST_AGG) != 0,
        4 => st.exists || st.any,
        8 => {
            (st.base & ((1 << 0) | (1 << 1) | (1 << 2))) != 0
                || (st.extra & QFEAT_EX_MULTI_REL) != 0
        }
        9 => st.exists || st.any || st.scalar,
        10 => st.exists,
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
    q: *mut sift_abi::PgNode,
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
                walk_query_tree(q, QTW_EXAMINE_RTES_BEFORE, &mut |n, tag| {
                    query_features(n, tag, &mut feats)
                })?;
                dirty = false;
            }
            if (feats.base & req) != req || !pass_extra_eligible(pass_id, feats) {
                continue;
            }
            let hit = match pass_id {
                13 => super::gsets::factor_constants_rs(q)?,
                21 => super::range_win::scope_rewrite_rs(q)?,
                _ => backend::run::path_properties::rewrite_pass(pass_id as u64, q)?,
            };
            if !hit {
                continue;
            }
            dirty = true;
            round_changed = true;
            rewrite_apply_role(RewriteApplyRoleArgs {
                pass_id,
                role,
                scope_keys,
                rows: &mut rows,
                priced: &mut priced,
                keyed: &mut keyed,
                scoped: &mut scoped,
                left_partials: &mut left_partials,
            });
        }
        if !round_changed {
            break;
        }
    }
    if dirty || (feats.base & (1 << 7)) != 0 {
        if backend::run::path_properties::rewrite_pass(99, q)? {
            priced = true;
        }
    }
    priced |= scoped | keyed;
    Ok((rows, priced, keyed, scoped, left_partials))
}
fn const_of(mut e: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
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
fn ref_in_all_sets(sets: *const PgList, ref_id: u32) -> bool {
    if sets.is_null() {
        return false;
    }
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((sets).cast()) } {
        if !list_member_int(item.cast(), ref_id as i32) {
            return false;
        }
    }
    true
}
fn output_grouping(
    sets: *const PgList,
    ref_id: u32,
    key: *const sift_abi::PgNode,
    scan_tlist: *mut PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if ref_id == 0 || key.is_null() || ref_in_all_sets(sets, ref_id) {
        return Ok(ptr::null_mut());
    }
    let gf = const_key_grouping(ref_id, key)?;
    let tm = pg::target_member(gf, scan_tlist.cast())?;
    Ok(if tm.is_null() { ptr::null_mut() } else { gf })
}
pub fn const_keys_as_written_rs(p: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let root = api.root;
    let spec = api.spec;
    let out_rel = api.output;
    let scan_tlist = api.scan_targets;
    let sp = query::node_fields::spec_info(spec);
    if sp.sets_count == 0 {
        return Ok(true);
    }
    let pi = query::planner_info(root.cast());
    let ql = query::query_lists(pi.parse);
    let gsets = ql.grouping_sets;
    let ori = query::rel_info(out_rel.cast());
    let target = ori.target;
    let exprs = ori.target_exprs;
    for i in 0..list_len(exprs.cast()) {
        let e = list_nth(exprs.cast(), i);
        let k = const_of(e);
        if k.is_null() {
            continue;
        }
        let sg = backend::run::sort_group_ref(target, i as i64);
        if !output_grouping(gsets, sg as u32, k, scan_tlist.cast())?.is_null() {
            return Ok(false);
        }
    }
    Ok(true)
}
fn key_bit_of(p: *const sift_abi::PgNode, ref_id: u32) -> i32 {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let pi = query::planner_info(api.root.cast());
    let proc_gc = pi.group_clause;
    let key_bit = api.key_bit.cast::<i32>();
    for i in 0..list_len(proc_gc.cast()) {
        let si = query::tail::sgc_info(list_nth(proc_gc.cast(), i));
        if si.sort_ref as u32 == ref_id {
            return unsafe { *key_bit.add(i as usize) };
        }
    }
    -1
}
pub(crate) fn const_grouping_ok_rs(
    p: *const sift_abi::PgNode,
    gf: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let tm = pg::target_member(gf.cast_mut(), api.scan_targets)?;
    if tm.is_null() {
        return Ok(true);
    }
    let ti = query::tail::tle_info(tm);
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
    let masks = if nsets > 0 {
        unsafe { crate::guard::opt_slice(masks_ptr, nsets) }
    } else {
        &[]
    };
    for i in 0..n {
        let ba = key_bit_of(p, list_nth_int(s_refs.cast(), i) as u32);
        let bb = key_bit_of(p, list_nth_int(g_refs.cast(), i) as u32);
        if !const_key_same_set_presence(masks, ba, bb) {
            return Ok(false);
        }
    }
    Ok(true)
}
pub extern "C" fn sift_agg_const_keys_number(p: *mut c_void, nexprs: c_int) -> c_int {
    let api = query::node_fields::aggplan_info(p.cast());
    let sp = query::node_fields::spec_info(api.spec);
    let nkeys = sp.keys as i32;
    let key_bit = api.key_bit.cast::<i32>();
    let mut nconst = 0i32;
    for i in 0..nexprs {
        let slot = unsafe { &mut *key_bit.add(i as usize) };
        if *slot == -2 {
            *slot = nkeys + nconst;
            nconst += 1;
        }
    }
    nconst
}
pub(super) fn const_key_groupings_rs(
    p: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        let api = query::node_fields::aggplan_info(p);
        let pi = query::planner_info(api.root.cast());
        let proc_gc = pi.group_clause;
        let ql = query::query_lists(pi.parse);
        let tlist = ql.targets;
        let sp = query::node_fields::spec_info(api.spec);
        let nkeys = sp.keys as i32;
        let nsets = sp.sets_count as usize;
        let masks = if nsets > 0 {
            {
                let ptr: *const u32 = sp.sets.cast();
                crate::guard::opt_slice(ptr, nsets)
            }
        } else {
            &[]
        };
        let key_bit = api.key_bit.cast::<i32>();
        for i in 0..list_len(proc_gc.cast()) {
            let kb = *key_bit.add(i as usize);
            if kb < nkeys {
                continue;
            }
            let sgc = list_nth(proc_gc.cast(), i);
            let ge = pg::sort_expression(sgc, tlist.cast())?;
            let c = const_of(ge);
            if c.is_null() {
                continue;
            }
            let ci = query::const_info(c.cast_mut());
            if ci.is_null != 0 || const_key_all_sets_have(masks, kb) {
                continue;
            }
            let si = query::tail::sgc_info(sgc);
            let gf = const_key_grouping(si.sort_ref as u32, c)?;
            let cur_out = *out;
            let mut dup = false;
            for seen in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((cur_out).cast()) {
                if !pg_equal(seen, gf)? {
                    continue;
                }
                let sr = query::node_fields::grouping_refs(seen);
                let seen_ref = list_nth_int(sr.cast(), 0) as u32;
                if !const_key_same_set_presence(masks, key_bit_of(p, seen_ref), kb) {
                    let ra = backend::sift_range::refused_at(p, gf, AGG_REFUSE_KEY as u64)?;
                    return Ok(ra != 0);
                }
                dup = true;
                break;
            }
            if !dup {
                let next = pg_lappend(cur_out, gf)?;
                *out = next;
            }
        }
        Ok(true)
    }
}
fn phv_mut(
    node: *mut sift_abi::PgNode,
    phvs: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if !node.is_null() && node_tag(node) == TAG_PHV {
        let nid = query::node_fields::placeholder_id(node);
        for phv in
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((phvs).cast()) }
        {
            if query::node_fields::placeholder_id(phv) == nid {
                return pg_copy_object(phv);
            }
        }
    }
    pg_expr_mut(node, &mut |child| phv_mut(child, phvs))
}
pub(super) fn const_keys_output_rs(
    root: *mut sift_abi::HostPlannerInfo,
    tlist: *mut PgList,
    scan_tlist: *mut PgList,
    qual: *mut *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pi = query::planner_info(root);
    let ql = query::query_lists(pi.parse);
    let gsets = ql.grouping_sets;
    if gsets.is_null() {
        return Ok(tlist.cast());
    }
    let mut phvs: *mut sift_abi::PgNode = ptr::null_mut();
    for te in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((tlist).cast()) } {
        let ti = query::tail::tle_info(te);
        let k = const_of(ti.expr);
        let gf = output_grouping(gsets, ti.sort_ref as u32, k, scan_tlist)?;
        if gf.is_null() {
            continue;
        }
        let b = backend::run::grouped_key(gf, k.cast_mut())?;
        let mut out_expr = b;
        if node_tag(ti.expr) == TAG_PHV {
            let phv = pg_copy_object(ti.expr)?;
            query::node_fields::set_placeholder_expr(phv, out_expr);
            phvs = pg_lappend(phvs, phv)?;
            out_expr = phv;
        }
        query::node_fields::set_target_expr(te, out_expr);
    }
    let q_in = unsafe { *qual };
    let q_out = phv_mut(q_in, phvs)?;
    unsafe { *qual = q_out };
    phv_mut(tlist.cast(), phvs)
}
fn rel_att_notnull(rte: *const sift_abi::PgNode, att: i16) -> Result<bool, SiftError> {
    if att < 0 {
        return Ok(true);
    }
    if att == 0 {
        return Ok(false);
    }
    let rti = query::rte_info(rte.cast_mut());
    let relid = rti.relid as u32;
    let inh = (rti.flags & 1) != 0;
    let colname = pg::attribute_name(relid as u64, att as i64, 1)?.cast::<core::ffi::c_char>(); // get_attname(..., true)
    if colname.is_null() {
        return Ok(false);
    }
    let rels = if inh {
        backend::sift_range::inheritors(relid as u64)?
    } else {
        pg::oid_list(relid as u64)?
    };
    for oid in unsafe { sift_pg_base::pg::ast::list_iter_oid((rels).cast()) } {
        let relkind = pg::relation_kind(oid as u64)? as c_char;
        let catt = if oid == relid {
            att
        } else {
            pg::attribute_number(oid as u64, colname.cast())? as i16
        };
        if !sift_rs_pt_notnull_relkind_ok(relkind, catt) {
            return Ok(false);
        }
        if pg::lookup_not_null(u64::from(oid), i64::from(catt))? == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn rel_att_unique_notnull(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let (rel, att_ok, indexes) = backend::run::not_null_indexes(relid as u64, attno as i64)?;
    let mut ok = false;
    let mut loop_err = Ok(());
    if att_ok {
        for idxoid in unsafe { sift_pg_base::pg::ast::list_iter_oid((indexes).cast()) } {
            match pg::lookup_index(u64::from(idxoid), i64::from(attno)) {
                Ok(index) => {
                    if index.found != 0
                        && index.flags & 1 != 0
                        && index.flags & 4 != 0
                        && index.keys == 1
                        && index.first == i64::from(attno)
                        && index.flags & 16 != 0
                        && index.flags & 32 != 0
                    {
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
    pg::free_list(indexes)?;
    pg::table_close(rel, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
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
        _ => return order_push::shared_reduce_build_impl(a, b, c, d, u, i),
    };
    Ok([u64::from(flag), 0, 0, 0])
}
pub(super) use backend::sift_range::flatten_join_vars as export_shared_flatten_vars;
fn const_key_grouping(
    ref_id: u32,
    c: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    backend::run::grouping_func(c.cast_mut(), ref_id)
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
        u64::from(rel_att_notnull(a as *const sift_abi::PgNode, b as i16)?),
        0,
        0,
        0,
    ])
}
pub(super) fn export_agg_kind_takes(k: u32, t: u32) -> Result<u64, SiftError> {
    agg_kind_takes_rs(k, t).map(u64::from)
}
pub(super) fn export_normal_cost(
    l: *mut sift_abi::HostRelOptInfo,
    k: f64,
) -> Result<f64, SiftError> {
    Ok(normal_cost_rs(l, k))
}
pub(super) fn export_tid_qual(
    p: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    tid_qual_rs(p, ri).map(u64::from)
}
pub(super) fn export_float_factor_sum(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    float_factor_sum_rs(a).map(u64::from)
}
pub(super) fn export_agg_kind(
    a: *mut sift_abi::PgNode,
    k: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    agg_kind_rs(a, k.cast()).map(u64::from)
}
pub(super) fn export_agg_kind_const(
    a: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    agg_kind_with_const_rs(a, g).map(u64::from)
}
pub(super) fn export_agg_kind_takes_col(
    a: *mut sift_abi::PgNode,
    c: bool,
) -> Result<u64, SiftError> {
    agg_kind_takes_col_rs(a, c).map(u64::from)
}
