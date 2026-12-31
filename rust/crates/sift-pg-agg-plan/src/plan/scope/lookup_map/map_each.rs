use super::document::{document_rel, is_isolated};
use super::*;
use crate::guard;
use crate::plan::scope::columns::column_path;
pub use crate::plan::scope::keys_cube::mm_test;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::raw;
use core::mem;
use sift_pg_base::pg::ast::list_iter_oid;
use sift_pg_sys::pg::{PlannerInfo, RelOptInfo};
/* ---- Map-each engine (`agg_plan_scope_map_each.c`) ---- */
/// The relations of a query over the members of a document: the one that lists them, the one with the periods and the others.
#[derive(Debug)]
pub struct MappedRels<'p> {
    pub members: Option<PgRef<'p, RelOptInfo>>,
    pub periods: Option<PgRef<'p, RelOptInfo>>,
    pub others: Vec<i32>,
}
impl<'p> MappedRels<'p> {
    /// `None` when two relations have the same part. With `joined`, others may refer to the members.
    pub fn of(tc: &TryAuxCtx<'p>, joined: bool) -> Result<Option<Self>, SiftError> {
        let root = tc.query.root();
        let mut found = Self { members: None, periods: None, others: Vec::new() };
        for rti in tc.relations().iter() {
            let part = match root.rel(rti) {
                Some(rel) if document_rel(root, rel, joined, false)?.is_some() => found.members.replace(rel),
                Some(rel) if planned(root, rel).values_rows()?.is_some() => found.periods.replace(rel),
                _ => {
                    found.others.push(rti as i32);
                    None
                }
            };
            if part.is_some() {
                return Ok(None);
            }
        }
        let joins = tc.query.root().join_info_list().len();
        Ok((joins < found.others.len() + usize::from(tc.semi.folded != 0)).then_some(found))
    }
}
fn planned(root: PgRef<'_, PlannerInfo>, rel: PgRef<'_, RelOptInfo>) -> PlannedRel {
    PlannedRel { root: root.as_ptr().cast(), rel: rel.as_ptr().cast() }
}
pub fn map_each_setup<'p>(tc: &TryAuxCtx<'p>) -> Result<Option<MappedRels<'p>>, SiftError> {
    let root = tc.query.root();
    let Some(found) = MappedRels::of(tc, false)? else { return Ok(None) };
    let is_free = |rel: PgRef<'_, RelOptInfo>| {
        rel.baserestrictinfo().is_empty() && !rel.has_eclass_joins() && rel.lateral_relids().is_empty()
    };
    let ok = found.members.map_or(Ok(false), |rel| is_isolated(root, rel, tc.relations()))?
        && found.periods.is_none_or(is_free)
        && found.others.len() >= 2
        && (found.periods.is_none() || !outer_join(root.as_ptr().cast())?);
    Ok(ok.then_some(found))
}
pub fn map_fact_ji_check(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const sift_abi::PgNode,
    pairs: *const sift_abi::PgNode,
    period_rel: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let all_base = scope_pg::planner_query(root.cast())?.1;
    let f_ji = scope_pg::relation_shape(fact.cast_mut())?.2;
    let ji_iter = crate::plan::scope::pg_leaf::list_ptrs(f_ji);
    let mut pool = Vec::new();
    let mut jis = Vec::with_capacity(ji_iter.len());
    for item in ji_iter {
        let req0 = nodes::restrict_info_fields(item)?.2;
        let req = bms_intersect(req0, all_base)?;
        let off = pool.len() as u32;
        for r in crate::plan::scope::pg_leaf::bms_members(req) {
            pool.push(r as u32);
        }
        bms_free(req)?;
        jis.push(RtiSpan { off, len: pool.len() as u32 - off });
    }
    let f_id = scope_pg::relation_base(fact.cast_mut())?.0 as u32;
    let p_id = scope_pg::relation_base(pairs.cast_mut())?.0 as u32;
    let pr_id = if period_rel.is_null() { 0 } else { scope_pg::relation_base(period_rel.cast_mut())?.0 as u32 };
    Ok(map_each_fact_joininfo_ok(&pool, f_id, p_id, pr_id, &jis))
}
pub fn map_key_walk(n: u64, map_relid: u32, case_depth: &mut i32, saw_var: &mut bool) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    match t {
        28 | 29 | 11 | 49 | 7 | 6 | 15 | 45 | 46 | 47 => {}
        2 => {
            let ccoll = scope_pg::constant(n, 1)?[0];
            return Ok(nodes::collation_deterministic(ccoll)? == 0);
        }
        1 => {
            let v0 = scope_pg::variable(n, 0)?;
            let v1 = scope_pg::variable(n, 1)?;
            let bad = v0[0] as u32 != map_relid
                || v0[1] as i16 != 1
                || v0[2] != 0
                || nodes::collation_deterministic(v1[2])? == 0;
            *saw_var |= !bad;
            return Ok(bad);
        }
        16 => {
            let coll = nodes::casetestexpr_collation(crate::pg::node_ptr(n))?;
            return Ok(*case_depth <= 0 || nodes::collation_deterministic(coll)? == 0);
        }
        10 | 44 => {
            if nodes::collation_deterministic(u64::from(expr_type_mod_coll(n)?.2))? == 0 {
                return Ok(true);
            }
            *case_depth += 1;
            let kids = cat::walk_expr_children(n)?;
            let mut bad = false;
            for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
                if map_key_walk(item, map_relid, case_depth, saw_var)? {
                    bad = true;
                    break;
                }
            }
            *case_depth -= 1;
            return Ok(bad);
        }
        3 | 17 | 18 => {
            let o3 = nodes::op_expr_fields(n)?.3;
            if nodes::collation_deterministic(o3 as u32 as u64)? == 0
                || nodes::collation_deterministic((o3 >> 32) as u32 as u64)? == 0
            {
                return Ok(true);
            }
        }
        4 => {
            let fe = nodes::func_expr_fields(n)?;
            if fe.2 as u32 == OID_CSTRING
                || nodes::collation_deterministic(fe.3 as u32 as u64)? == 0
                || nodes::collation_deterministic((fe.3 >> 32) as u32 as u64)? == 0
            {
                return Ok(true);
            }
        }
        5 => {
            let coll = nodes::scalar_array_op_fields(n)?.3;
            if nodes::collation_deterministic(coll)? == 0 {
                return Ok(true);
            }
        }
        39 => {
            let mm = nodes::minmaxexpr_minmaxcollid_fields(crate::pg::node_ptr(n))?;
            if nodes::collation_deterministic(mm as u32 as u64)? == 0
                || nodes::collation_deterministic((mm >> 32) as u32 as u64)? == 0
            {
                return Ok(true);
            }
        }
        40 => {
            let colls = nodes::rowcompareexpr_inputcollids(crate::pg::node_ptr(n))?;
            for i_item in unsafe { list_iter_oid(crate::pg::u64_const(colls)) } {
                if nodes::collation_deterministic(u64::from(i_item))? == 0 {
                    return Ok(true);
                }
            }
        }
        12 => {
            let ci = nodes::coerce_via_io_fields(n)?;
            if nodes::guc_independent_type(u64::from(expr_type_mod_coll(ci.0)?.0))? == 0
                || nodes::guc_independent_type(ci.1)? == 0
                || nodes::collation_deterministic(ci.2)? == 0
            {
                return Ok(true);
            }
        }
        14 | 41 | 42 | 13 | 30 | 43 | 31 => {
            if nodes::collation_deterministic(u64::from(expr_type_mod_coll(n)?.2))? == 0 {
                return Ok(true);
            }
        }
        _ => return Ok(true),
    }
    let kids = cat::walk_expr_children(n)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
        if map_key_walk(item, map_relid, case_depth, saw_var)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn map_key_safe(pl: &ScopePlan<'_>, n: *mut sift_abi::PgNode, require_var: bool) -> Result<bool, SiftError> {
    let nd = n;
    let t = tag((nd) as usize as u64)?;
    if nd.is_null()
        || matches!(t, 28 | 29 | 11 | 49)
        || nodes::mutable(nd)? != 0
        || nodes::subplans(nd)? != 0
        || nodes::has_param(nd.cast())? != 0
        || nodes::planned_raises(pl.root.as_ptr().cast(), nd.cast())? != 0
    {
        return Ok(false);
    }
    let m_id = scope_pg::relation_base(raw(pl.map_rel))?.0 as u32;
    let (mut depth, mut saw_var) = (0i32, false);
    let bad = map_key_walk((nd) as usize as u64, m_id, &mut depth, &mut saw_var)?;
    Ok(!bad && (!require_var || saw_var))
}
pub fn eval_map_key_expr(map_relid: u32, key_ptr: *const c_char, expr: u64) -> Result<u64, SiftError> {
    let kc = make_text_const_cstr(key_ptr, DEFAULT_COLLATION_OID)?;
    let sub = cat::cat_ap_var_mut_cb(
        copy_obj(expr)?,
        2,
        u64::from(map_relid),
        1,
        kc,
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0,
    )?
    .0;
    eval_const_node(sub, expr)
}
pub fn map_prepare_cands(
    pl: &mut ScopePlan<'_>,
    cands_out: *mut SiftRsMapMeasCand,
    ncands_out: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(rel) = pl.map_rel else { return Ok(false) };
        let Some(members) = document_rel(pl.root, rel, pl.nlookup_rels > 0, false)? else { return Ok(false) };
        let attno = index_col(pl, members.document.column.as_ptr().cast())?;
        if attno < 1 {
            return Ok(false);
        }
        (pl.map_col, pl.map_is_text) = (attno, members.as_text);
        let columns = pl.columns()?;
        let Some(want_path) = members.document.stored_path(columns, attno, ".*") else { return Ok(false) };
        let br = scope_pg::relation_base(raw(pl.map_rel))?.1;
        for item in crate::plan::scope::pg_leaf::list_ptrs(br) {
            let ri = nodes::restrict_info_fields(item)?;
            if ri.1 != 0 || !map_key_safe(pl, u2p(ri.0), false)? {
                return Ok(false);
            }
        }
        let nmeas = pl.layout.nmeas.max(0) as usize;
        let out_sl = guard::opt_slice_mut(cands_out, nmeas);
        for m in 0..nmeas {
            let vl = pl.layout.meas_path[m] - 1;
            let group = columns.get(vl as usize).and_then(|value| columns.get(value.parent as usize));
            let hit = mm_test(&pl.layout.complete_map_meas.w, m as u32)
                && pl.layout.meas_col[m] == pl.map_col
                && pl.layout.meas_path[m] > 0
                && pl.layout.meas_key[m][0] != 0
                && group.is_some_and(|group| group.kind == 2 && column_path(group) == want_path);
            out_sl[m] = SiftRsMapMeasCand {
                cut0: pl.layout.bin_cut[m][0],
                cut1: pl.layout.bin_cut[m][1],
                path: pl.layout.meas_path[m],
                meas_idx: m as u8,
                scale: pl.layout.meas_scale[m],
                is_float: mm_test(&pl.layout.float_meas.w, m as u32),
                has_bin: mm_test(&pl.layout.bin_meas.w, m as u32),
                matches_group: hit,
            };
        }
        *ncands_out = pl.layout.nmeas;
        Ok(true)
    }
}
pub fn map_slot_passes_quals(pl: &ScopePlan<'_>, slot_m: i32) -> Result<bool, SiftError> {
    let m0 = scope_pg::relation_base(raw(pl.map_rel))?;
    let key_ptr = pl.layout.meas_key[slot_m as usize].as_ptr();
    for item in crate::plan::scope::pg_leaf::list_ptrs(m0.1) {
        let cl = nodes::restrict_info_fields(item)?.0;
        let res = eval_map_key_expr(m0.0 as u32, key_ptr, cl)?;
        let rc = scope_pg::constant(res, 0)?;
        if rc[0] != 0 || (rc[2] & 0xFF) == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn map_eval_slot_row(p: &ScopePlan<'_>, slot_m: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    let m_id = scope_pg::relation_base(raw(p.map_rel))?.0 as u32;
    let key_ptr = p.layout.meas_key[slot_m as usize].as_ptr();
    let mut row = 0u64;
    for e in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(p.map_out_exprs.cast()) } {
        let c = eval_map_key_expr(m_id, key_ptr, e as usize as u64)?;
        row = lappend(row, c)?;
    }
    Ok(u2p(row))
}
pub fn is_empty_text_array(n: u64) -> Result<bool, SiftError> {
    let (t, b) = strip_relabel(n)?;
    if t == 2 {
        let kc = scope_pg::constant(b, 0)?;
        if kc[0] == 0 && kc[1] as u32 == OID_TEXTARRAY {
            return Ok(cat::tail::array_is_empty(kc[2])? != 0);
        }
    }
    Ok(t == 30 && list_len(nodes::arrayexpr_elements(crate::pg::node_ptr(b))?)? == 0)
}
pub fn is_map_var(p: &ScopePlan<'_>, n: u64, attno: i16) -> Result<bool, SiftError> {
    let (t, b) = strip_relabel(n)?;
    if t != 1 {
        return Ok(false);
    }
    let v0 = scope_pg::variable(b, 0)?;
    let m_id = scope_pg::relation_base(raw(p.map_rel))?.0;
    Ok(v0[0] == m_id && v0[1] as i16 == attno && v0[2] == 0)
}
pub fn map_leaf_cast_ok_pg(p: &ScopePlan<'_>, typid: u32) -> Result<bool, SiftError> {
    let path = p.layout.meas_path[p.spec.map_slots[0] as usize];
    if path < 1 {
        return Ok(false);
    }
    let columns = p.columns()?;
    let int_casts = p.documents().is_some_and(|documents| documents.exact_values && documents.int_casts);
    Ok(columns.get(path as usize - 1).is_some_and(|column| map_leaf_cast_ok(column.col_type.into(), typid, int_casts)))
}
pub fn match_map_val_extract(p: &ScopePlan<'_>, n: u64) -> Result<Option<u32>, SiftError> {
    let (t, b) = strip_relabel(n)?;
    if b == 0 {
        return Ok(None);
    }
    let guc = guc_snapshot()?.0;
    let null_cast_raises = (guc & 128) != 0;
    if !p.map_is_text && t == 4 {
        let fe = nodes::func_expr_fields(b)?;
        if list_len(fe.0)? == 1 {
            let fid = fe.1 as u32;
            let rty = fe.2 as u32;
            if matches!(
                fid,
                F_FLOAT8_JSONB | F_NUMERIC_JSONB | F_FLOAT4_JSONB | F_INT8_JSONB | F_INT4_JSONB | F_INT2_JSONB
            ) && !null_cast_raises
                && is_map_var(p, list_first(fe.0)?, 2)?
                && map_leaf_cast_ok_pg(p, rty)?
            {
                return Ok(Some(rty));
            }
            return Ok(None);
        }
    }
    if t != 12 {
        return Ok(None);
    }
    let ci = nodes::coerce_via_io_fields(b)?;
    let typid = ci.1 as u32;
    let (it, inner) = strip_relabel(ci.0)?;
    if inner == 0 || !map_leaf_cast_ok_pg(p, typid)? {
        return Ok(None);
    }
    if p.map_is_text {
        return Ok(if is_map_var(p, inner, 2)? { Some(typid) } else { None });
    }
    if it == 3 || it == 4 {
        let (fn_id, args) = if it == 3 {
            let op = nodes::op_expr_fields(inner)?;
            (nodes::operator_info(op.1)? as u32, op.0)
        } else {
            let fe = nodes::func_expr_fields(inner)?;
            (fe.1 as u32, fe.0)
        };
        let fname = unsafe { guard::cstr_or_empty(cat::tail::function_name(u64::from(fn_id))?.cast::<c_char>()) };
        if fname == "jsonb_extract_path_text"
            && list_len(args)? == 2
            && is_map_var(p, list_first(args)?, 2)?
            && is_empty_text_array(list_nth(args, 1)?)?
            && map_leaf_cast_ok_pg(p, typid)?
        {
            let _ = F_JSONB_EXTRACT_PATH_TEXT;
            return Ok(Some(typid));
        }
    }
    Ok(None)
}
pub fn const_double(c_node: *const sift_abi::PgNode, out: &mut f64) -> Result<bool, SiftError> {
    let kc = scope_pg::constant((c_node.cast_mut()) as usize as u64, 0)?;
    let is_null = kc[0] != 0;
    let typid = kc[1] as u32;
    let (mut iv, mut fv) = (0i64, 0.0f64);
    if !is_null {
        match typid {
            OID_FLOAT8 => fv = f64::from_bits(kc[2]),
            OID_FLOAT4 => fv = f64::from_bits(cat::tail::widen(kc[2])?),
            OID_INT2 => iv = i64::from(kc[2] as i16),
            OID_INT4 => iv = i64::from(kc[2] as i32),
            OID_INT8 => iv = kc[2] as i64,
            _ => {}
        }
    }
    if let Some(d) = const_to_double_exact(typid, is_null, iv, fv) {
        *out = d;
        return Ok(true);
    }
    Ok(false)
}
pub fn map_inspect_bin_node(
    pl: &ScopePlan<'_>,
    kind_out: &mut u8,
    val_out: &mut f64,
    strat_out: &mut i32,
    swapped_out: &mut bool,
    bool_args_out: &mut *const sift_abi::PgNode,
    n_raw: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let n = (n_raw.cast_mut()) as usize as u64;
    let t = tag(n)?;
    if t == 6 {
        let nt = nodes::nulltest_arg_fields(n)?;
        if nt.2 != 0 || match_map_val_extract(pl, nt.0)?.is_none() {
            return Ok(false);
        }
        *kind_out = if nt.1 == 0 { 0 } else { 1 };
        return Ok(true);
    }
    if t == 3 {
        let op = nodes::op_expr_fields(n)?;
        if list_len(op.0)? == 2 {
            let mut l = list_first(op.0)?;
            let mut r = list_nth(op.0, 1)?;
            *swapped_out = tag(l)? == 2;
            if *swapped_out {
                mem::swap(&mut l, &mut r);
            }
            if tag(r)? != 2 || !const_double(u2p(r), val_out)? || match_map_val_extract(pl, l)?.is_none() {
                return Ok(false);
            }
            *kind_out = 2;
            *strat_out = nodes::default_operator_strategy(op.1, u64::from(expr_type_mod_coll(l)?.0))? as i32;
            return Ok(true);
        }
    }
    if t == 7 {
        let be = nodes::boolexpr_args_fields(n)?;
        if be.1 == 0 || be.1 == 1 {
            *kind_out = if be.1 == 0 { 3 } else { 4 };
            *bool_args_out = u2p(be.0);
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn map_agg_inspect(
    p: &ScopePlan<'_>,
    written_raw: *const sift_abi::PgNode,
    a_raw: *const sift_abi::PgNode,
    is_star_out: &mut bool,
    restype_out: &mut u32,
    filter_out: &mut *const sift_abi::PgNode,
    kind_out: &mut u32,
    arg_expr_out: &mut *const sift_abi::PgNode,
    arg_is_map_var_out: &mut bool,
    arg_typid_out: &mut u32,
    plain_valid_out: &mut bool,
) -> Result<(), SiftError> {
    let pl = p;
    let wr = nodes::aggref_args_fields(written_raw.cast_mut())?;
    *restype_out = wr.2 as u32;
    *kind_out = 0;
    *arg_expr_out = ptr::null();
    *arg_is_map_var_out = false;
    *arg_typid_out = 0;
    *plain_valid_out = false;
    if a_raw.is_null() {
        *is_star_out = true;
        *filter_out = u2p(wr.1);
        return Ok(());
    }
    let ar = nodes::aggref_args_fields(a_raw.cast_mut())?;
    *is_star_out = (ar.3 & 4) != 0;
    *filter_out = u2p(ar.1);
    *arg_typid_out = 0;
    let kr = cat::tail::unfiltered_aggregate_kind(a_raw.cast_mut())?;
    *plain_valid_out = list_len(ar.0)? == 1 && (ar.3 & 3) == 0 && kr.0 != 0;
    if *plain_valid_out {
        let arg = nodes::target_entry_fields(list_first(ar.0)?)?.0;
        *kind_out = kr.1 as u32;
        *arg_expr_out = u2p(arg);
        *arg_is_map_var_out = is_map_var(pl, arg, 1)? || is_map_var(pl, arg, 2)?;
        if !*arg_is_map_var_out && let Some(ty) = match_map_val_extract(pl, arg)? {
            *arg_typid_out = ty;
        }
    }
    Ok(())
}
