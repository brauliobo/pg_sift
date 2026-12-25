//! Rust implementation of `agg_exec_jsonb.c` (`jsonb_check`, `jsonb_exact`,
//! `jsonb_exact_safe`, and `IleExactBridge` replacing `sift_jsonb_exact_pg_cb`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_agg_vexpr::ast_host::PgPtr;
use sift_agg_vexpr::jsonb_exact_ops::{
    ConstSnap, ExactWalkAction, JsonbExactHost, check_cte_body_query, check_exact_expr_node,
    srf_group_path_matches,
};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::ile_pg_entry;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggXElem};
use crate::r3_apv_ffi::ast_bridge::{PgAstBridge, impl_pg_ast_host_forward};
use crate::r3_core_ffi::host_cb::{pg_children, pg_op};

use super::call_raises::node_raises_itself_impl;
use super::pg_leaf::{
    TAG_COERCE_VIA_IO, TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_VAR, copy_object, cstr_ref, ile_op,
    ile_op_bool, ile_op_f64, ile_op_ptr, ile_op_raw, list_append, list_len, list_nth, node_tag,
    nodes_equal, ptr_u64, u64_ptr,
};
use super::safety::{
    aggref_raises_impl, node_may_raise_impl, planned_expr_may_raise_impl,
    query_expr_may_raise_impl, query_qual_may_raise_impl,
};

const ACCESS_SHARE_LOCK: u64 = 1;
const NO_LOCK: u64 = 0;
const RTE_SUBQUERY: u32 = 1;
const RELKIND_PARTITIONED_TABLE: u64 = b'p' as u64;
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_JSONB,
    SIFT_COLT_TEXT,
};
const SAGG_E_RECORDSET: u32 = 1;
const TEXTARRAYOID: u32 = 1009;
const TAG_NULLTEST: i32 = 7;
const TAG_BOOLEANTEST: i32 = 8;
const TAG_SUBLINK: i32 = 14;
const TAG_RANGETBLREF: i32 = 15;
const TAG_QUERY: i32 = 17;
const TAG_SUBPLAN: i32 = 21;
const TAG_SETOP_STMT: i32 = 41;
const SETOP_UNION: u64 = 1;

use super::jsonb::*;
/* ---- 2. jsonb_exact & jsonb_exact_safe ---- */

fn has_non_zero_cost(n: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if matches!(
        node_tag(n)?,
        TAG_SUBLINK | TAG_SUBPLAN | TAG_FUNCEXPR | TAG_COERCE_VIA_IO | TAG_OPEXPR
    ) {
        return Ok(true);
    }
    for ch in pg_children(ptr_u64(n), 0, 0, true)? {
        if has_non_zero_cost(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn indpred_checked_before(
    ir: *mut c_void,
    fact_varno: u32,
    q: *const c_void,
    quals: *const c_void,
) -> Result<bool, SiftError> {
    if (ile_op_raw(125, &[15, ptr_u64(ir)])?[0] & 64) != 0 {
        return Ok(true);
    }
    let preds = ile_op_ptr(125, &[3, ptr_u64(ir)])?;
    let qlist = u64_ptr::<c_void>(pg_op(7, ptr_u64(quals), 0, 0)?);
    for i in 0..list_len(qlist)? {
        let c = list_nth(qlist, i)?;
        if query_expr_may_raise_impl(q.cast_mut(), c)? && !has_non_zero_cost(c)? {
            return Ok(false);
        }
    }
    if quals.is_null() {
        return Ok(false);
    }
    for j in 0..list_len(preds)? {
        let pred = copy_object(list_nth(preds, j)?)?;
        ile_op(40, &[ptr_u64(pred), 0, 1, u64::from(fact_varno)])?;
        let mut matched = false;
        for i in 0..list_len(qlist)? {
            let c = list_nth(qlist, i)?;
            if matches!(node_tag(c)?, TAG_NULLTEST | TAG_BOOLEANTEST | TAG_VAR)
                && pg_op(8, ptr_u64(c), 0, 0)? == 0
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

pub(crate) fn exact_schema_covers_path_impl(
    ir: *mut c_void,
    ops: *const c_void,
    cs: *const c_void,
    heap_att: i16,
    path: *const c_void,
    is_srf: bool,
) -> Result<bool, SiftError> {
    let im = ile_op_raw(125, &[15, ptr_u64(ir)])?;
    let natts = im[2] as usize;
    // SAFETY: `indkey.values` holds `indnatts` entries.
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
        return ile_op_bool(
            226,
            &[
                3,
                ptr_u64(ops),
                3,
                ile_op_raw(411, &[4, ptr_u64(ir)])?[0],
                ind_att as u64,
                ptr_u64(path),
            ],
        );
    }
    if !path.is_null() && list_len(path)? != 1 {
        return Ok(false);
    }
    let want = if path.is_null() {
        None
    } else {
        cstr_ref(ile_op_ptr(14, &[ptr_u64(list_nth(path, 0)?)])?.cast())
    };
    let ncols = ile_op_raw(226, &[8, ptr_u64(cs), 0])?[0] as i32;
    for l in 0..ncols {
        let dw = ile_op_raw(226, &[8, ptr_u64(cs), l as u64])?;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_exact_schema_covers_path(
    ir: *mut c_void,
    ops: *const c_void,
    cs: *const c_void,
    heap_att: i16,
    path: *const c_void,
    is_srf: bool,
) -> bool {
    ile_pg_entry!(false, {
        exact_schema_covers_path_impl(ir, ops, cs, heap_att, path, is_srf)
    })
}

fn index_exact_and_bounded(
    ir: *mut c_void,
    ix: u32,
    fact_varno: u32,
    arm_q: *const c_void,
    arm_quals: *const c_void,
    relid: u32,
    top: *const c_void,
) -> Result<bool, SiftError> {
    let ops = super::util::store_ops_for_oid(ix, false)?;
    if (ile_op_raw(125, &[15, ptr_u64(ir)])?[0] & 4) == 0
        || ops.is_null()
        || !indpred_checked_before(ir, fact_varno, arm_q, arm_quals)?
    {
        return Ok(false);
    }
    let sw = ile_op_raw(226, &[3, ptr_u64(ops), 4, u64::from(ix)])?;
    if sw[0] == 0 {
        return Ok(false);
    }
    let cs = sw[1];
    let ncols = ile_op_raw(226, &[8, cs, 0])?[0] as i32;
    let mut exact: *mut c_void = ptr::null_mut();
    let mut f8: *mut c_void = ptr::null_mut();
    let mut groups: Vec<i32> = Vec::new();
    for l in 0..ncols {
        let dw = ile_op_raw(226, &[8, cs, l as u64])?;
        let kind = (dw[2] & 0xff) as u8;
        let ty = ((dw[2] >> 8) & 0xff) as u8;
        let has_par = ((dw[2] >> 16) & 1) != 0;
        let has_dot = cstr_ref(u64_ptr(dw[3])).is_some_and(|s| s.contains('.'));
        if kind == SIFT_COLK_GROUP {
            groups.push(l);
        } else if kind == SIFT_COLK_SCALAR && (has_par || has_dot) {
            if ty == SIFT_COLT_FLOAT8 || ty == SIFT_COLT_FLOAT4 {
                exact = ile_op_ptr(40, &[ptr_u64(exact), 2, l as u64])?;
                f8 = ile_op_ptr(40, &[ptr_u64(f8), 2, l as u64])?;
            } else if ty != SIFT_COLT_TEXT && ty != SIFT_COLT_JSONB {
                exact = ile_op_ptr(40, &[ptr_u64(exact), 2, l as u64])?;
            }
        }
    }
    let mut ok = (exact.is_null()
        || ile_op_bool(226, &[3, ptr_u64(ops), 0, ptr_u64(ir), 0, ptr_u64(exact)])?)
        && (f8.is_null()
            || ile_op_bool(
                226,
                &[
                    3,
                    ptr_u64(ops),
                    1,
                    ptr_u64(ir),
                    0,
                    ptr_u64(f8),
                    (2.0f64.powi(400)).to_bits(),
                ],
            )?);
    for g in groups {
        if !ok {
            break;
        }
        let mut ch: *mut c_void = ptr::null_mut();
        for l in 0..ncols {
            let dw = ile_op_raw(226, &[8, cs, l as u64])?;
            let par = (dw[2] as i64) >> 24;
            let kind = (dw[2] & 0xff) as u8;
            let ty = ((dw[2] >> 8) & 0xff) as u8;
            if par == i64::from(g)
                && kind == SIFT_COLK_SCALAR
                && ty != SIFT_COLT_TEXT
                && ty != SIFT_COLT_JSONB
            {
                ch = ile_op_ptr(40, &[ptr_u64(ch), 2, l as u64])?;
            }
        }
        ok = ile_op_bool(
            226,
            &[3, ptr_u64(ops), 2, ptr_u64(ir), 0, g as u64, ptr_u64(ch)],
        )?;
        ile_op(23, &[ptr_u64(ch), 5])?;
    }
    ile_op(23, &[ptr_u64(exact), 5])?;
    ile_op(23, &[ptr_u64(f8), 5])?;
    if !ok {
        return Ok(false);
    }
    let mut cx = CExactQueryCx {
        target_relid: relid,
        ir,
        ops,
        cs: u64_ptr(cs),
        stack: ptr::null_mut(),
        allow_float_arith: false,
        bad: false,
    };
    if !arm_q.is_null() && !arm_quals.is_null() {
        cx.stack = list_append(ptr::null_mut(), arm_q.cast_mut())?;
        exact_expr_walk(arm_quals.cast_mut(), &mut cx)?;
        ile_op(38, &[ptr_u64(cx.stack), 11])?;
        cx.stack = ptr::null_mut();
    }
    if !cx.bad && !top.is_null() {
        cx.allow_float_arith = true;
        exact_expr_walk(top.cast_mut(), &mut cx)?;
    }
    Ok(!cx.bad)
}

pub(crate) fn rel_exact_bounded_impl(
    relid: u32,
    fact_varno: u32,
    arm_q: *const c_void,
    arm_quals: *const c_void,
    top: *const c_void,
) -> Result<bool, SiftError> {
    let col_am = ile_op_raw(107, &[])?[1] as u32;
    if relid == 0 || col_am == 0 || ile_op_bool(125, &[8, u64::from(relid)])? {
        return Ok(false);
    }
    let heap = ile_op_ptr(411, &[0, u64::from(relid), ACCESS_SHARE_LOCK])?;
    let rm = ile_op_raw(125, &[14, ptr_u64(heap)])?;
    let mut ok = false;
    if rm[1] != RELKIND_PARTITIONED_TABLE && rm[2] == 0 {
        let ixs = ile_op_ptr(125, &[2, ptr_u64(heap)])?;
        for i in 0..list_len(ixs)? {
            let ix = ile_op(38, &[ptr_u64(ixs), 10, i as u64])? as u32;
            if ile_op(125, &[9, u64::from(ix)])? as u32 != col_am
                || ile_op_bool(125, &[10, u64::from(ix)])?
            {
                continue;
            }
            let ir = ile_op_ptr(411, &[2, u64::from(ix), ACCESS_SHARE_LOCK])?;
            ok = index_exact_and_bounded(ir, ix, fact_varno, arm_q, arm_quals, relid, top)?;
            ile_op(411, &[3, ptr_u64(ir), NO_LOCK])?;
            if ok {
                break;
            }
        }
    }
    ile_op(411, &[1, ptr_u64(heap), NO_LOCK])?;
    Ok(ok)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_exact_bounded(
    relid: u32,
    fact_varno: u32,
    arm_q: *const c_void,
    arm_quals: *const c_void,
    top: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        rel_exact_bounded_impl(relid, fact_varno, arm_q, arm_quals, top)
    })
}

struct BodyWalk {
    top: *const c_void,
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
        let stk_l = crate::r3_core_ffi::host_cb::pg_slice(1, 0, 0, 0, &w.stack, &[])?;
        let mut h = IleExactBridge(PgAstBridge);
        let res = check_cte_body_query(&mut h, n, ptr_u64(w.top), stk_l)?;
        ile_op(38, &[stk_l, 11])?;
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
                let saved = core::mem::take(&mut w.stack);
                for i in 0..list_len(u64_ptr(cstk))? {
                    w.stack.push(ptr_u64(list_nth(u64_ptr(cstk), i)?));
                }
                ile_op(38, &[cstk, 11])?;
                body_raising_walk(cq, w)?;
                w.stack = saved;
            } else {
                body_raising_walk(cq, w)?;
            }
        }
        w.stack.remove(0);
        return Ok(());
    }
    for ch in pg_children(n, 0, 0, true)? {
        if !w.ok {
            break;
        }
        body_raising_walk(ch, w)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cte_body_exact_bounded(
    top: *const c_void,
    parents_top_first: *const c_void,
    cte: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        if top.is_null() || cte.is_null() {
            return Ok(false);
        }
        let cteq = ile_op_raw(37, &[ptr_u64(cte), 14])?[2];
        if node_tag(u64_ptr(cteq))? != TAG_QUERY {
            return Ok(false);
        }
        let mut w = BodyWalk {
            top,
            stack: Vec::new(),
            seen: Vec::new(),
            saw_raising: false,
            ok: true,
        };
        for i in 0..list_len(parents_top_first)? {
            w.stack.insert(0, ptr_u64(list_nth(parents_top_first, i)?));
        }
        body_raising_walk(cteq, &mut w)?;
        Ok(w.ok && w.saw_raising)
    })
}

fn open_exact_host(p: *const c_void) -> Result<*mut c_void, SiftError> {
    let pw = ile_op_raw(226, &[0, ptr_u64(p)])?;
    let is_table = (pw[6] & 1) != 0;
    let ix = u64_ptr::<c_void>(pw[4]);
    let host = ile_op_ptr(125, &[12, pw[3], ACCESS_SHARE_LOCK])?;
    if !is_table && !ix.is_null() && ile_op_raw(37, &[ptr_u64(ix), 21])?[1] != 0 {
        let rw = ile_op_raw(204, &[pw[1]])?;
        let parse = ile_op_raw(37, &[pw[0], 18])?[1];
        let actual = ile_op_ptr(27, &[rw[6]])?;
        let quals = u64_ptr::<c_void>(pg_op(7, ptr_u64(actual), 0, 1)?);
        if !indpred_checked_before(host, rw[0] as u32, u64_ptr(parse), quals)? {
            ile_op(125, &[13, ptr_u64(host), NO_LOCK])?;
            return Ok(ptr::null_mut());
        }
    }
    Ok(host)
}

fn stream_recordset_exact(
    p: *const c_void,
    host: *mut c_void,
    el: &CSiftAggXElem,
) -> Result<bool, SiftError> {
    if el.r#fn != SAGG_E_RECORDSET || el.group_leaf < 0 {
        return Ok(false);
    }
    let pw = ile_op_raw(226, &[0, ptr_u64(p)])?;
    let mut ch: *mut c_void = ptr::null_mut();
    for c in 0..(el.ncols.clamp(0, el.col_leaf.len() as i32) as usize) {
        if !el.col_kind[c]
            && el.col_leaf[c] >= 0
            && el.col_type[c] != TEXTOID
            && el.col_type[c] != JSONBOID
        {
            ch = ile_op_ptr(40, &[ptr_u64(ch), 2, el.col_leaf[c] as u64])?;
        }
    }
    let ok = ile_op_bool(
        226,
        &[
            3,
            pw[5],
            2,
            ptr_u64(host),
            pw[6] & 1,
            el.group_leaf as u64,
            ptr_u64(ch),
        ],
    )?;
    ile_op(23, &[ptr_u64(ch), 5])?;
    Ok(ok)
}

fn ext_stream(x: &CSiftAggExt, s: i32) -> &CSiftAggXElem {
    if s == 0 {
        &x.elem
    } else {
        &x.streams[(s - 1) as usize]
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_tests_exact_safe(p: *const c_void) -> bool {
    ile_pg_entry!(false, {
        if p.is_null() {
            return Ok(false);
        }
        let pw = ile_op_raw(226, &[0, ptr_u64(p)])?;
        let p1 = ile_op_raw(226, &[1, ptr_u64(p)])?;
        let xp = u64_ptr::<CSiftAggExt>(p1[2]);
        if xp.is_null() || pw[7] == 0 || (pw[6] & 4) == 0 {
            return Ok(false);
        }
        // SAFETY: `xp` is valid.
        let x = unsafe { &*xp };
        if !x.unnest || x.ntests == 0 {
            return Ok(false);
        }
        for i in 0..list_len(x.test_quals)? {
            let tq = list_nth(x.test_quals, i)?;
            for j in 0..3 {
                if planned_expr_may_raise_impl(u64_ptr(pw[0]), list_nth(tq, j)?)? {
                    return Ok(false);
                }
            }
        }
        let host = open_exact_host(p)?;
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
                && stream_recordset_exact(p, host, ext_stream(x, xt.stream))?;
            if !ok {
                break;
            }
        }
        ile_op(125, &[13, ptr_u64(host), NO_LOCK])?;
        Ok(ok)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_test_dim_keys_exact_safe(p: *const c_void) -> bool {
    ile_pg_entry!(false, {
        if p.is_null() {
            return Ok(false);
        }
        let pw = ile_op_raw(226, &[0, ptr_u64(p)])?;
        let p1 = ile_op_raw(226, &[1, ptr_u64(p)])?;
        let xp = u64_ptr::<CSiftAggExt>(p1[2]);
        if xp.is_null() || p1[3] == 0 || pw[7] == 0 || (pw[6] & 4) == 0 {
            return Ok(false);
        }
        // SAFETY: `xp` is valid.
        let x = unsafe { &*xp };
        if !x.unnest || x.ntests == 0 {
            return Ok(false);
        }
        let host = open_exact_host(p)?;
        if host.is_null() {
            return Ok(false);
        }
        let mut ok = true;
        for t in 0..(x.ntests.max(0) as usize) {
            let xt = &x.test[t];
            if xt.dim >= x.nmain && xt.doc_leaf < 0 && xt.stream >= 0 && xt.stream <= x.nstreams {
                ok = stream_recordset_exact(p, host, ext_stream(x, xt.stream))?;
                if !ok {
                    break;
                }
            }
        }
        ile_op(125, &[13, ptr_u64(host), NO_LOCK])?;
        Ok(ok)
    })
}

/* ---- IleExactBridge + sift_exact_expr_walker ---- */

fn first_union_arm(sub: u64) -> Result<u64, SiftError> {
    if sub == 0 {
        return Ok(0);
    }
    let mut n = ile_op_raw(37, &[sub, 17])?[4];
    if n == 0 {
        return Ok(sub);
    }
    while node_tag(u64_ptr(n))? == TAG_SETOP_STMT {
        let w = ile_op_raw(37, &[n, 24])?;
        if w[0] != SETOP_UNION || w[1] == 0 {
            return Ok(0);
        }
        n = w[2];
    }
    if node_tag(u64_ptr(n))? != TAG_RANGETBLREF {
        return Ok(0);
    }
    let rti = pg_op(23, n, 0, 0)?;
    let rte = pg_op(22, sub, rti, 0)?;
    if (pg_op(22, rte, 0, 1)? & 0xff) as u32 == RTE_SUBQUERY {
        first_union_arm(pg_op(22, rte, 0, 3)?)
    } else {
        Ok(0)
    }
}

fn shallow_call_raises(n: *mut c_void) -> Result<bool, SiftError> {
    let tag = node_tag(n)?;
    if tag == TAG_FUNCEXPR || tag == TAG_OPEXPR {
        let copy = copy_object(n)?;
        let args = u64_ptr::<c_void>(if tag == TAG_FUNCEXPR {
            pg_op(13, ptr_u64(copy), 0, 1)?
        } else {
            pg_op(12, ptr_u64(copy), 0, 1)?
        });
        for i in 0..list_len(args)? {
            let a = list_nth(args, i)?;
            if node_tag(a)? != TAG_CONST {
                let prm = quiet_param_impl(a)?;
                ile_op(8, &[ptr_u64(args), i as u64, ptr_u64(prm)])?;
            }
        }
        return node_may_raise_impl(copy);
    }
    node_raises_itself_impl(n)
}

pub(crate) struct IleExactBridge(pub PgAstBridge);
impl_pg_ast_host_forward!(IleExactBridge);

impl JsonbExactHost for IleExactBridge {
    fn const_snap(&mut self, n: PgPtr) -> Result<ConstSnap, SiftError> {
        let kv = pg_op(11, n, 0, 0)?;
        let is_null = (kv >> 32) != 0;
        let typid = kv as u32;
        let mut int_val = 0i64;
        let mut f64_val = 0.0f64;
        let mut is_empty_text_array = false;
        if !is_null {
            match typid {
                INT2OID | INT4OID | INT8OID => int_val = pg_op(11, n, 0, 1)? as i64,
                FLOAT4OID => {
                    let raw = ile_op(320, &[n])?;
                    f64_val = ile_op_f64(125, &[17, raw])?;
                }
                FLOAT8OID => f64_val = f64::from_bits(ile_op(320, &[n])?),
                TEXTARRAYOID => {
                    let raw = ile_op(320, &[n])?;
                    let aw = ile_op_raw(307, &[raw])?;
                    is_empty_text_array = ile_op(225, &[14, aw[0]])? == 0;
                    if aw[1] != 0 {
                        super::pg_leaf::pg_free(u64_ptr(aw[0]))?;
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
        let w = ile_op_raw(18, &[n])?;
        Ok((w[0], w[1] as u32))
    }
    fn fieldselect_info(&mut self, n: PgPtr) -> Result<(PgPtr, i16), SiftError> {
        let w = ile_op_raw(41, &[n, 6])?;
        Ok((w[0], w[1] as i64 as i16))
    }
    fn aggref_fnoid(&mut self, n: PgPtr) -> Result<u32, SiftError> {
        Ok(pg_op(16, n, 0, 0)? as u32)
    }
    fn aggref_raises(&mut self, a: PgPtr, q: PgPtr) -> Result<bool, SiftError> {
        Ok(aggref_raises_impl(u64_ptr(a))? && !ile_op_bool(125, &[18, a, q])?)
    }
    fn coalesce_args(&mut self, n: PgPtr) -> Result<PgPtr, SiftError> {
        pg_op(26, n, 0, 0)
    }
    fn nullif_args(&mut self, n: PgPtr) -> Result<PgPtr, SiftError> {
        ile_op(41, &[n, 7])
    }
    fn make_text_const_path(&mut self, const_node: PgPtr) -> Result<PgPtr, SiftError> {
        if node_tag(u64_ptr(const_node))? != TAG_CONST {
            return Ok(0);
        }
        let kv = pg_op(11, const_node, 0, 0)?;
        if (kv >> 32) != 0 || kv as u32 != TEXTOID {
            return Ok(0);
        }
        let cs = ile_op_ptr(311, &[const_node])?;
        let s = ile_op_ptr(13, &[ptr_u64(cs)])?;
        super::pg_leaf::pg_free(cs)?;
        Ok(ptr_u64(list_append(ptr::null_mut(), s)?))
    }
    fn json_build_object_catalog_oid(&mut self) -> Result<u32, SiftError> {
        Ok(ile_op_raw(107, &[])?[2] as u32)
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
        pg_op(21, q, 0, 3)
    }
    fn schema_covers_path(
        &mut self,
        cx: PgPtr,
        att: i16,
        path: PgPtr,
        is_srf: bool,
    ) -> Result<bool, SiftError> {
        // SAFETY: `cx` points to `CExactQueryCx`.
        let c = unsafe { &*u64_ptr::<CExactQueryCx>(cx) };
        exact_schema_covers_path_impl(c.ir, c.ops, c.cs, att, u64_ptr(path), is_srf)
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

fn exact_expr_walk(n: *mut c_void, cx: &mut CExactQueryCx) -> Result<(), SiftError> {
    if n.is_null() || cx.bad {
        return Ok(());
    }
    if node_tag(n)? == TAG_QUERY {
        let saved = cx.stack;
        cx.stack = ile_op_ptr(42, &[ptr_u64(n), ptr_u64(cx.stack)])?;
        let fl = (ile_op(39, &[0, 1])? | ile_op(39, &[0, 7])?) as i32;
        for ch in pg_children(ptr_u64(n), 1, fl, false)? {
            if cx.bad {
                break;
            }
            exact_expr_walk(u64_ptr(ch), cx)?;
        }
        ile_op(43, &[ptr_u64(cx.stack)])?;
        cx.stack = saved;
        return Ok(());
    }
    let mut h = IleExactBridge(PgAstBridge);
    match check_exact_expr_node(
        &mut h,
        ptr_u64(n),
        ptr_u64(cx),
        ptr_u64(cx.stack),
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
    for ch in pg_children(ptr_u64(n), 0, 0, true)? {
        if cx.bad {
            break;
        }
        exact_expr_walk(u64_ptr(ch), cx)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_exact_expr_walker(n: *mut c_void, cx: *mut CExactQueryCx) -> bool {
    ile_pg_entry!(true, {
        // SAFETY: caller provides valid `cx`.
        let c = unsafe { &mut *cx };
        exact_expr_walk(n, c)?;
        Ok(c.bad)
    })
}
