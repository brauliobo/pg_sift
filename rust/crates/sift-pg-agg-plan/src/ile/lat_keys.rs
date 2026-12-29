use super::keys_src::{CSiftAggKey, rel_unique_on_impl};
use super::native;
use super::safety::{agg_node_alone, node_may_raise_impl, outer_refs_node_impl};
use crate::abi::consts::{RTE_RELATION, RTE_SUBQUERY};
use crate::guard;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_AGGREF, TAG_BOOL_TEST, TAG_BOOLEXPR, TAG_CASE_EXPR, TAG_COALESCE,
    TAG_COERCE_VIA_IO, TAG_CONST, TAG_FUNCEXPR, TAG_INDEX_PATH, TAG_JSON_EXPR, TAG_NULLTEST,
    TAG_OPEXPR, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_QUERY, TAG_SCALAR_ARRAY_OP, TAG_SUBLINK,
    TAG_SUBPLAN, TAG_VAR, TAG_WINFUNC, copy_object, expr_type, index_opt_keys, list_append,
    list_copy, list_len, list_nth, node_tag, opexpr_binary, tree_mutate, u64_ptr,
};
use crate::ile::pg::{raise_cte_level, remap_var};
use crate::plan::bridge::ast::PgAstBridge;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::{
    FD_QUERY_DISTINCTCLAUSE, FD_QUERY_GROUPCLAUSE, FD_QUERY_JOINTREE, FD_QUERY_RTABLE,
    FD_QUERY_RTEPERMINFOS, FD_QUERY_SORTCLAUSE, FD_QUERY_TARGETLIST, FD_RANGETBLENTRY_FUNCTIONS,
    FD_RANGETBLENTRY_PERMINFOINDEX, FD_RANGETBLENTRY_SECURITYQUALS,
};
use crate::plan::join::pg::u64_p;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, FIRST_NORMAL_OID};
use sift_agg_vexpr::lateral_keys::{
    key_rels, key_ties, keys_order, keys_query, keys_rows, outer_cols_match,
};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
const LAT_KEYS_TAG_RTE: i32 = 25;
const LAT_KEYS_TAG_ROW_CMP: i32 = 26;
const LAT_KEYS_TAG_MINMAX: i32 = 27;
const LAT_KEYS_TAG_NULLIF: i32 = 29;
const TAG_FIELD_SELECT: i32 = 52;
fn same_col(a: *const sift_abi::PgNode, b: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let va = pg_fields::var_info(a.cast());
    let vb = pg_fields::var_info(b.cast());
    Ok((va & 0xffff_ffff) == (vb & 0xffff_ffff))
}
fn walk_outer_cols(
    n: *mut sift_abi::PgNode,
    cols: &mut *mut PgList,
    ok: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n) {
        TAG_PLACEHOLDER_VAR => {
            *ok = false;
            return Ok(());
        }
        TAG_VAR => {
            let vv = pg_fields::var_info(n.cast());
            let lup = ((vv >> 32) & 0xffff) as u32;
            let att = ((vv >> 16) & 0xffff) as i16;
            if lup > 0 {
                *ok &= lup == 1 && att > 0;
                let mut seen = false;
                for i in 0..list_len((*cols).cast()) {
                    if same_col(list_nth((*cols).cast(), i), n)? {
                        seen = true;
                        break;
                    }
                }
                if *ok && !seen {
                    *cols = list_append(*cols, copy_object(n)?)?;
                }
            }
            return Ok(());
        }
        _ => {}
    }
    for ch in crate::hooks::pg_children_iter(n as usize as u64, 0, 0, false)? {
        walk_outer_cols(u64_ptr(ch), cols, ok)?;
    }
    Ok(())
}
pub fn outer_cols_impl(sub: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut cols = ptr::null_mut();
    let mut ok = true;
    for ch in crate::hooks::pg_children_iter(u64_p(sub), 1, 0, false)? {
        walk_outer_cols(u64_ptr(ch), &mut cols, &mut ok)?;
    }
    Ok(if ok { cols.cast() } else { ptr::null_mut() })
}
pub fn outer_cols_match_impl(cols: *mut PgList, probes: *mut PgList) -> Result<bool, SiftError> {
    let mut h = PgAstBridge;
    outer_cols_match(&mut h, u64_p(cols), u64_p(probes))
}
fn mutate_key_cols(
    node: *mut sift_abi::PgNode,
    is_query: bool,
    cols: *mut PgList,
    up: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    tree_mutate(node, is_query, 0, |n| {
        if node_tag(n) == TAG_VAR {
            let vv = pg_fields::var_info(n.cast());
            if ((vv >> 32) & 0xffff) as u32 == up {
                for i in 0..list_len(cols.cast()) {
                    if same_col(list_nth(cols.cast(), i), n)? {
                        let v = copy_object(n)?;
                        remap_var(v, Some(1), Some((i + 1) as u64), None);
                        return Ok(MutAction::Replace(v));
                    }
                }
            }
        }
        Ok(MutAction::Recurse)
    })
}
pub fn lift_outer_cols_impl(
    sub: *const sift_abi::PgNode,
    map: *const u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ok = true;
    let q = tree_mutate(copy_object(sub)?, true, 0, |n| {
        if node_tag(n) != TAG_VAR {
            return Ok(MutAction::Recurse);
        }
        let v = copy_object(n)?;
        let vv = pg_fields::var_info(v.cast());
        let vno = (vv & 0xffff) as usize;
        let lup = ((vv >> 32) & 0xffff) as u32;
        if lup == 1 {
            let mapped = unsafe { *map.add(vno) };
            ok &= mapped != 0;
            remap_var(v, Some(u64::from(mapped)), None, None);
        } else if lup == 2 {
            remap_var(v, None, None, Some(1));
        } else if lup > 2 {
            ok = false;
            remap_var(v, None, None, None);
        } else {
            remap_var(v, None, None, None);
        }
        Ok(MutAction::Replace(v))
    })?;
    Ok(if ok { q } else { ptr::null_mut() })
}
pub fn subquery_rte_impl(
    sub: *mut sift_abi::PgNode,
    name: *const c_char,
    lateral: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let tl = pg_fields::targets(sub.cast());
    let mut cols: *mut PgList = ptr::null_mut();
    for te in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((tl).cast()) } {
        if (pg_fields::target_info(te.cast()) & 1) == 0 {
            let rn = native::make_ptr(7, te, 2, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let cname = if rn.is_null() {
                c"c".as_ptr().cast_mut().cast::<c_void>()
            } else {
                rn.cast()
            };
            let s = native::string_ptr(cname.cast())?;
            cols = list_append(cols, s)?;
        }
    }
    native::make_ptr(
        8,
        2,
        sub,
        u64::from(lateral),
        name.cast_mut().cast::<c_void>(),
        cols,
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )
}
pub fn remap_columns_impl(
    n: *mut sift_abi::PgNode,
    map: *const u32,
) -> Result<(*mut sift_abi::PgNode, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let out = tree_mutate(n, false, 0, |cur| {
        match node_tag(cur) {
            TAG_VAR => {
                let v = copy_object(cur)?;
                let vv = pg_fields::var_info(v.cast());
                let vno = (vv & 0xffff) as usize;
                let lup = ((vv >> 32) & 0xffff) as u32;
                let mapped = unsafe { *map.add(vno) };
                ok &= lup == 0 && mapped != 0;
                remap_var(v, Some(u64::from(mapped)), None, None);
                return Ok(MutAction::Replace(v));
            }
            TAG_PARAM => {
                if (native_ast::param(cur.cast()) & 0xff) as u32 == PARAM_EXTERN {
                    return Ok(MutAction::Replace(copy_object(cur)?));
                }
                ok = false;
                return Ok(MutAction::Replace(cur));
            }
            TAG_SUBPLAN | TAG_PLACEHOLDER_VAR => {
                ok = false;
            }
            _ => {}
        }
        Ok(MutAction::Recurse)
    })?;
    Ok((out, ok))
}
pub fn keys_query_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgNode,
    quals: *mut PgList,
    cols: *mut PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(keys_query(
        &mut h,
        u64_p(root),
        u64_p(rels),
        u64_p(quals),
        u64_p(cols),
    )?))
}
pub fn keys_order_impl(
    q: *mut sift_abi::PgNode,
    cols: *mut PgList,
    keys: *mut PgList,
    probes: *mut PgList,
    scan: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut h = PgAstBridge;
    keys_order(
        &mut h,
        u64_p(q),
        u64_p(cols),
        u64_p(keys),
        u64_p(probes),
        u64_p(scan.cast_mut()),
    )
}
pub fn keys_rows_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgNode,
    cols: *mut PgList,
) -> Result<f64, SiftError> {
    let mut h = PgAstBridge;
    keys_rows(&mut h, u64_p(root), u64_p(rels), u64_p(cols))
}
pub fn key_rels_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const sift_abi::PgNode,
    at: c_int,
    cols: *mut PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(key_rels(
        &mut h,
        u64_p(root),
        u64_p(sh.cast_mut()),
        at.max(0) as usize,
        u64_p(cols),
    )?))
}
pub fn key_ties_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(key_ties(&mut h, u64_p(root), u64_p(rels))?))
}
pub fn gated_probe_impl(
    probe: *const sift_abi::PgNode,
    gates: *mut PgList,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let cond = u64_ptr::<sift_abi::PgNode>(native_ast::explicit(gates.cast())?);
    let res = copy_object(probe)?;
    let ty = native_ast::expr_type(probe.cast())?;
    let tm = native_ast::typmod(probe.cast())?;
    let coll = native_ast::collation(probe.cast())?;
    let def = native::operand_ptr(16, ty, tm, coll, ptr::null_mut())?;
    Ok(native::make_ptr(8, 0, cond, res, ty, coll, def, 0, ptr::null_mut())?.cast_const())
}
pub fn classify_expr_kind(n: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(match node_tag(n) {
        TAG_VAR => 1,
        TAG_CONST => 2,
        TAG_OPEXPR => 3,
        TAG_FUNCEXPR => 4,
        TAG_BOOLEXPR => match native_ast::bool_kind(n.cast()) {
            0 => 5,
            1 => 6,
            _ => 7,
        },
        TAG_NULLTEST => 8,
        TAG_COERCE_VIA_IO => 9,
        TAG_CASE_EXPR => 10,
        TAG_COALESCE => 11,
        LAT_KEYS_TAG_MINMAX => 12,
        LAT_KEYS_TAG_ROW_CMP => 13,
        TAG_JSON_EXPR => 14,
        TAG_AGGREF => 15,
        TAG_FIELD_SELECT => 16,
        LAT_KEYS_TAG_NULLIF => 17,
        TAG_SCALAR_ARRAY_OP => 18,
        TAG_QUERY => 19,
        LAT_KEYS_TAG_RTE => 20,
        TAG_SUBPLAN => 21,
        TAG_PARAM => 22,
        TAG_PLACEHOLDER_VAR => 23,
        TAG_BOOL_TEST => 24,
        TAG_SUBLINK => 25,
        TAG_WINFUNC => 26,
        _ => 0,
    })
}
pub fn filter_dim_keys_unique(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
    have: *mut sift_abi::PgNode,
    semi_mode: bool,
    is_plain_rel: bool,
) -> Result<bool, SiftError> {
    let rel_relids = native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?[7];
    let both = native::operand_ptr(10, have, rel_relids, 0, ptr::null_mut())?;
    let rw = native::planner_raw(root as *mut _)?;
    let arr = u64_ptr::<*mut sift_abi::PgNode>(rw[4]);
    let arr_sz = rw[5] as i32;
    let mut keys: Vec<CSiftAggKey> = Vec::new();
    let mut h = bitmap(both.cast()).next(-1);
    while h >= 0 {
        if h < arr_sz {
            let hr = unsafe { *arr.add(h as usize) };
            if !hr.is_null() {
                let ji = u64_ptr::<c_void>(native::rel_info_raw(hr as *mut _)?[7]);
                for ri in
                    unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((ji).cast()) }
                {
                    let riw =
                        native::make_raw(13, ri, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
                    if !native::bitmap_bool(riw[1], 2, rel_relids)? {
                        continue;
                    }
                    if !native::expression_bool(riw[1] as usize as *mut sift_abi::PgNode, 7, both)?
                        || node_may_raise_impl(u64_ptr(riw[0]))?
                        || native_ast::volatile((riw[0]) as *const _)? != 0
                    {
                        return Ok(false);
                    }
                    let kw = native::upper_raw(2, ri, 0, 0, 0, 0, 0, 0)?;
                    let op = u64_ptr::<c_void>(kw[0]);
                    if op.is_null() || kw[1] != 0 || keys.len() >= 8 {
                        continue;
                    }
                    let args = pg_fields::op_args(op.cast()).cast::<c_void>();
                    let a = list_nth(args.cast_const().cast(), 0);
                    let b = list_nth(args.cast_const().cast(), 1);
                    let va = native::varnos_ptr(ptr::null_mut(), a as *mut _)?;
                    let vb = native::varnos_ptr(ptr::null_mut(), b as *mut _)?;
                    let k = if native::expression_bool(va, 7, rel_relids)?
                        && native::expression_bool(vb, 7, have)?
                    {
                        a
                    } else if native::expression_bool(vb, 7, rel_relids)?
                        && native::expression_bool(va, 7, have)?
                    {
                        b
                    } else {
                        ptr::null_mut()
                    };
                    if !k.is_null() {
                        keys.push(CSiftAggKey {
                            expr: k.cast(),
                            opno: pg_fields::operator(op.cast()) as u32,
                            collid: pg_fields::op_collation(op.cast()) as u32,
                            null_safe: false,
                        });
                    }
                }
            }
        }
        h = bitmap(both.cast()).next(h);
    }
    let ecs = u64_ptr::<c_void>(rw[2]);
    for ec in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((ecs).cast()) } {
        let ecw = native::equivalence_raw(ec as *mut _)?;
        let ec2 = native::make_raw(10, ec, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
        if (ecw[5] & 1) != 0 || (ecw[5] & 2) != 0 || ec2[0] != 0 || ec2[2] == 0 || (ecw[5] & 4) == 0
        {
            continue;
        }
        let mems = u64_ptr::<c_void>(ecw[3]);
        let mut probe: *const sift_abi::PgNode = ptr::null();
        let mut kexpr: *const sift_abi::PgNode = ptr::null();
        for item in
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((mems).cast()) }
        {
            let emw = native::member_raw(item)?;
            if emw[0] != 0 {
                continue;
            }
            let vr = native::varnos_ptr(root as *mut _, (emw[1]) as *mut _)?;
            if native::expression_bool(vr, 8, 0)?
                || node_may_raise_impl(u64_ptr(emw[1]))?
                || native_ast::volatile((emw[1]) as *const _)? != 0
            {
                continue;
            }
            if native::expression_bool(vr, 7, rel_relids)? && kexpr.is_null() {
                kexpr = u64_ptr(emw[1]);
            } else if native::expression_bool(vr, 7, have)? && probe.is_null() {
                probe = u64_ptr(emw[1]);
            }
        }
        if probe.is_null() || kexpr.is_null() || keys.len() >= 8 {
            continue;
        }
        let opfs = u64_ptr::<c_void>(ec2[1]);
        let pt = expr_type(probe)?;
        let kt = expr_type(kexpr)?;
        let mut eq = 0u32;
        for j in 0..list_len(opfs.cast_const().cast()) {
            let opf = crate::plan::host::client::list_oid(opfs.cast(), j as i64) as u32;
            if opf < FIRST_NORMAL_OID {
                let m = leaf::family_member(
                    u64::from(opf),
                    u64::from(pt),
                    u64::from(kt),
                    BTEQUAL_STRATEGY_NUMBER as u64,
                )? as u32;
                if m != 0 {
                    eq = m;
                    break;
                }
            }
        }
        if eq != 0 && eq < FIRST_NORMAL_OID {
            keys.push(CSiftAggKey {
                expr: kexpr.cast(),
                opno: eq,
                collid: ecw[4] as u32,
                null_safe: false,
            });
        }
    }
    Ok(!keys.is_empty() && (semi_mode || (is_plain_rel && rel_unique_on_impl(rel, &keys)?)))
}
fn keys_rte(
    root: *mut sift_abi::HostPlannerInfo,
    q: *mut sift_abi::PgNode,
    rel: *const sift_abi::PgNode,
    map: *const u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let rti = native::rel_info_raw(rel as *mut _)?[0];
    let rte = copy_object(native::rte_ptr(root as *mut _, rti)?)?;
    let rw = fields::rte((rte).cast());
    if rw[0] == u64::from(RTE_RELATION) || rw[0] == RTE_FUNCTION {
    } else if rw[0] == RTE_CTE {
        if (rw[2] & 2) != 0 {
            return Ok(ptr::null_mut());
        }
        raise_cte_level(rte, 2);
    } else if rw[0] == u64::from(RTE_SUBQUERY) {
        let sub = pg_fields::subquery(rte.cast());
        let rfl = native_ast::rte_flags(rte.cast())?;
        let is_lat = ((rfl >> 19) & 1) != 0;
        if sub.is_null() || (rw[2] & 1) != 0 || is_lat {
            return Ok(ptr::null_mut());
        }
        let qfl = fields::query((sub).cast())[7];
        if (qfl & 2) != 0
            || (qfl & 8) != 0
            || native_ast::volatile(sub.cast())? != 0
            || native::operand_bool(1, sub, 0, 0, ptr::null_mut())?
        {
            return Ok(ptr::null_mut());
        }
        native::operand(0, sub, 2, 1, ptr::null_mut())?;
    } else if rw[0] == RTE_VALUES {
        if native_ast::volatile((rw[5]) as *const _)? != 0
            || native::operand_bool(1, rw[5], 0, 0, ptr::null_mut())?
        {
            return Ok(ptr::null_mut());
        }
    } else {
        return Ok(ptr::null_mut());
    }
    if rw[3] != 0 {
        let rparse = fields::planner((root).cast())[1];
        let rperms = u64_ptr::<c_void>(
            fields::query((rparse as usize as *const sift_abi::PgNode).cast())[2],
        );
        let perm = copy_object(list_nth(rperms.cast_const().cast(), (rw[3] as i32) - 1))?;
        let mut qperms = u64_ptr::<sift_abi::PgNode>(fields::query((q).cast())[2]);
        qperms = list_append(qperms.cast(), perm)?.cast();
        fd_set_ptr(q, FD_QUERY_RTEPERMINFOS, qperms);
        fd_set(
            rte,
            FD_RANGETBLENTRY_PERMINFOINDEX,
            list_len(qperms.cast_const().cast()) as u64,
        );
    }
    fd_set_ptr(
        rte,
        FD_RANGETBLENTRY_SECURITYQUALS,
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    let (fns, ok) = remap_columns_impl(u64_ptr(rw[4]), map)?;
    fd_set_ptr(rte, FD_RANGETBLENTRY_FUNCTIONS, fns);
    Ok(if ok { rte } else { ptr::null_mut() })
}
pub fn keys_query_build(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut PgList,
    quals_in: *mut PgList,
    cols: *mut PgList,
    map: *const u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut quals = list_copy(quals_in)?;
    let q = native::upper_ptr(14, 0, 0, 0, 0, 0, 0, 0)?;
    let mut rtable: *mut PgList = ptr::null_mut();
    let mut from: *mut PgList = ptr::null_mut();
    for rel in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((rels).cast()) } {
        let rte = keys_rte(root, q, rel, map)?;
        if rte.is_null() {
            return Ok(ptr::null_mut());
        }
        rtable = list_append(rtable, rte)?;
        let rtr = native::upper_ptr(16, list_len(rtable.cast()) as u64, 0, 0, 0, 0, 0, 0)?;
        from = list_append(from, rtr)?;
        let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
        for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((br).cast()) }
        {
            let cl = u64_ptr::<c_void>(native::restriction_raw(item)?[0]);
            quals = list_append(quals, cl.cast())?;
        }
    }
    fd_set_ptr(q, FD_QUERY_RTABLE, rtable.cast::<c_void>());
    let mut conds: *mut PgList = ptr::null_mut();
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((quals).cast()) }
    {
        let (r, ok) = remap_columns_impl(item, map)?;
        if ok {
            conds = list_append(conds, r)?;
        }
    }
    let qn = if conds.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<sift_abi::PgNode>(native_ast::explicit(conds.cast())?)
    };
    let jt = native::operand_ptr(19, from, qn, 0, ptr::null_mut())?;
    fd_set_ptr(q, FD_QUERY_JOINTREE, jt);
    let mut tlist: *mut PgList = ptr::null_mut();
    let mut dcl: *mut PgList = ptr::null_mut();
    for i in 0..list_len(cols.cast()) {
        let cv = list_nth(cols.cast(), i);
        let vv = pg_fields::var_info(cv.cast());
        let vno = (vv & 0xffff) as usize;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        let mapped = unsafe { *map.add(vno) };
        let mv = native::var_ptr(
            u64::from(mapped),
            i64::from(vatt) as u64,
            pg_fields::var_type(cv.cast()),
            native_ast::typmod(cv.cast())?,
            pg_fields::var_collation(cv.cast()),
            0,
        )?;
        let nm = format!("sift_col{}\0", i + 1);
        let te = leaf::append_named_target((&raw mut tlist).cast(), mv, &nm)?;
        fd_set_ptr(q, FD_QUERY_TARGETLIST, tlist.cast::<c_void>());
        let sgc = native::upper_ptr(18, q, te, 0, 0, 0, 0, 0)?;
        if sgc.is_null() {
            return Ok(ptr::null_mut());
        }
        dcl = list_append(dcl, sgc)?;
    }
    fd_set_ptr(q, FD_QUERY_DISTINCTCLAUSE, dcl.cast::<c_void>());
    Ok(q)
}
pub fn keys_order_apply(
    q: *mut sift_abi::PgNode,
    cols: *mut PgList,
    keys: *mut PgList,
    probes: *mut PgList,
    scan: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    if node_tag(scan) != TAG_INDEX_PATH {
        return Ok(());
    }
    let pw = native::path_info_raw(scan as *mut _)?;
    let ix = u64_ptr::<c_void>(pw[2]);
    let iclauses = u64_ptr::<c_void>(pw[6]);
    let sfw = native::make_raw(12, ix, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
    if sfw[0] == 0 {
        return Ok(());
    }
    let ix5 = native::join_path_raw(1, ix, 0, 0, 0, 0, 0, 0, 0)?;
    let nk = ix5[1] as usize;
    let (sopfs, revs, nfirsts, colls, ikeys) = unsafe {
        (
            guard::opt_slice(u64_ptr::<u32>(sfw[0]), nk),
            guard::opt_slice(u64_ptr::<bool>(sfw[1]), nk),
            guard::opt_slice(u64_ptr::<bool>(sfw[2]), nk),
            guard::opt_slice(u64_ptr::<u32>(ix5[5]), nk),
            index_opt_keys(ix5[7], nk),
        )
    };
    let dcl = pg_fields::distinct(q.cast());
    let mut scl = pg_fields::sort(q.cast()).cast::<c_void>();
    for c in 0..nk {
        let mut fixed = false;
        for elem in
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((iclauses).cast()) }
        {
            let icw = leaf::node_parts(3, elem)?;
            if icw[0] as usize != c || icw[1] != 0 {
                continue;
            }
            let iqs = u64_ptr::<c_void>(icw[2]);
            for item in
                unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((iqs).cast()) }
            {
                let cl = u64_ptr::<c_void>(native::restriction_raw(item)?[0]);
                let Some((a0, mut rhs, mut opno, _)) = opexpr_binary(cl.cast_const().cast()) else {
                    continue;
                };
                if !native::operand_bool(23, a0, c as u64, ix, ptr::null_mut())? {
                    if !native::operand_bool(23, rhs, c as u64, ix, ptr::null_mut())? {
                        continue;
                    }
                    rhs = a0;
                    opno = native_ast::commutator(u32::from(opno))? as u32;
                }
                if opno != 0
                    && native_ast::strategy(u32::from(opno), (u64::from(sopfs[c])) as u32)? as i32
                        == BTEQUAL_STRATEGY_NUMBER
                    && !native::operand_bool(2, rhs, 0, 0, ptr::null_mut())?
                    && !outer_refs_node_impl(rhs, 0)?
                    && unsafe { agg_node_alone(rhs.cast()) }
                {
                    fixed = true;
                    break;
                }
            }
            if fixed {
                break;
            }
        }
        if fixed {
            continue;
        }
        let mut probe: *mut sift_abi::PgNode = ptr::null_mut();
        let nkp = list_len(keys.cast()).min(list_len(probes.cast()));
        for i in 0..nkp {
            let k = list_nth(keys.cast(), i);
            if node_tag(k) == TAG_VAR
                && i32::from(((pg_fields::var_info(k.cast()) >> 16) & 0xffff) as i16) == ikeys[c]
            {
                probe = list_nth(probes.cast(), i);
                break;
            }
        }
        if probe.is_null()
            || pg_fields::var_collation(probe.cast()) as u32 != colls[c]
            || revs[c]
            || nfirsts[c]
        {
            break;
        }
        let mut sgc: *mut sift_abi::PgNode = ptr::null_mut();
        for i in 0..list_len(cols.cast()) {
            if same_col(list_nth(cols.cast(), i), probe)? {
                sgc = list_nth(dcl, i);
                break;
            }
        }
        if sgc.is_null() {
            break;
        }
        let sortop = fields::sort_group((sgc).cast())[0] as u32;
        let pt = pg_fields::var_type(probe.cast());
        let lt_op =
            leaf::family_member(u64::from(sopfs[c]), pt, pt, BTLESS_STRATEGY_NUMBER as u64)? as u32;
        if sortop >= FIRST_NORMAL_OID || sortop != lt_op {
            break;
        }
        scl = native::change_ptr(scl, 7, sgc, 0)?.cast();
    }
    fd_set_ptr(q, FD_QUERY_SORTCLAUSE, scl);
    if !scl.is_null() {
        fd_set_ptr(q, FD_QUERY_GROUPCLAUSE, dcl);
        fd_set_ptr(
            q,
            FD_QUERY_DISTINCTCLAUSE,
            ptr::null_mut::<sift_abi::PgNode>(),
        );
    }
    Ok(())
}
pub use super::root_pg_cb::ile_root_pg_cb;
use crate::abi::consts::PARAM_EXTERN;
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION, RTE_VALUES};
pub fn key_cols_query_impl(
    sub: *const sift_abi::PgNode,
    cols: *mut PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    mutate_key_cols(copy_object(sub)?, true, cols, 1)
}
pub fn key_cols_impl(
    n: *mut sift_abi::PgNode,
    cols: *mut PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    mutate_key_cols(n, false, cols, 0)
}
