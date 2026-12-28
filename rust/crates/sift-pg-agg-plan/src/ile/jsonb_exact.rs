use super::call_raises::node_raises_itself_impl;
use super::native;
use super::safety::{
    aggref_raises_impl, node_may_raise_impl, planned_expr_may_raise_impl,
    query_expr_may_raise_impl, query_qual_may_raise_impl,
};
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
use crate::guard::opt_slice;
use crate::hooks::pg_children_iter;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_COERCE_VIA_IO, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_QUERY,
    TAG_RANGETBLREF, TAG_SUBLINK, TAG_SUBPLAN, TAG_VAR, copy_object, cstr_ref, list_append,
    list_len, list_nth, node_tag, nodes_equal, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::host::client;
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::mem;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_JSONB,
    SIFT_COLT_TEXT,
};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::jsonb_exact::{
    ConstSnap, ExactWalkAction, JsonbExactHost, check_cte_body_query, check_exact_expr_node,
    srf_group_path_matches,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXElem};
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
const JSONB_EXACT_TAG_BOOLEANTEST: i32 = 8;
const TAG_SET_COMBINE_STMT: i32 = 41;
const SET_COMBINE_UNION: u64 = 1;
use super::jsonb::*;
use crate::abi::consts::{RELKIND_PARTITIONED_TABLE, RTE_SUBQUERY, SAGG_E_RECORDSET, TEXTARRAYOID};
/* ---- 2. jsonb_exact & jsonb_exact_safe ---- */
fn has_non_zero_cost(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if matches!(
        node_tag(n)?,
        TAG_SUBLINK | TAG_SUBPLAN | TAG_FUNCEXPR | TAG_COERCE_VIA_IO | TAG_OPEXPR
    ) {
        return Ok(true);
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, true)? {
        if has_non_zero_cost(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn indpred_checked_before(
    ir: *mut sift_abi::PgNode,
    fact_varno: u32,
    q: *const sift_abi::PgNode,
    quals: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if (native::relation_raw(15, ir, 0)?[0] & 64) != 0 {
        return Ok(true);
    }
    let preds = native::relation_ptr(3, ir, 0)?;
    let qlist = u64_ptr::<c_void>(native_ast::implicit(quals.cast())?);
    for i in 0..list_len(qlist.cast_const().cast())? {
        let c = list_nth(qlist.cast_const().cast(), i)?;
        if query_expr_may_raise_impl(q.cast_mut(), c)? && !has_non_zero_cost(c)? {
            return Ok(false);
        }
    }
    if quals.is_null() {
        return Ok(false);
    }
    for j in 0..list_len(preds)? {
        let pred = copy_object(list_nth(preds, j)?)?;
        leaf::change_vars(pred, 1, u64::from(fact_varno))?;
        let mut matched = false;
        for i in 0..list_len(qlist.cast_const().cast())? {
            let c = list_nth(qlist.cast_const().cast(), i)?;
            if matches!(
                node_tag(c)?,
                TAG_NULLTEST | JSONB_EXACT_TAG_BOOLEANTEST | TAG_VAR
            ) && native_ast::volatile(c.cast())? == 0
                && !query_expr_may_raise_impl(q.cast_mut(), c)?
                && nodes_equal(c, pred)?
            {
                matched = true;
                break;
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn exact_schema_covers_path_impl(
    ir: *mut sift_abi::PgNode,
    ops: *const sift_abi::PgNode,
    cs: *const sift_abi::PgNode,
    heap_att: i16,
    path: *const PgList,
    is_srf: bool,
) -> Result<bool, SiftError> {
    let im = native::relation_raw(15, ir, 0)?;
    let natts = im[2] as usize;
    let iks = unsafe { opt_slice(u64_ptr::<i16>(im[4]), natts) };
    let mut ind_att = -1i32;
    for (i, &k) in iks.iter().enumerate() {
        if k == heap_att {
            ind_att = (i + 1) as i32;
            break;
        }
    }
    if ind_att <= 0 || cs.is_null() {
        return Ok(false);
    }
    if !is_srf {
        return native::json_bool(
            3,
            ops.cast_mut(),
            3,
            native::close_raw(4, ir, 0)?[0],
            ind_att as u64,
            path.cast_mut(),
            0,
        );
    }
    if !path.is_null() && list_len(path.cast())? != 1 {
        return Ok(false);
    }
    let want = if path.is_null() {
        None
    } else {
        cstr_ref(native::string_value_ptr(list_nth(path.cast(), 0)?)?.cast())
    };
    let ncols = native::json_raw(8, cs.cast_mut(), 0, 0, 0, 0, 0)?[0] as i32;
    for l in 0..ncols {
        let dw = native::json_raw(8, cs.cast_mut(), l as u64, 0, 0, 0, 0)?;
        if (dw[1] as i64 as i32) == ind_att && (dw[2] & 0xff) as u8 == SIFT_COLK_GROUP {
            if let Some(cp) = cstr_ref(u64_ptr(dw[3])) {
                if srf_group_path_matches(cp, want) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
fn index_exact_and_bounded(
    ir: *mut sift_abi::PgNode,
    ix: u32,
    fact_varno: u32,
    arm_q: *const sift_abi::PgNode,
    arm_quals: *const PgList,
    relid: u32,
    top: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ops = super::util::store_ops_for_oid(ix, false)?;
    if (native::relation_raw(15, ir, 0)?[0] & 4) == 0
        || ops.is_null()
        || !indpred_checked_before(ir, fact_varno, arm_q, arm_quals.cast())?
    {
        return Ok(false);
    }
    let sw = native::json_raw(3, ops, 4, u64::from(ix), 0, 0, 0)?;
    if sw[0] == 0 {
        return Ok(false);
    }
    let cs = sw[1] as usize as *mut sift_abi::PgNode;
    let ncols = native::json_raw(8, cs, 0, 0, 0, 0, 0)?[0] as i32;
    let mut exact: *mut sift_abi::PgNode = ptr::null_mut();
    let mut f8: *mut sift_abi::PgNode = ptr::null_mut();
    let mut groups: Vec<i32> = Vec::new();
    for l in 0..ncols {
        let dw = native::json_raw(8, cs, l as u64, 0, 0, 0, 0)?;
        let kind = (dw[2] & 0xff) as u8;
        let ty = ((dw[2] >> 8) & 0xff) as u8;
        let has_par = ((dw[2] >> 16) & 1) != 0;
        let has_dot = cstr_ref(u64_ptr(dw[3])).is_some_and(|s| s.contains('.'));
        if kind == SIFT_COLK_GROUP {
            groups.push(l);
        } else if kind == SIFT_COLK_SCALAR && (has_par || has_dot) {
            if ty == SIFT_COLT_FLOAT8 || ty == SIFT_COLT_FLOAT4 {
                exact = native::change_ptr(exact, 2, l as u64, 0)?;
                f8 = native::change_ptr(f8, 2, l as u64, 0)?;
            } else if ty != SIFT_COLT_TEXT && ty != SIFT_COLT_JSONB {
                exact = native::change_ptr(exact, 2, l as u64, 0)?;
            }
        }
    }
    let mut ok = (exact.is_null() || native::json_bool(3, ops, 0, ir, 0, exact, 0)?)
        && (f8.is_null() || native::json_bool(3, ops, 1, ir, 0, f8, (2.0f64.powi(400)).to_bits())?);
    for g in groups {
        if !ok {
            break;
        }
        let mut ch: *mut sift_abi::PgNode = ptr::null_mut();
        for l in 0..ncols {
            let dw = native::json_raw(8, cs, l as u64, 0, 0, 0, 0)?;
            let par = (dw[2] as i64) >> 24;
            let kind = (dw[2] & 0xff) as u8;
            let ty = ((dw[2] >> 8) & 0xff) as u8;
            if par == i64::from(g)
                && kind == SIFT_COLK_SCALAR
                && ty != SIFT_COLT_TEXT
                && ty != SIFT_COLT_JSONB
            {
                ch = native::change_ptr(ch, 2, l as u64, 0)?;
            }
        }
        ok = native::json_bool(3, ops, 2, ir, 0, g as u64, ch)?;
        bms_free(ch)?;
    }
    bms_free(exact)?;
    bms_free(f8)?;
    if !ok {
        return Ok(false);
    }
    let mut cx = CExactQueryCx {
        target_relid: relid,
        ir: ir.cast(),
        ops: ops.cast_const().cast(),
        cs: cs.cast_const().cast(),
        stack: ptr::null_mut(),
        allow_float_arith: false,
        bad: false,
    };
    if !arm_q.is_null() && !arm_quals.is_null() {
        cx.stack = list_append(ptr::null_mut(), arm_q.cast_mut())?;
        exact_expr_walk(arm_quals.cast_mut().cast(), &mut cx)?;
        crate::plan::host::pg::free_list(cx.stack.cast())?;
        cx.stack = ptr::null_mut();
    }
    if !cx.bad && !top.is_null() {
        cx.allow_float_arith = true;
        exact_expr_walk(top.cast_mut(), &mut cx)?;
    }
    Ok(!cx.bad)
}
pub fn rel_exact_bounded_impl(
    relid: u32,
    fact_varno: u32,
    arm_q: *const sift_abi::PgNode,
    arm_quals: *const PgList,
    top: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let col_am = native::catalog_raw()?[1] as u32;
    if relid == 0 || col_am == 0 || native::relation_bool(8, u64::from(relid), 0)? {
        return Ok(false);
    }
    let heap = native::close_ptr(0, u64::from(relid), ACCESS_SHARE_LOCK as u64)?;
    let rm = native::relation_raw(14, heap, 0)?;
    let mut ok = false;
    if rm[1] != RELKIND_PARTITIONED_TABLE && rm[2] == 0 {
        let ixs = native::relation_ptr(2, heap, 0)?;
        for i in 0..list_len(ixs)? {
            let ix = client::list_oid(ixs.cast(), i as i64) as u32;
            if leaf::access_method(u64::from(ix))? as u32 != col_am
                || native::relation_bool(10, u64::from(ix), 0)?
            {
                continue;
            }
            let ir = native::close_ptr(2, u64::from(ix), ACCESS_SHARE_LOCK as u64)?;
            ok = index_exact_and_bounded(ir, ix, fact_varno, arm_q, arm_quals, relid, top)?;
            leaf::close_index(ir, NO_LOCK as u64)?;
            if ok {
                break;
            }
        }
    }
    leaf::close_table(heap, NO_LOCK as u64)?;
    Ok(ok)
}
pub unsafe extern "C" fn sift_agg_rel_exact_bounded(
    relid: u32,
    fact_varno: u32,
    arm_q: *const c_void,
    arm_quals: *const PgList,
    top: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        rel_exact_bounded_impl(relid, fact_varno, arm_q.cast(), arm_quals, top.cast())
    })
}
struct BodyWalk {
    top: *const sift_abi::PgNode,
    stack: Vec<u64>,
    seen: Vec<u64>,
    saw_raising: bool,
    ok: bool,
}
fn body_raising_walk(n: u64, w: &mut BodyWalk) -> Result<(), SiftError> {
    if n == 0 || !w.ok {
        return Ok(());
    }
    if node_tag(u64_ptr(n))? == TAG_QUERY {
        if w.seen.contains(&n) {
            return Ok(());
        }
        w.seen.push(n);
        w.stack.insert(0, n);
        let stk_l = crate::hooks::pg_node_list(&w.stack, false)?;
        let mut h = IleExactBridge(PgAstBridge);
        let res = check_cte_body_query(&mut h, n, u64_p(w.top.cast_mut()), stk_l)?;
        crate::plan::host::pg::free_list(stk_l as *mut sift_abi::PgNode)?;
        w.saw_raising |= res.saw_raising;
        if !res.ok {
            w.ok = false;
            w.stack.remove(0);
            return Ok(());
        }
        for (cq, cstk) in res.children {
            if !w.ok {
                break;
            }
            if cstk != 0 {
                let saved = mem::take(&mut w.stack);
                for i in 0..list_len(u64_ptr(cstk))? {
                    w.stack.push(u64_p(list_nth(u64_ptr(cstk), i)?));
                }
                crate::plan::host::pg::free_list(cstk as *mut sift_abi::PgNode)?;
                body_raising_walk(cq, w)?;
                w.stack = saved;
            } else {
                body_raising_walk(cq, w)?;
            }
        }
        w.stack.remove(0);
        return Ok(());
    }
    for ch in pg_children_iter(n, 0, 0, true)? {
        if !w.ok {
            break;
        }
        body_raising_walk(ch, w)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_cte_body_exact_bounded(
    top: *const c_void,
    parents_top_first: *const PgList,
    cte: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        if top.is_null() || cte.is_null() {
            return Ok(false);
        }
        let cteq = fields::cte((cte.cast_mut()).cast())[2];
        if node_tag(u64_ptr(cteq))? != TAG_QUERY {
            return Ok(false);
        }
        let mut w = BodyWalk {
            top: top.cast(),
            stack: Vec::new(),
            seen: Vec::new(),
            saw_raising: false,
            ok: true,
        };
        for i in 0..list_len(parents_top_first.cast())? {
            w.stack
                .insert(0, u64_p(list_nth(parents_top_first.cast(), i)?));
        }
        body_raising_walk(cteq, &mut w)?;
        Ok(w.ok && w.saw_raising)
    })
}
fn open_exact_host(p: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pw = native::json_raw(0, p.cast_mut(), 0, 0, 0, 0, 0)?;
    let is_table = (pw[6] & 1) != 0;
    let ix = u64_ptr::<c_void>(pw[4]);
    let host = native::relation_ptr(12, pw[3], ACCESS_SHARE_LOCK as u64)?;
    if !is_table && !ix.is_null() && fields::index((ix).cast())[1] != 0 {
        let rw = native::rel_info_raw((pw[1]) as *mut _)?;
        let parse = fields::planner(((pw[0]) as usize as *const sift_abi::PgNode).cast())[1]
            as usize as *mut sift_abi::PgNode;
        let actual = native::clauses_ptr((rw[6]) as *mut _)?;
        let quals = u64_ptr::<c_void>(native_ast::explicit(actual.cast())?);
        if !indpred_checked_before(host, rw[0] as u32, parse, quals.cast_const().cast())? {
            leaf::unlock_relation(host, NO_LOCK as u64)?;
            return Ok(ptr::null_mut());
        }
    }
    Ok(host)
}
fn stream_recordset_exact(
    p: *const sift_abi::PgNode,
    host: *mut sift_abi::PgNode,
    el: &CSiftAggXElem,
) -> Result<bool, SiftError> {
    if el.r#fn != SAGG_E_RECORDSET || el.group_leaf < 0 {
        return Ok(false);
    }
    let pw = native::json_raw(0, p.cast_mut(), 0, 0, 0, 0, 0)?;
    let mut ch: *mut sift_abi::PgNode = ptr::null_mut();
    for c in 0..(el.ncols.clamp(0, el.col_leaf.len() as i32) as usize) {
        if !el.col_kind[c]
            && el.col_leaf[c] >= 0
            && el.col_type[c] != TEXTOID
            && el.col_type[c] != JSONBOID
        {
            ch = native::change_ptr(ch, 2, el.col_leaf[c] as u64, 0)?;
        }
    }
    let ok = native::json_bool(3, pw[5], 2, host, pw[6] & 1, el.group_leaf as u64, ch)?;
    bms_free(ch)?;
    Ok(ok)
}
fn ext_stream(x: &CSiftAggExt, s: i32) -> &CSiftAggXElem {
    if s == 0 {
        &x.elem
    } else {
        &x.streams[(s - 1) as usize]
    }
}
pub unsafe extern "C" fn sift_agg_unnest_tests_exact_safe(p: *const c_void) -> bool {
    ile_pg_entry!(false, {
        if p.is_null() {
            return Ok(false);
        }
        let pw = native::json_raw(0, p.cast_mut(), 0, 0, 0, 0, 0)?;
        let p1 = native::json_raw(1, p.cast_mut(), 0, 0, 0, 0, 0)?;
        let xp = u64_ptr::<CSiftAggExt>(p1[2]);
        if xp.is_null() || pw[7] == 0 || (pw[6] & 4) == 0 {
            return Ok(false);
        }
        let x = unsafe { &*xp };
        if !x.unnest || x.ntests == 0 {
            return Ok(false);
        }
        for i in 0..list_len(x.test_quals.cast_const().cast())? {
            let tq = list_nth(x.test_quals.cast_const().cast(), i)?;
            for j in 0..3 {
                if planned_expr_may_raise_impl(u64_ptr(pw[0]), list_nth(tq, j)?)? {
                    return Ok(false);
                }
            }
        }
        let host = open_exact_host(p.cast())?;
        if host.is_null() {
            return Ok(false);
        }
        let mut ok = true;
        for t in 0..(x.ntests.max(0) as usize) {
            let xt = &x.test[t];
            ok = !xt.joined
                && xt.doc_leaf < 0
                && xt.stream >= 0
                && xt.stream <= x.nstreams
                && stream_recordset_exact(p.cast(), host, ext_stream(x, xt.stream))?;
            if !ok {
                break;
            }
        }
        leaf::unlock_relation(host, NO_LOCK as u64)?;
        Ok(ok)
    })
}
pub unsafe extern "C" fn sift_agg_test_dim_keys_exact_safe(p: *const c_void) -> bool {
    ile_pg_entry!(false, {
        if p.is_null() {
            return Ok(false);
        }
        let pw = native::json_raw(0, p.cast_mut(), 0, 0, 0, 0, 0)?;
        let p1 = native::json_raw(1, p.cast_mut(), 0, 0, 0, 0, 0)?;
        let xp = u64_ptr::<CSiftAggExt>(p1[2]);
        if xp.is_null() || p1[3] == 0 || pw[7] == 0 || (pw[6] & 4) == 0 {
            return Ok(false);
        }
        let x = unsafe { &*xp };
        if !x.unnest || x.ntests == 0 {
            return Ok(false);
        }
        let host = open_exact_host(p.cast())?;
        if host.is_null() {
            return Ok(false);
        }
        let mut ok = true;
        for t in 0..(x.ntests.max(0) as usize) {
            let xt = &x.test[t];
            if xt.dim >= x.nmain && xt.doc_leaf < 0 && xt.stream >= 0 && xt.stream <= x.nstreams {
                ok = stream_recordset_exact(p.cast(), host, ext_stream(x, xt.stream))?;
                if !ok {
                    break;
                }
            }
        }
        leaf::unlock_relation(host, NO_LOCK as u64)?;
        Ok(ok)
    })
}
/* ---- IleExactBridge + sift_exact_expr_walker ---- */
fn first_union_arm(sub: u64) -> Result<u64, SiftError> {
    if sub == 0 {
        return Ok(0);
    }
    let mut n =
        fields::query((sub as usize as *const sift_abi::PgNode).cast())[4] as usize as *mut PgNode;
    if n.is_null() {
        return Ok(sub);
    }
    while node_tag(n.cast::<c_void>().cast_const().cast())? == TAG_SET_COMBINE_STMT {
        let w = fields::set_operation((n).cast());
        if w[0] != SET_COMBINE_UNION || w[1] == 0 {
            return Ok(0);
        }
        n = w[2] as usize as *mut PgNode;
    }
    if node_tag(n.cast::<c_void>().cast_const().cast())? != TAG_RANGETBLREF {
        return Ok(0);
    }
    let rti = native_ast::rtindex(n.cast_const());
    let rte = pg_fields::rte(sub as *const _, (rti) as u32).cast::<PgNode>();
    if (native_ast::rte_flags(rte.cast_const())? & 0xff) as u32 == RTE_SUBQUERY {
        first_union_arm(native_ast::subquery(rte.cast_const()))
    } else {
        Ok(0)
    }
}
fn shallow_call_raises(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let tag = node_tag(n)?;
    if tag == TAG_FUNCEXPR || tag == TAG_OPEXPR {
        let copy = copy_object(n)?;
        let args = if tag == TAG_FUNCEXPR {
            pg_fields::func_args(copy.cast())
        } else {
            pg_fields::op_args(copy.cast()).cast::<c_void>().cast()
        };
        for i in 0..list_len(args)? {
            let a = list_nth(args, i)?;
            if node_tag(a)? != TAG_CONST {
                let prm = quiet_param_impl(a)?;
                client::list_replace(args.cast(), i as i64, prm);
            }
        }
        return node_may_raise_impl(copy);
    }
    node_raises_itself_impl(n)
}
#[derive(Debug)]
pub struct IleExactBridge(pub PgAstBridge);
impl_pg_ast_host_forward!(IleExactBridge);
impl JsonbExactHost for IleExactBridge {
    fn const_snap(&mut self, n: PgPtr) -> Result<ConstSnap, SiftError> {
        let kv = pg_fields::const_info(n as *const _);
        let is_null = (kv >> 32) != 0;
        let typid = kv as u32;
        let mut int_val = 0i64;
        let mut f64_val = 0.0f64;
        let mut is_empty_text_array = false;
        if !is_null {
            match typid {
                INT2OID | INT4OID | INT8OID => int_val = pg_fields::const_int(n as *const _) as i64,
                FLOAT4OID => {
                    let raw = leaf::constant_value(n as usize as *mut sift_abi::PgNode)?;
                    f64_val = native::relation_f64(17, raw, 0)?;
                }
                FLOAT8OID => {
                    f64_val =
                        f64::from_bits(leaf::constant_value(n as usize as *mut sift_abi::PgNode)?)
                }
                TEXTARRAYOID => {
                    let raw = leaf::constant_value(n as usize as *mut sift_abi::PgNode)?;
                    let aw = native::array_raw(raw)?;
                    is_empty_text_array = leaf::array_length(aw[0])? == 0;
                    if aw[1] != 0 {
                        crate::ile::pg::pg_free(u64_ptr(aw[0]))?;
                    }
                }
                _ => {}
            }
        }
        Ok(ConstSnap {
            is_null,
            typid,
            int_val,
            f64_val,
            is_empty_text_array,
        })
    }
    fn first_union_arm(&mut self, sub: PgPtr) -> Result<PgPtr, SiftError> {
        first_union_arm(sub)
    }
    fn coerce_io_info(&mut self, n: PgPtr) -> Result<(PgPtr, u32), SiftError> {
        let w = native::coercion_raw(n as *mut _)?;
        Ok((w[0], w[1] as u32))
    }
    fn fieldselect_info(&mut self, n: PgPtr) -> Result<(PgPtr, i16), SiftError> {
        let w = native::state_raw(
            n as usize as *mut sift_abi::PgNode,
            6,
            0,
            ptr::null_mut(),
            0,
        )?;
        Ok((w[0], w[1] as i64 as i16))
    }
    fn aggref_fnoid(&mut self, n: PgPtr) -> Result<u32, SiftError> {
        Ok(pg_fields::agg_info(n as *const _) as u32)
    }
    fn aggref_raises(&mut self, a: PgPtr, q: PgPtr) -> Result<bool, SiftError> {
        Ok(aggref_raises_impl(u64_ptr(a))? && !native::relation_bool(18, a, q)?)
    }
    fn coalesce_args(&mut self, n: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(native_ast::coalesce_args(n as *const _))
    }
    fn nullif_args(&mut self, n: PgPtr) -> Result<PgPtr, SiftError> {
        leaf::nullif_args(n as usize as *mut sift_abi::PgNode)
    }
    fn make_text_const_path(&mut self, const_node: PgPtr) -> Result<PgPtr, SiftError> {
        if node_tag(u64_ptr(const_node))? != TAG_CONST {
            return Ok(0);
        }
        let kv = pg_fields::const_info(const_node as *const _);
        if (kv >> 32) != 0 || kv as u32 != TEXTOID {
            return Ok(0);
        }
        let cs = native::text_ptr(const_node as *mut _)?;
        let s = native::string_ptr(cs as *mut _)?;
        crate::ile::pg::pg_free(cs)?;
        Ok(u64_p(list_append(ptr::null_mut(), s)?))
    }
    fn json_build_object_catalog_oid(&mut self) -> Result<u32, SiftError> {
        Ok(native::catalog_raw()?[2] as u32)
    }
    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        node_may_raise_impl(u64_ptr(n))
    }
    fn node_raises_itself(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        node_raises_itself_impl(u64_ptr(n))
    }
    fn shallow_call_raises(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        shallow_call_raises(u64_ptr(n))
    }
    fn query_expr_may_raise(&mut self, q: PgPtr, n: PgPtr) -> Result<bool, SiftError> {
        query_expr_may_raise_impl(u64_ptr(q), u64_ptr(n))
    }
    fn query_qual_may_raise(&mut self, q: PgPtr, quals: PgPtr) -> Result<bool, SiftError> {
        query_qual_may_raise_impl(u64_ptr(q), u64_ptr(quals))
    }
    fn query_jointree_quals(&mut self, q: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(native_ast::quals(q as *const _))
    }
    fn schema_covers_path(
        &mut self,
        cx: PgPtr,
        att: i16,
        path: PgPtr,
        is_srf: bool,
    ) -> Result<bool, SiftError> {
        let c = unsafe { &*u64_ptr::<CExactQueryCx>(cx) };
        exact_schema_covers_path_impl(
            c.ir.cast(),
            c.ops.cast(),
            c.cs.cast(),
            att,
            u64_ptr(path),
            is_srf,
        )
    }
    fn rel_exact_bounded(
        &mut self,
        relid: u32,
        varno: u32,
        arm_q: PgPtr,
        arm_quals: PgPtr,
        top: PgPtr,
    ) -> Result<bool, SiftError> {
        rel_exact_bounded_impl(
            relid,
            varno,
            u64_ptr(arm_q),
            u64_ptr(arm_quals),
            u64_ptr(top),
        )
    }
}
fn exact_expr_walk(n: *mut sift_abi::PgNode, cx: &mut CExactQueryCx) -> Result<(), SiftError> {
    if n.is_null() || cx.bad {
        return Ok(());
    }
    if node_tag(n)? == TAG_QUERY {
        let saved = cx.stack;
        cx.stack = (native::cons_ptr(n as *mut _, cx.stack as *mut _)?).cast();
        let fl = (leaf::examine_rtes()? | leaf::skip_aliases()?) as i32;
        for ch in pg_children_iter(u64_p(n), 1, fl, false)? {
            if cx.bad {
                break;
            }
            exact_expr_walk(u64_ptr(ch), cx)?;
        }
        leaf::delete_first(cx.stack)?;
        cx.stack = saved;
        return Ok(());
    }
    let mut h = IleExactBridge(PgAstBridge);
    match check_exact_expr_node(
        &mut h,
        u64_p(n),
        u64_p(ptr::from_mut(cx).cast::<c_void>()),
        u64_p(cx.stack),
        cx.target_relid,
        cx.allow_float_arith,
    )? {
        ExactWalkAction::Bad => {
            cx.bad = true;
            return Ok(());
        }
        ExactWalkAction::SafeSkipChildren => return Ok(()),
        ExactWalkAction::SafeRecurse => {}
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, true)? {
        if cx.bad {
            break;
        }
        exact_expr_walk(u64_ptr(ch), cx)?;
    }
    Ok(())
}
