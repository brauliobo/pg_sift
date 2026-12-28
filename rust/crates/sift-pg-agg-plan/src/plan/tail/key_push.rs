#![cfg(feature = "host-pg")]
use crate::hooks::sift_like_longest_run;
use crate::plan::abi::rewrite::{
    BOOLEAN_EQUAL_OP, CAggPlan, CSiftAggCompileSnap, REWRITE_TAG_BOOL_TEST as TAG_BOOL_TEST,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SIFT_LIKE_INFIX_MIN,
    agg_vatt_is_json, agg_vatt_is_presence, agg_vatt_raises, zero_col,
};
use crate::plan::bridge::ast_helpers::{
    CollectUnionArmsImplArgs, collect_union_arms_impl, single_rel_query_impl, sort_clause_impl,
};
use crate::plan::bridge::pg::{
    bms_is_empty, bms_is_member, bms_make_singleton, copy_object, expr_type_mod_coll, lappend,
    lappend_int, lappend_oid, lcons, list_len, list_make1, list_make1_int, list_make1_oid,
    list_make2, list_nth, list_nth_int, list_nth_oid, list_to_vec, make_alias, make_and_qual,
    make_ands_explicit, make_bool_const, make_const, make_int4_const, make_int8_const,
    make_null_test, make_opclause, make_rtr, make_string_node, make_tlist_entry, make_var,
    pstrdup_bytes, rt_fetch, run_pg, tag_of, tlist_add,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::INDEX_VAR;
use crate::plan::cte::cols;
use crate::plan::cte::cols_api;
use crate::plan::host::client::read;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::pb::exports::join::sift_agg_tests_contains_quals;
use crate::plan::qual::exports::{sift_agg_contains_quals, sift_agg_json_presence};
use crate::plan::qual::filter::index_qual_impl;
use crate::plan::rewrites::flat::run_key_eq;
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use crate::plan::tail::plan::upsert_fcol_rs;
use crate::plan::tail::rows_out::placeholder_values_impl;
use crate::plan::unnest::elements_quals::sift_agg_unnest_elem_qual;
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_qual;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::{BOOLOID, INT8OID, TEXTOID};
use sift_cost::plan_tail::{prednorm::escape_like_infix, run_plan_tail_entry};
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_planner::plan_tail::{freg_commit_slot, is_xflag_vatt, plan_presence_qual};
fn add_mark_group_key(
    g: *mut sift_abi::PgNode,
    rti: u32,
    inner: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut tl = read::query_target_list(g).cast::<c_void>();
    let resno = (list_len(tl.cast()) + 1) as i16;
    let nm = pstrdup_bytes(format!("mk{resno}").as_bytes())?;
    let key =
        make_tlist_entry(copy_object(inner)?, resno, nm, false)? as usize as *mut sift_abi::PgNode;
    tl = (lappend(tl.cast(), key as usize as u64)?).cast();
    set::target_list(g, tl.cast());
    let sgc = crate::plan::host::pg::make_or_copy(7, ptr::null_mut())?;
    let ops = catalog::sort_operators(u64::from(expr_type_mod_coll(inner)?.0), 1)?;
    let sref = throwing::assign_group_ref(key, tl.cast())? as u32;
    set::sort_operators(
        sgc,
        u64::from(sref),
        (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32),
    );
    set::hashable(sgc, ops[2]);
    let gc = lappend(read::query_group_clause(g).cast(), sgc as usize as u64)?;
    set::group_clause(g, gc);
    Ok(throwing::var_from_entry(u64::from(rti), key)?)
}
struct BuildGroupedSubArgs {
    g: *mut sift_abi::PgNode,
    rte: *mut sift_abi::PgNode,
    rti: u32,
    eqs: *mut sift_abi::PgNode,
    rest: *mut sift_abi::PgNode,
    extra_in: *mut sift_abi::PgNode,
    extra_out: *mut sift_abi::PgNode,
    extra_op: u32,
    extra_coll: u32,
}
fn build_grouped_sub(
    BuildGroupedSubArgs {
        g,
        rte,
        rti,
        eqs,
        rest,
        extra_in,
        extra_out,
        extra_op,
        extra_coll,
    }: BuildGroupedSubArgs,
) -> Result<(u64, u64), SiftError> {
    let (mut names, mut on, mut mark_col) = (
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
        0u64,
    );
    set::query_quals(
        g,
        if rest.is_null() {
            0
        } else {
            make_ands_explicit(rest)?
        },
    );
    for eq in list_to_vec(eqs.cast())? {
        let (_, inv, _) = run_key_eq(eq)?;
        let eo = nodes::operator(eq as usize as *mut sift_abi::PgNode);
        let a0 = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 0)?.cast::<c_void>();
        let a1 = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
        let inner_left = throwing::strip_relabel(a0.cast())? == inv;
        let outer = copy_object(if inner_left { a1.cast() } else { a0.cast() })?;
        let _ = throwing::increment_levels(outer, (-1i64) as u64, 1)?;
        let v = add_mark_group_key(g, rti, if inner_left { a0.cast() } else { a1.cast() })?;
        let (l, r) = if inner_left { (v, outer) } else { (outer, v) };
        on = (lappend(
            on.cast(),
            make_opclause(eo[0] as u32, BOOLOID, l, r, (eo[2] >> 32) as u32)?,
        )?)
        .cast();
        if mark_col == 0 {
            mark_col = copy_object(v as usize as *mut sift_abi::PgNode)?;
        }
    }
    if !extra_in.is_null() {
        let q0 = read::from_quals(read::query_jointree(g));
        let nq = make_and_qual(
            q0.cast(),
            make_null_test(copy_object(extra_in)?, true, -1)? as usize as *mut sift_abi::PgNode,
        )?;
        set::query_quals(g, nq);
        let v = add_mark_group_key(g, rti, extra_in)?;
        on = lappend(
            on.cast(),
            make_opclause(extra_op, BOOLOID, copy_object(extra_out)?, v, extra_coll)?,
        )?
        .cast();
        mark_col = copy_object(v as usize as *mut sift_abi::PgNode)?;
    }
    for te in list_to_vec(read::query_target_list(g))? {
        let t = nodes::target_entry(te);
        let nm = if t[3] != 0 {
            t[3] as usize as *mut sift_abi::PgNode
        } else {
            pstrdup_bytes(format!("c{}", t[1] as i64).as_bytes())?
        };
        names = lappend(names.cast(), throwing::make_string(nm)?)?.cast();
    }
    set::rte_kind(rte, 2);
    set::subquery(rte, g);
    set::rte_flags(rte, 0, 1);
    set::eref(rte, make_alias(b"sift_mark", names.cast())?);
    Ok(((on) as usize as u64, mark_col))
}
fn unnest_left_join_impl(
    q: *mut sift_abi::PgNode,
    sl: u64,
    is_count: bool,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    let g = copy_object((read::sublink_select(sl as usize as *mut sift_abi::PgNode)).cast())?
        as usize as *mut sift_abi::PgNode;
    let rte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let jrte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let rref = crate::plan::host::pg::make_or_copy(3, ptr::null_mut())?;
    let j = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
    let rti = (list_len(read::query_rtable(q).cast()) + 1) as u32;
    if !is_count {
        set::target_list(g, ptr::null_mut());
    }
    set::alias(
        rte,
        make_alias(
            if is_count { b"sift_cnt" } else { b"sift_mark" },
            ptr::null_mut(),
        )?,
    );
    let mut rt = lappend(read::query_rtable(q).cast(), rte as usize as u64)?;
    set::rte_kind(jrte, 3);
    set::join_type(jrte, 1);
    set::eref(jrte, make_alias(b"unnamed_join", ptr::null_mut())?);
    set::rte_flags(jrte, 0, 1);
    rt = lappend(rt, jrte as usize as u64)?;
    set::rtable(q, rt);
    let jrti = list_len(rt);
    set::range_index(rref, u64::from(rti));
    let fl = read::from_list(read::query_jointree(q)).cast::<c_void>();
    let larg = if list_len(fl.cast()) == 1 {
        list_nth(fl.cast(), 0)?.cast::<c_void>()
    } else {
        crate::plan::bridge::pg::make_from_expr(fl.cast(), 0)?.cast()
    };
    set::join_identity(j, 1, jrti as u64);
    set::join_args(j, larg as usize as u64, rref as usize as u64);
    let (on, mark) = build_grouped_sub(BuildGroupedSubArgs {
        g,
        rte,
        rti,
        eqs: in_u64[0] as usize as *mut sift_abi::PgNode,
        rest: in_u64[1] as usize as *mut sift_abi::PgNode,
        extra_in: in_u64[2] as usize as *mut sift_abi::PgNode,
        extra_out: in_u64[3] as usize as *mut sift_abi::PgNode,
        extra_op: in_u64[4] as u32,
        extra_coll: in_u64[5] as u32,
    })?;
    set::join_quals(j, make_ands_explicit(on as usize as *mut sift_abi::PgNode)?);
    set::from_list(q, list_make1(j)?);
    if is_count {
        let gtl = read::query_target_list(g).cast::<c_void>();
        if gtl.is_null() {
            return Ok([sl, 0, 0, 0]);
        }
        let cnt = throwing::var_from_entry(u64::from(rti), list_nth(gtl.cast(), 0)?.cast())?;
        set::var_nulling(cnt, bms_make_singleton(jrti)?);
        let ce = crate::plan::host::pg::make_or_copy(13, ptr::null_mut())?;
        set::coalesce_type(ce, u64::from(INT8OID), 0);
        set::coalesce_args(ce, list_make2(cnt, make_int8_const(0)?)?);
        return Ok([ce as usize as u64, 1, 0, 0]);
    }
    set::var_nulling(mark, bms_make_singleton(jrti)?);
    Ok([make_null_test(mark, true, -1)?, 1, 0, 0])
}
fn presence_qual(
    p: *mut CAggPlan,
    c: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = unsafe { &*p };
    let is_bt = tag_of(c) == TAG_BOOL_TEST;
    let bt_type = if is_bt {
        read::boolean_test(c) as i32
    } else {
        0
    };
    let uk = cols::plan_unnest_keys_rs(p.cast())?;
    let Some(has) = plan_presence_qual(!ap.xseed.is_null(), uk, is_bt, bt_type) else {
        return Ok(ptr::null_mut());
    };
    let arg = if is_bt {
        read::boolean_arg(c)
    } else {
        c.cast()
    };
    let attno = if tag_of(arg.cast()) == TAG_VAR
        && agg_vatt_is_presence(read::var_attno(arg) as i64 as i32)
    {
        read::var_attno(arg) as i64 as i32
    } else {
        let rel = plan_rel_impl(p)?;
        invoke::int_ptr_ptr(
            sift_agg_json_presence as *mut sift_abi::PgNode,
            (&raw const rel).cast_mut().cast(),
            arg.cast(),
        )? as i64 as i32
    };
    if attno == 0 {
        return Ok(ptr::null_mut());
    }
    let relid = (nodes::relation(ap.rel.cast())[0] & 0xFFFF) as u32;
    let op = make_opclause(
        BOOLEAN_EQUAL_OP,
        BOOLOID,
        make_var(relid, attno as i16, BOOLOID, -1, 0, 0)?,
        make_bool_const(has, false)?,
        0,
    )?;
    index_qual_impl(p, op)
}
fn filter_qual(
    p: *mut CAggPlan,
    c: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = unsafe { &*p };
    let on_elem = if !ap.elem_rel.is_null() {
        let erelid = (nodes::relation(ap.elem_rel.cast())[0] & 0xFFFF) as i32;
        let vnos = throwing::varnos(ap.root.cast(), c, u64::MAX)?;
        bms_is_member(erelid, vnos.cast())?
    } else {
        false
    };
    if on_elem {
        return Ok(invoke::ptr_ptr_ptr(
            sift_agg_unnest_elem_qual as *mut sift_abi::PgNode,
            p.cast(),
            c,
        )?);
    }
    let pq = presence_qual(p, c)?;
    if !pq.is_null() {
        return Ok(pq);
    }
    let jt = cols_api::plan_json_vars_or_test_rs(p.cast(), (c) as usize as u64, true, true)?;
    index_qual_impl(p, jt)
}
fn derived_qual(
    p: *mut CAggPlan,
    e: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if expr_type_mod_coll(e)?.0 != BOOLOID {
        return Ok(ptr::null_mut());
    }
    let mut col = zero_col();
    if !cols_api::pg_derived_col_rs(p.cast(), e, false, (&raw mut col).cast())? {
        return Ok(ptr::null_mut());
    }
    let slot = upsert_fcol_rs(unsafe { &mut (*p).spec }, &col);
    if slot == 0 {
        return Ok(ptr::null_mut());
    }
    let bt = crate::plan::host::pg::make_or_copy(10, ptr::null_mut())?;
    set::boolean_arg(bt, make_int4_const(slot)?);
    set::boolean_test(bt, 0);
    Ok(bt)
}
fn run_filter_pt(
    entry: u32,
    p: *mut CAggPlan,
    clause: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let snap_cell = core::cell::RefCell::new(unsafe {
        MaybeUninit::<CSiftAggCompileSnap>::zeroed().assume_init()
    });
    let _ext = PtRestHost::bind(|_op, a, b, _c, d, _u, _i| {
        let mut out = [0u64; 4];
        match d {
            2 => out[0] = (filter_qual(p, a as usize as *mut sift_abi::PgNode)?) as usize as u64,
            3 => out[0] = cols_api::plan_json_vars_or_test_rs(p.cast(), a, true, false)?,
            4 => {
                out[0] = (invoke::ptr_ptr_ptr(
                    sift_agg_unnest_test_qual as *mut sift_abi::PgNode,
                    p.cast(),
                    a as usize as *mut sift_abi::PgNode,
                )?) as usize as u64
            }
            5 => {
                let rel = plan_rel_impl(p)?;
                let mut rest = ptr::null_mut::<sift_abi::PgNode>();
                let quals = invoke::ptr_ptr_ptr_ptr(
                    sift_agg_tests_contains_quals as *mut sift_abi::PgNode,
                    p.cast(),
                    a as usize as *mut sift_abi::PgNode,
                    (&raw mut rest).cast(),
                )?;
                let tests = if !quals.is_null() && !rest.is_null() {
                    invoke::ptr_ptr_ptr(
                        sift_agg_contains_quals as *mut sift_abi::PgNode,
                        (&raw const rel).cast_mut().cast(),
                        rest.cast(),
                    )?
                } else {
                    ptr::null_mut::<sift_abi::PgNode>().cast()
                };
                out = [
                    (quals) as usize as u64,
                    (rest) as usize as u64,
                    (tests) as usize as u64,
                    0,
                ];
            }
            6 => out[0] = derived_qual(p, a as usize as *mut sift_abi::PgNode)? as usize as u64,
            7 => out[0] = (index_qual_impl(p, a)?) as usize as u64,
            8 => unsafe { (*p).in_filter = a != 0 },
            9 => {
                let att = a as i64 as i32;
                out = [
                    u64::from(agg_vatt_is_json(att)),
                    u64::from(agg_vatt_raises(att)),
                    u64::from(is_xflag_vatt(b as u32 == INDEX_VAR, att)),
                    0,
                ];
            }
            10 => out[0] = u64::from(unsafe { !(*p).tests.is_null() }),
            11 => {
                let mut g = snap_cell.borrow_mut();
                let _ = invoke::compile_snapshot(p.cast(), (&raw mut *g).cast())?;
            }
            12 => {
                let g = snap_cell.borrow();
                crate::plan::star::plan::star_compile_restore(
                    p.cast(),
                    (&raw const *g).cast_mut().cast(),
                )?;
            }
            _ => {}
        }
        Ok(out)
    });
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(entry, &host, &[clause], &mut out)?;
    Ok(out[0] as usize as *mut sift_abi::PgNode)
}
pub fn tests_bool_qual_impl(
    p: *mut CAggPlan,
    clause: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    run_filter_pt(18, p, clause)
}
pub fn compile_filter_impl(p: *mut CAggPlan, mut filter: u64) -> Result<Option<i32>, SiftError> {
    unsafe {
        let (ok, nf) = placeholder_values_impl(p, filter)?;
        if !ok {
            return Ok(None);
        }
        filter = nf;
        let mut snap: CSiftAggCompileSnap = MaybeUninit::zeroed().assume_init();
        let _ = invoke::compile_snapshot(p.cast(), (&raw mut snap).cast())?;
        let orig = filter;
        filter = cols_api::plan_json_vars_or_test_rs(p.cast(), orig, false, true)?;
        let mut quals = run_filter_pt(19, p, filter)?;
        let mut reg_res = if !quals.is_null() {
            invoke::register_qual(p.cast(), quals)?
        } else {
            Default::default()
        };
        if quals.is_null() || reg_res.ok == 0 {
            crate::plan::star::plan::star_compile_restore(
                p.cast(),
                (&raw const snap).cast_mut().cast(),
            )?;
            filter = cols_api::plan_json_vars_or_test_rs(p.cast(), orig, false, true)?;
            let dq = derived_qual(p, filter as usize as *mut sift_abi::PgNode)?;
            quals = if !dq.is_null() {
                list_make1(dq)?
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            reg_res = if !quals.is_null() {
                invoke::register_qual(p.cast(), quals)?
            } else {
                Default::default()
            };
            if quals.is_null() || reg_res.ok == 0 {
                crate::plan::star::plan::star_compile_restore(
                    p.cast(),
                    (&raw const snap).cast_mut().cast(),
                )?;
                return Ok(None);
            }
        }
        let ap = &mut *p;
        let Some((append_new, fclause)) =
            freg_commit_slot(reg_res.id as i64 as i32, ap.spec.nfilters)
        else {
            crate::plan::star::plan::star_compile_restore(
                p.cast(),
                (&raw const snap).cast_mut().cast(),
            )?;
            return Ok(None);
        };
        if append_new {
            ap.spec.filter = (lappend(ap.spec.filter.cast(), (quals) as usize as u64)?).cast();
            ap.spec.nfilters += 1;
        }
        Ok(Some(fclause))
    }
}
fn build_or_saop_from_vals(
    key: u64,
    opno: u32,
    inputcollid: u32,
    arrtype: u32,
    vals: &[u64],
) -> Result<u64, SiftError> {
    let first = nodes::constant(vals[0] as usize as *mut sift_abi::PgNode);
    let ctype = first[0] as u32;
    let ctm = first[1] as i64 as i32;
    let ccoll = first[2] as u32;
    let ti = catalog::type_layout(u64::from(ctype))?;
    let (typlen, typbyval, typalign) = (ti.0 as i64 as i32, ti.1 != 0, ti.2 as u8);
    let mut elems = sift_host::StackVec::<usize, 32>::with_capacity(vals.len());
    let mut nulls = sift_host::StackVec::<bool, 32>::with_capacity(vals.len());
    let mut has_null = false;
    let use_map = vals.len() > 16;
    let mut buckets: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for &vp in vals {
        let k = nodes::constant(vp as usize as *mut sift_abi::PgNode);
        if ((k[2] >> 32) & 1) != 0 {
            if !has_null {
                has_null = true;
                elems.push(0);
                nulls.push(true);
            }
            continue;
        }
        let mut dup = false;
        if !use_map {
            for (idx, &el) in elems.iter().enumerate() {
                if !nulls[idx]
                    && catalog::datum_equal(
                        el as u64,
                        k[3],
                        u64::from(typbyval),
                        typlen as i64 as u64,
                    )? != 0
                {
                    dup = true;
                    break;
                }
            }
            if !dup {
                elems.push(k[3] as usize);
                nulls.push(false);
            }
        } else {
            let h = catalog::datum_hash(k[3], u64::from(typbyval), typlen as i64 as u64)? as u32;
            let entry = buckets.entry(h).or_default();
            for &idx in entry.iter() {
                if catalog::datum_equal(
                    elems[idx] as u64,
                    k[3],
                    u64::from(typbyval),
                    typlen as i64 as u64,
                )? != 0
                {
                    dup = true;
                    break;
                }
            }
            if !dup {
                entry.push(elems.len());
                elems.push(k[3] as usize);
                nulls.push(false);
            }
        }
    }
    let arr = catalog::construct_array(
        elems.as_ptr().cast_mut().cast(),
        nulls.as_ptr().cast_mut().cast(),
        elems.len() as u64,
        u64::from(ctype),
        typlen as i64 as u64,
        u64::from(typbyval) | (u64::from(typalign) << 8),
    )?;
    let arrconst = make_const(arrtype, ctm, ccoll, -1, (arr) as usize as u64, false, false)?;
    crate::plan::bridge::pg::make_saop_node(opno, inputcollid, key, arrconst)
}
fn prednorm_ext(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    _d: i32,
    in_u64: &[u64],
    _i: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        1 => {
            let v0 = nodes::var(b as usize as *mut sift_abi::PgNode);
            let v1 = nodes::var_source(b as usize as *mut sift_abi::PgNode);
            let att = v0[1] as i64 as i32;
            if (v0[2] as u32) == 0 && att > 0 {
                let rel = nodes::simple_rel(a as usize as *mut sift_abi::PgNode, v0[0]);
                if !rel.is_null() {
                    out[0] = u64::from(
                        bms_is_empty(v1[1])
                            && bms_is_member(att, read::relopt_notnullattnums(rel).cast())?,
                    );
                }
            }
        }
        2 => {
            let eo = nodes::operator(a as usize as *mut sift_abi::PgNode);
            let k = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
            if tag_of(k.cast()) == TAG_CONST && ((nodes::constant(k.cast())[2] >> 32) & 1) == 0 {
                let k0 = nodes::constant(k.cast());
                let tx = catalog::packed_bytes(k0[3])?;
                let mut run = vec![0u8; tx.1 as usize + 1];
                let n = unsafe {
                    sift_like_longest_run(u2p(tx.0), tx.1 as c_int, run.as_mut_ptr().cast())
                };
                if n >= SIFT_LIKE_INFIX_MIN {
                    let pat = escape_like_infix(&run[..n as usize]);
                    let txt =
                        catalog::text_with_len(pat.as_ptr().cast_mut().cast(), pat.len() as u64)?;
                    let mc = make_const(
                        TEXTOID,
                        -1,
                        k0[2] as u32,
                        -1,
                        (txt) as usize as u64,
                        false,
                        false,
                    )?;
                    out[0] = make_opclause(
                        eo[0] as u32,
                        BOOLOID,
                        copy_object(list_nth(eo[3] as usize as *mut sift_abi::PgNode, 0)?.cast())?,
                        mc,
                        (eo[2] >> 32) as u32,
                    )?;
                }
            }
        }
        3 => {
            out[0] = build_or_saop_from_vals(
                a,
                (b & 0xFFFF_FFFF) as u32,
                (b >> 32) as u32,
                c as u32,
                in_u64,
            )?;
        }
        _ => {}
    }
    Ok(out)
}
pub fn implied_qual_impl(root: *mut sift_abi::PgNode, clause: u64) -> Result<u64, SiftError> {
    let host = PtRestHost::new(&prednorm_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(11, &host, &[(root) as usize as u64, clause], &mut out)?;
    Ok(out[0])
}
fn build_key_filter_rs(
    key_var: *mut sift_abi::PgNode,
    key_type: u32,
    eq_op: u32,
    key_coll: u32,
    array_type: u32,
    key_consts: &[u64],
) -> Result<u64, SiftError> {
    let mut uniq =
        sift_host::StackVec::<*mut sift_abi::PgNode, 32>::with_capacity(key_consts.len());
    let use_map = key_consts.len() > 16;
    let mut buckets: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for &cp in key_consts {
        let k = nodes::constant(cp as usize as *mut sift_abi::PgNode);
        if ((k[2] >> 32) & 1) != 0 {
            continue;
        }
        let bv = ((k[2] >> 33) & 1) != 0;
        let len = ((k[2] >> 40) & 0xFFFF) as u16 as i16 as i64 as u64;
        let mut dup = false;
        if !use_map {
            for &ucp in uniq.iter() {
                let uk = nodes::constant(ucp);
                if catalog::image_equal(uk[3], k[3], u64::from(bv), len)? != 0 {
                    dup = true;
                    break;
                }
            }
            if !dup {
                uniq.push(cp as usize as *mut sift_abi::PgNode);
            }
        } else {
            let h = catalog::image_hash(k[3], u64::from(bv), len)? as u32;
            let ent = buckets.entry(h).or_default();
            for &idx in ent.iter() {
                let uk = nodes::constant(uniq[idx]);
                if catalog::image_equal(uk[3], k[3], u64::from(bv), len)? != 0 {
                    dup = true;
                    break;
                }
            }
            if !dup {
                ent.push(uniq.len());
                uniq.push(cp as usize as *mut sift_abi::PgNode);
            }
        }
    }
    if uniq.is_empty() {
        return make_bool_const(false, false);
    }
    if uniq.len() == 1 {
        let op = make_opclause(
            eq_op,
            BOOLOID,
            copy_object(key_var)?,
            copy_object(uniq[0])?,
            key_coll,
        )?;
        set::operator_function(op, catalog::operator_info(u64::from(eq_op))?[0]);
        return Ok(op);
    }
    let ti = catalog::type_layout(u64::from(key_type))?;
    let elems: Vec<usize> = uniq
        .iter()
        .map(|&c| read::const_value(c) as usize)
        .collect();
    let arr = catalog::pg_try_cat_construct_array(
        elems.as_ptr().cast_mut().cast(),
        elems.len() as u64,
        u64::from(key_type),
        ti.0,
        ti.1 | (ti.2 << 8),
    )?;
    let arr_const = make_const(
        array_type,
        -1,
        key_coll,
        -1,
        (arr) as usize as u64,
        false,
        false,
    )?;
    crate::plan::bridge::pg::make_saop_node(eq_op, key_coll, copy_object(key_var)?, arr_const)
}
fn build_values_and_join_rs(
    q: *mut sift_abi::PgNode,
    set: *mut sift_abi::PgNode,
    narms: i32,
    ncols: i32,
    meta: &[u64],
    col_is_const: &[i32],
) -> Result<[u64; 4], SiftError> {
    let (arm0, key_var, key_filter, common_quals, inner_aggs) = (
        meta[0] as usize as *mut sift_abi::PgNode,
        meta[1] as usize as *mut sift_abi::PgNode,
        meta[2] as usize as *mut sift_abi::PgNode,
        meta[3] as usize as *mut sift_abi::PgNode,
        meta[4] as usize as *mut sift_abi::PgNode,
    );
    let (key_type, eq_op) = ((meta[5] & 0xFFFF_FFFF) as u32, (meta[5] >> 32) as u32);
    let (key_coll, key_typmod) = ((meta[6] & 0xFFFF_FFFF) as u32, (meta[6] >> 32) as i32);
    let inner_quals = lcons(key_filter, copy_object(common_quals)?)?;
    let mut inner_tlist = ptr::null_mut::<sift_abi::PgList>();
    let mut sub_names = list_make1(make_string_node(b"_key")? as usize as *mut sift_abi::PgNode)?;
    let mut val_names = list_make1(make_string_node(b"_key")? as usize as *mut sift_abi::PgNode)?;
    let kn = pstrdup_bytes(b"_key\0")?;
    let key_tle = tlist_add(&mut inner_tlist, copy_object(key_var)?, kn, false)?;
    for (idx, agg) in list_to_vec(inner_aggs.cast())?.into_iter().enumerate() {
        let s = format!("_a{}", idx + 1);
        let nm = pstrdup_bytes(s.as_bytes())?;
        tlist_add(
            &mut inner_tlist,
            copy_object(agg as usize as *mut sift_abi::PgNode)?,
            nm,
            false,
        )?;
        sub_names = lappend(sub_names, make_string_node(s.as_bytes())?)?;
    }
    let inner = single_rel_query_impl(
        copy_object(rt_fetch(1, read::query_rtable(arm0).cast())?.cast())? as usize
            as *mut sift_abi::PgNode,
        copy_object((read::query_rteperminfos(arm0)).cast())? as usize as *mut sift_abi::PgNode,
        make_ands_explicit(inner_quals)?,
        inner_tlist.cast(),
    )?;
    set::has_aggs(inner, 1);
    let sgc = sort_clause_impl(inner, key_tle)?;
    if sgc.is_null() {
        return Ok([0; 4]);
    }
    set::group_clause(inner, list_make1(sgc)?);
    let rte_val = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    set::rte_kind(rte_val, 5);
    set::rte_flags(rte_val, 0, 1);
    let (mut ct, mut ctm, mut cc) = (
        list_make1_oid(key_type)?,
        list_make1_int(key_typmod)?,
        list_make1_oid(key_coll)?,
    );
    let s0 = nodes::set_operation(set);
    let s1 = nodes::set_columns(set);
    for c in 0..ncols {
        if col_is_const[c as usize] == 0 {
            continue;
        }
        val_names = lappend(
            val_names,
            make_string_node(format!("_c{}", c + 1).as_bytes())?,
        )?;
        ct = lappend_oid(ct, list_nth_oid(s0[3], c)?)?;
        ctm = lappend_int(
            ctm,
            list_nth_int(s1[0] as usize as *mut sift_abi::PgNode, c)?,
        )?;
        cc = lappend_oid(cc, list_nth_oid(s1[1], c)?)?;
    }
    set::column_types(rte_val, ct, ctm);
    set::eref(rte_val, make_alias(b"_sift_ub", val_names)?);
    let mut refs = ptr::null_mut::<sift_abi::PgNode>();
    let _ = collect_union_arms_impl(CollectUnionArmsImplArgs {
        sq: q,
        node: read::query_set_operations(q).cast(),
        want_all: true,
        rej_sb: true,
        max_arms: narms,
        arm_ok_fn: ptr::null_mut(),
        arm_ok_arg: ptr::null_mut(),
        refs: unsafe { &mut *(&raw mut refs).cast() },
    })?;
    let mut vlists = ptr::null_mut::<sift_abi::PgNode>();
    for (arm_i, rf) in list_to_vec(refs.cast())?.into_iter().enumerate() {
        let aq = nodes::rte_source(
            rt_fetch(
                read::range_index(rf as usize as *mut sift_abi::PgNode) as u32,
                read::query_rtable(q).cast(),
            )?
            .cast(),
        )[0] as usize as *mut sift_abi::PgNode;
        let mut row = list_make1(
            copy_object(meta[7 + arm_i] as usize as *mut sift_abi::PgNode)? as usize
                as *mut sift_abi::PgNode,
        )?;
        let atl = read::query_target_list(aq).cast::<c_void>();
        for c in 0..ncols {
            if col_is_const[c as usize] != 0 {
                row = lappend(
                    row,
                    copy_object(
                        (read::tle_expr(list_nth(atl.cast(), c)?.cast::<c_void>())).cast(),
                    )?,
                )?;
            }
        }
        vlists = (lappend(vlists.cast(), (row) as usize as u64)?).cast();
    }
    set::column_values(rte_val, cc, vlists.cast());
    let rte_sub = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    set::rte_kind(rte_sub, 2);
    set::subquery(rte_sub, inner);
    set::eref(rte_sub, make_alias(b"_sift_ua", sub_names)?);
    set::rte_flags(rte_sub, 0, 1);
    let rte_join = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    set::rte_kind(rte_join, 3);
    set::join_type(rte_join, 1);
    set::eref(rte_join, make_alias(b"unnamed_join", ptr::null_mut())?);
    set::rte_flags(rte_join, 0, 1);
    let on_eq = make_opclause(
        eq_op,
        BOOLOID,
        make_var(1, 1, key_type, key_typmod, key_coll, 0)?,
        make_var(2, 1, key_type, key_typmod, key_coll, 0)?,
        key_coll,
    )?;
    set::operator_function(on_eq, catalog::operator_info(u64::from(eq_op))?[0]);
    let join = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
    set::join_identity(join, 1, 3);
    set::join_args(join, make_rtr(1)?, make_rtr(2)?);
    set::join_quals(join, on_eq);
    Ok([
        rte_val as usize as u64,
        rte_sub as usize as u64,
        rte_join as usize as u64,
        join as usize as u64,
    ])
}
pub unsafe extern "C" fn sift_agg_mark_join_unnest(q: *mut c_void, apply: bool) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|op, a, b, c, _, in_u64, _| {
                if op == 1 {
                    unnest_left_join_impl(a as usize as *mut sift_abi::PgNode, b, c != 0, in_u64)
                } else {
                    Ok([0; 4])
                }
            });
            let mut out = [0u64; 2];
            run_plan_tail_entry(
                10,
                &host,
                &[(q) as usize as u64, u64::from(apply)],
                &mut out,
            )?;
            Ok(out[0] != 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_distinct_tests(d: *const c_void) -> *mut c_void {
    unsafe {
        run_pg(ptr::null_mut(), || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(12, &host, &[(d.cast_mut()) as usize as u64], &mut out)?;
            Ok((out[0] as usize as *mut sift_abi::PgNode).cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_normalize_or_membership(q: *mut c_void) {
    if !unsafe { crate::plan::bridge::ast_helpers::sift_agg_query_has_or(q.cast_const().cast()) } {
        return;
    }
    unsafe {
        run_pg((), || {
            let host = PtRestHost::new(&prednorm_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(13, &host, &[(q) as usize as u64], &mut out)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_union_buckets_rewrite(
    q: *mut c_void,
    max_arms: *mut c_int,
) -> bool {
    unsafe {
        guard::write_opt(max_arms, 0);
        run_pg(false, || {
            let host = PtRestHost::new(&|op, a, b, c, d, in_u64, in_i32| {
                if op == 1 {
                    Ok([
                        build_key_filter_rs(
                            a as usize as *mut sift_abi::PgNode,
                            (b & 0xFFFF_FFFF) as u32,
                            (b >> 32) as u32,
                            (c & 0xFFFF_FFFF) as u32,
                            (c >> 32) as u32,
                            in_u64,
                        )?,
                        0,
                        0,
                        0,
                    ])
                } else if op == 2 {
                    build_values_and_join_rs(
                        a as usize as *mut sift_abi::PgNode,
                        b as usize as *mut sift_abi::PgNode,
                        c as i32,
                        d,
                        in_u64,
                        in_i32,
                    )
                } else {
                    Ok([0; 4])
                }
            });
            let mut out = [0u64; 2];
            run_plan_tail_entry(14, &host, &[(q) as usize as u64], &mut out)?;
            if !max_arms.is_null() {
                *max_arms = out[1] as i32;
            }
            Ok(out[0] != 0)
        })
    }
}
