#![cfg(feature = "host-pg")]
use crate::hooks::sift_like_longest_run;
use crate::plan::abi::rewrite::{
    BOOLEAN_EQUAL_OP, CAggPlan, CSiftAggCompileSnap, REWRITE_TAG_BOOL_TEST as TAG_BOOL_TEST,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SIFT_LIKE_INFIX_MIN,
    agg_vatt_is_json, agg_vatt_is_presence, agg_vatt_raises, zero_col,
};
use crate::plan::bridge::ast_helpers::{
    collect_union_arms_impl, single_rel_query_impl, sort_clause_impl,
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
use crate::plan::bridge::rewrite::{p2u, u2p};
use crate::plan::consts::INDEX_VAR;
use crate::plan::host::client::read;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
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
use sift_abi::pg::{BOOLOID, INT8OID, TEXTOID};
use sift_cost::plan_tail::{prednorm::escape_like_infix, run_plan_tail_entry};
use sift_host::SiftError;
use sift_planner::plan_tail::{freg_commit_slot, is_xflag_vatt, plan_presence_qual};
fn add_mark_group_key(g: u64, rti: u32, inner: u64) -> Result<u64, SiftError> {
    let mut tl = read::query_target_list(g);
    let resno = (list_len(tl) + 1) as i16;
    let nm = pstrdup_bytes(format!("mk{resno}").as_bytes())?;
    let key = make_tlist_entry(copy_object(inner)?, resno, nm, false)?;
    tl = lappend(tl, key)?;
    set::target_list(g, tl);
    let sgc = crate::plan::host::pg::make_or_copy(7, core::ptr::null_mut())? as u64;
    let ops = pg_try(59, &[u64::from(expr_type_mod_coll(inner)?.0), 1, 1])?;
    let sref = pg_try(57, &[key, tl, 0, 2])?[0] as u32;
    set::sort_operators(
        sgc,
        u64::from(sref),
        (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32),
    );
    set::hashable(sgc, ops[2]);
    let gc = lappend(read::query_group_clause(g), sgc)?;
    set::group_clause(g, gc);
    Ok(pg_try(28, &[u64::from(rti), key, 0, 0, 5])?[0])
}
fn build_grouped_sub(
    g: u64,
    rte: u64,
    rti: u32,
    eqs: u64,
    rest: u64,
    extra_in: u64,
    extra_out: u64,
    extra_op: u32,
    extra_coll: u32,
) -> Result<(u64, u64), SiftError> {
    let (mut names, mut on, mut mark_col) = (0u64, 0u64, 0u64);
    set::query_quals(
        g,
        if rest == 0 {
            0
        } else {
            make_ands_explicit(rest)?
        },
    );
    for eq in list_to_vec(eqs)? {
        let (_, inv, _) = run_key_eq(eq)?;
        let eo = nodes::operator(eq);
        let a0 = list_nth(eo[3], 0)?;
        let a1 = list_nth(eo[3], 1)?;
        let inner_left = pg_try(41, &[a0, 0, 5])?[0] == inv;
        let outer = copy_object(if inner_left { a1 } else { a0 })?;
        let _ = pg_try(47, &[outer, (-1i64) as u64, 1, 0, 0])?;
        let v = add_mark_group_key(g, rti, if inner_left { a0 } else { a1 })?;
        let (l, r) = if inner_left { (v, outer) } else { (outer, v) };
        on = lappend(
            on,
            make_opclause(eo[0] as u32, BOOLOID, l, r, (eo[2] >> 32) as u32)?,
        )?;
        if mark_col == 0 {
            mark_col = copy_object(v)?;
        }
    }
    if extra_in != 0 {
        let q0 = read::from_quals(read::query_jointree(g));
        let nq = make_and_qual(q0, make_null_test(copy_object(extra_in)?, true, -1)?)?;
        set::query_quals(g, nq);
        let v = add_mark_group_key(g, rti, extra_in)?;
        on = lappend(
            on,
            make_opclause(extra_op, BOOLOID, copy_object(extra_out)?, v, extra_coll)?,
        )?;
        mark_col = copy_object(v)?;
    }
    for te in list_to_vec(read::query_target_list(g))? {
        let t = nodes::target_entry(te);
        let nm = if t[3] != 0 {
            t[3]
        } else {
            pstrdup_bytes(format!("c{}", t[1] as i64).as_bytes())?
        };
        names = lappend(names, pg_try(28, &[nm, 0, 0, 0, 8])?[0])?;
    }
    set::rte_kind(rte, 2);
    set::subquery(rte, g);
    set::rte_flags(rte, 0, 1);
    set::eref(rte, make_alias(b"sift_mark", names)?);
    Ok((on, mark_col))
}
fn unnest_left_join_impl(
    q: u64,
    sl: u64,
    is_count: bool,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    let g = copy_object(read::sublink_select(sl))?;
    let rte = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
    let jrte = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
    let rref = crate::plan::host::pg::make_or_copy(3, core::ptr::null_mut())? as u64;
    let j = crate::plan::host::pg::make_or_copy(5, core::ptr::null_mut())? as u64;
    let rti = (list_len(read::query_rtable(q)) + 1) as u32;
    if !is_count {
        set::target_list(g, 0);
    }
    set::alias(
        rte,
        make_alias(if is_count { b"sift_cnt" } else { b"sift_mark" }, 0)?,
    );
    let mut rt = lappend(read::query_rtable(q), rte)?;
    set::rte_kind(jrte, 3);
    set::join_type(jrte, 1);
    set::eref(jrte, make_alias(b"unnamed_join", 0)?);
    set::rte_flags(jrte, 0, 1);
    rt = lappend(rt, jrte)?;
    set::rtable(q, rt);
    let jrti = list_len(rt);
    set::range_index(rref, u64::from(rti));
    let fl = read::from_list(read::query_jointree(q));
    let larg = if list_len(fl) == 1 {
        list_nth(fl, 0)?
    } else {
        crate::plan::bridge::pg::make_from_expr(fl, 0)?
    };
    set::join_identity(j, 1, jrti as u64);
    set::join_args(j, larg, rref);
    let (on, mark) = build_grouped_sub(
        g,
        rte,
        rti,
        in_u64[0],
        in_u64[1],
        in_u64[2],
        in_u64[3],
        in_u64[4] as u32,
        in_u64[5] as u32,
    )?;
    set::join_quals(j, make_ands_explicit(on)?);
    set::from_list(q, list_make1(j)?);
    if is_count {
        let gtl = read::query_target_list(g);
        if gtl == 0 {
            return Ok([sl, 0, 0, 0]);
        }
        let cnt = pg_try(28, &[u64::from(rti), list_nth(gtl, 0)?, 0, 0, 5])?[0];
        set::var_nulling(cnt, bms_make_singleton(jrti)?);
        let ce = crate::plan::host::pg::make_or_copy(13, core::ptr::null_mut())? as u64;
        set::coalesce_type(ce, u64::from(INT8OID), 0);
        set::coalesce_args(ce, list_make2(cnt, make_int8_const(0)?)?);
        return Ok([ce, 1, 0, 0]);
    }
    set::var_nulling(mark, bms_make_singleton(jrti)?);
    Ok([make_null_test(mark, true, -1)?, 1, 0, 0])
}
fn presence_qual(p: *mut CAggPlan, c: u64) -> Result<u64, SiftError> {
    let ap = unsafe { &*p };
    let is_bt = tag_of(c) == TAG_BOOL_TEST;
    let bt_type = if is_bt {
        read::boolean_test(c) as i32
    } else {
        0
    };
    let uk = crate::plan::cte::cols::plan_unnest_keys_rs(p2u(p))?;
    let Some(has) = plan_presence_qual(!ap.xseed.is_null(), uk, is_bt, bt_type) else {
        return Ok(0);
    };
    let arg = if is_bt { read::boolean_arg(c) } else { c };
    let attno =
        if tag_of(arg) == TAG_VAR && agg_vatt_is_presence(read::var_attno(arg) as i64 as i32) {
            read::var_attno(arg) as i64 as i32
        } else {
            let rel = plan_rel_impl(p)?;
            invoke::call!(
                sift_agg_json_presence,
                int_ptr_ptr,
                p2u(&raw const rel),
                arg
            )? as i64 as i32
        };
    if attno == 0 {
        return Ok(0);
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
fn filter_qual(p: *mut CAggPlan, c: u64) -> Result<u64, SiftError> {
    let ap = unsafe { &*p };
    let on_elem = if !ap.elem_rel.is_null() {
        let erelid = (nodes::relation(ap.elem_rel.cast())[0] & 0xFFFF) as i32;
        let vnos = pg_try(51, &[p2u(ap.root), c, u64::MAX, 1])?[0];
        bms_is_member(erelid, vnos)?
    } else {
        false
    };
    if on_elem {
        return Ok(invoke::call!(
            sift_agg_unnest_elem_qual,
            ptr_ptr_ptr,
            p2u(p),
            c
        )?);
    }
    let pq = presence_qual(p, c)?;
    if pq != 0 {
        return Ok(pq);
    }
    let jt = crate::plan::cte::cols_api::plan_json_vars_or_test_rs(p2u(p), c, true, true)?;
    index_qual_impl(p, jt)
}
fn derived_qual(p: *mut CAggPlan, e: u64) -> Result<u64, SiftError> {
    if expr_type_mod_coll(e)?.0 != BOOLOID {
        return Ok(0);
    }
    let mut col = zero_col();
    if !crate::plan::cte::cols_api::pg_derived_col_rs(p2u(p), e, false, p2u(&raw mut col))? {
        return Ok(0);
    }
    let slot = upsert_fcol_rs(unsafe { &mut (*p).spec }, &col);
    if slot == 0 {
        return Ok(0);
    }
    let bt = crate::plan::host::pg::make_or_copy(10, core::ptr::null_mut())? as u64;
    set::boolean_arg(bt, make_int4_const(slot)?);
    set::boolean_test(bt, 0);
    Ok(bt)
}
fn run_filter_pt(entry: u32, p: *mut CAggPlan, clause: u64) -> Result<u64, SiftError> {
    let snap_cell = core::cell::RefCell::new(unsafe {
        MaybeUninit::<CSiftAggCompileSnap>::zeroed().assume_init()
    });
    let _ext = PtRestHost::bind(|_op, a, b, _c, d, _u, _i| {
        let mut out = [0u64; 4];
        match d {
            2 => out[0] = filter_qual(p, a)?,
            3 => {
                out[0] =
                    crate::plan::cte::cols_api::plan_json_vars_or_test_rs(p2u(p), a, true, false)?
            }
            4 => out[0] = invoke::call!(sift_agg_unnest_test_qual, ptr_ptr_ptr, p2u(p), a)?,
            5 => {
                let rel = plan_rel_impl(p)?;
                let mut rest = 0u64;
                let quals = invoke::call!(
                    sift_agg_tests_contains_quals,
                    ptr_ptr_ptr_ptr,
                    p2u(p),
                    a,
                    p2u(&raw mut rest)
                )?;
                let tests = if quals != 0 && rest != 0 {
                    invoke::call!(
                        sift_agg_contains_quals,
                        ptr_ptr_ptr,
                        p2u(&raw const rel),
                        rest
                    )?
                } else {
                    0
                };
                out = [quals, rest, tests, 0];
            }
            6 => out[0] = derived_qual(p, a)?,
            7 => out[0] = index_qual_impl(p, a)?,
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
                let _ = invoke::compile_snapshot(p2u(p), p2u(&raw mut *g))?;
            }
            12 => {
                let g = snap_cell.borrow();
                crate::plan::star::plan::star_compile_restore(p2u(p), p2u(&raw const *g))?;
            }
            _ => {}
        }
        Ok(out)
    });
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(entry, &host, &[clause], &mut out)?;
    Ok(out[0])
}
pub fn tests_bool_qual_impl(p: *mut CAggPlan, clause: u64) -> Result<u64, SiftError> {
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
        let _ = invoke::compile_snapshot(p2u(p), p2u(&raw mut snap))?;
        let orig = filter;
        filter = crate::plan::cte::cols_api::plan_json_vars_or_test_rs(p2u(p), orig, false, true)?;
        let mut quals = run_filter_pt(19, p, filter)?;
        let mut reg_res = if quals != 0 {
            invoke::register_qual(p2u(p), quals)?
        } else {
            Default::default()
        };
        if quals == 0 || reg_res.ok == 0 {
            crate::plan::star::plan::star_compile_restore(p2u(p), p2u(&raw const snap))?;
            filter =
                crate::plan::cte::cols_api::plan_json_vars_or_test_rs(p2u(p), orig, false, true)?;
            let dq = derived_qual(p, filter)?;
            quals = if dq != 0 { list_make1(dq)? } else { 0 };
            reg_res = if quals != 0 {
                invoke::register_qual(p2u(p), quals)?
            } else {
                Default::default()
            };
            if quals == 0 || reg_res.ok == 0 {
                crate::plan::star::plan::star_compile_restore(p2u(p), p2u(&raw const snap))?;
                return Ok(None);
            }
        }
        let ap = &mut *p;
        let Some((append_new, fclause)) =
            freg_commit_slot(reg_res.id as i64 as i32, ap.spec.nfilters)
        else {
            crate::plan::star::plan::star_compile_restore(p2u(p), p2u(&raw const snap))?;
            return Ok(None);
        };
        if append_new {
            ap.spec.filter = u2p(lappend(p2u(ap.spec.filter), quals)?);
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
    let first = nodes::constant(vals[0]);
    let ctype = first[0] as u32;
    let ctm = first[1] as i64 as i32;
    let ccoll = first[2] as u32;
    let ti = pg_try(81, &[u64::from(ctype)])?;
    let (typlen, typbyval, typalign) = (ti[0] as i64 as i32, ti[1] != 0, ti[2] as u8);
    let mut elems = sift_host::StackVec::<usize, 32>::with_capacity(vals.len());
    let mut nulls = sift_host::StackVec::<bool, 32>::with_capacity(vals.len());
    let mut has_null = false;
    let use_map = vals.len() > 16;
    let mut buckets: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for &vp in vals {
        let k = nodes::constant(vp);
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
                    && pg_try(
                        87,
                        &[
                            0,
                            el as u64,
                            k[3],
                            u64::from(typbyval),
                            typlen as i64 as u64,
                        ],
                    )?[0]
                        != 0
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
            let h = pg_try(93, &[k[3], u64::from(typbyval), typlen as i64 as u64])?[0] as u32;
            let entry = buckets.entry(h).or_default();
            for &idx in entry.iter() {
                if pg_try(
                    87,
                    &[
                        0,
                        elems[idx] as u64,
                        k[3],
                        u64::from(typbyval),
                        typlen as i64 as u64,
                    ],
                )?[0]
                    != 0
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
    let arr = pg_try(
        88,
        &[
            p2u(elems.as_ptr()),
            p2u(nulls.as_ptr()),
            elems.len() as u64,
            u64::from(ctype),
            typlen as i64 as u64,
            u64::from(typbyval) | (u64::from(typalign) << 8),
            1,
        ],
    )?[0];
    let arrconst = make_const(arrtype, ctm, ccoll, -1, arr, false, false)?;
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
            let v0 = nodes::var(b);
            let v1 = nodes::var_source(b);
            let att = v0[1] as i64 as i32;
            if (v0[2] as u32) == 0 && att > 0 {
                let rel = nodes::simple_rel(a, v0[0]);
                if rel != 0 {
                    out[0] = u64::from(
                        bms_is_empty(v1[1])
                            && bms_is_member(att, read::relopt_notnullattnums(rel))?,
                    );
                }
            }
        }
        2 => {
            let eo = nodes::operator(a);
            let k = list_nth(eo[3], 1)?;
            if tag_of(k) == TAG_CONST && ((nodes::constant(k)[2] >> 32) & 1) == 0 {
                let k0 = nodes::constant(k);
                let tx = pg_try(91, &[k0[3]])?;
                let mut run = vec![0u8; tx[1] as usize + 1];
                let n = unsafe {
                    sift_like_longest_run(u2p(tx[0]), tx[1] as c_int, run.as_mut_ptr().cast())
                };
                if n >= SIFT_LIKE_INFIX_MIN {
                    let pat = escape_like_infix(&run[..n as usize]);
                    let txt = pg_try(87, &[4, p2u(pat.as_ptr()), pat.len() as u64])?[0];
                    let mc = make_const(TEXTOID, -1, k0[2] as u32, -1, txt, false, false)?;
                    out[0] = make_opclause(
                        eo[0] as u32,
                        BOOLOID,
                        copy_object(list_nth(eo[3], 0)?)?,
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
pub fn implied_qual_impl(root: u64, clause: u64) -> Result<u64, SiftError> {
    let host = PtRestHost::new(&prednorm_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(11, &host, &[root, clause], &mut out)?;
    Ok(out[0])
}
fn build_key_filter_rs(
    key_var: u64,
    key_type: u32,
    eq_op: u32,
    key_coll: u32,
    array_type: u32,
    key_consts: &[u64],
) -> Result<u64, SiftError> {
    let mut uniq = sift_host::StackVec::<u64, 32>::with_capacity(key_consts.len());
    let use_map = key_consts.len() > 16;
    let mut buckets: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for &cp in key_consts {
        let k = nodes::constant(cp);
        if ((k[2] >> 32) & 1) != 0 {
            continue;
        }
        let bv = ((k[2] >> 33) & 1) != 0;
        let len = ((k[2] >> 40) & 0xFFFF) as u16 as i16 as i64 as u64;
        let mut dup = false;
        if !use_map {
            for &ucp in uniq.iter() {
                let uk = nodes::constant(ucp);
                if pg_try(87, &[2, uk[3], k[3], u64::from(bv), len])?[0] != 0 {
                    dup = true;
                    break;
                }
            }
            if !dup {
                uniq.push(cp);
            }
        } else {
            let h = pg_try(87, &[1, k[3], u64::from(bv), len])?[0] as u32;
            let ent = buckets.entry(h).or_default();
            for &idx in ent.iter() {
                let uk = nodes::constant(uniq[idx]);
                if pg_try(87, &[2, uk[3], k[3], u64::from(bv), len])?[0] != 0 {
                    dup = true;
                    break;
                }
            }
            if !dup {
                ent.push(uniq.len());
                uniq.push(cp);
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
        set::operator_function(op, pg_try(70, &[u64::from(eq_op)])?[0]);
        return Ok(op);
    }
    let ti = pg_try(81, &[u64::from(key_type)])?;
    let elems: Vec<usize> = uniq
        .iter()
        .map(|&c| read::const_value(c) as usize)
        .collect();
    let arr = pg_try(
        88,
        &[
            p2u(elems.as_ptr()),
            0,
            elems.len() as u64,
            u64::from(key_type),
            ti[0],
            ti[1] | (ti[2] << 8),
            0,
        ],
    )?[0];
    let arr_const = make_const(array_type, -1, key_coll, -1, arr, false, false)?;
    crate::plan::bridge::pg::make_saop_node(eq_op, key_coll, copy_object(key_var)?, arr_const)
}
fn build_values_and_join_rs(
    q: u64,
    set: u64,
    narms: i32,
    ncols: i32,
    meta: &[u64],
    col_is_const: &[i32],
) -> Result<[u64; 4], SiftError> {
    let (arm0, key_var, key_filter, common_quals, inner_aggs) =
        (meta[0], meta[1], meta[2], meta[3], meta[4]);
    let (key_type, eq_op) = ((meta[5] & 0xFFFF_FFFF) as u32, (meta[5] >> 32) as u32);
    let (key_coll, key_typmod) = ((meta[6] & 0xFFFF_FFFF) as u32, (meta[6] >> 32) as i32);
    let inner_quals = lcons(key_filter, copy_object(common_quals)?)?;
    let mut inner_tlist = 0u64;
    let mut sub_names = list_make1(make_string_node(b"_key")?)?;
    let mut val_names = list_make1(make_string_node(b"_key")?)?;
    let kn = pstrdup_bytes(b"_key\0")?;
    let key_tle = tlist_add(&mut inner_tlist, copy_object(key_var)?, kn, false)?;
    for (idx, agg) in list_to_vec(inner_aggs)?.into_iter().enumerate() {
        let s = format!("_a{}", idx + 1);
        let nm = pstrdup_bytes(s.as_bytes())?;
        tlist_add(&mut inner_tlist, copy_object(agg)?, nm, false)?;
        sub_names = lappend(sub_names, make_string_node(s.as_bytes())?)?;
    }
    let inner = single_rel_query_impl(
        copy_object(rt_fetch(1, read::query_rtable(arm0))?)?,
        copy_object(read::query_rteperminfos(arm0))?,
        make_ands_explicit(inner_quals)?,
        inner_tlist,
    )?;
    set::has_aggs(inner, 1);
    let sgc = sort_clause_impl(inner, key_tle)?;
    if sgc == 0 {
        return Ok([0; 4]);
    }
    set::group_clause(inner, list_make1(sgc)?);
    let rte_val = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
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
        ctm = lappend_int(ctm, list_nth_int(s1[0], c)?)?;
        cc = lappend_oid(cc, list_nth_oid(s1[1], c)?)?;
    }
    set::column_types(rte_val, ct, ctm);
    set::eref(rte_val, make_alias(b"_sift_ub", val_names)?);
    let mut refs = 0u64;
    let _ = collect_union_arms_impl(
        q,
        read::query_set_operations(q),
        true,
        true,
        narms,
        0,
        0,
        &mut refs,
    )?;
    let mut vlists = 0u64;
    for (arm_i, rf) in list_to_vec(refs)?.into_iter().enumerate() {
        let aq = nodes::rte_source(rt_fetch(
            read::range_index(rf) as u32,
            read::query_rtable(q),
        )?)[0];
        let mut row = list_make1(copy_object(meta[7 + arm_i])?)?;
        let atl = read::query_target_list(aq);
        for c in 0..ncols {
            if col_is_const[c as usize] != 0 {
                row = lappend(row, copy_object(read::tle_expr(list_nth(atl, c)?))?)?;
            }
        }
        vlists = lappend(vlists, row)?;
    }
    set::column_values(rte_val, cc, vlists);
    let rte_sub = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
    set::rte_kind(rte_sub, 2);
    set::subquery(rte_sub, inner);
    set::eref(rte_sub, make_alias(b"_sift_ua", sub_names)?);
    set::rte_flags(rte_sub, 0, 1);
    let rte_join = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
    set::rte_kind(rte_join, 3);
    set::join_type(rte_join, 1);
    set::eref(rte_join, make_alias(b"unnamed_join", 0)?);
    set::rte_flags(rte_join, 0, 1);
    let on_eq = make_opclause(
        eq_op,
        BOOLOID,
        make_var(1, 1, key_type, key_typmod, key_coll, 0)?,
        make_var(2, 1, key_type, key_typmod, key_coll, 0)?,
        key_coll,
    )?;
    set::operator_function(on_eq, pg_try(70, &[u64::from(eq_op)])?[0]);
    let join = crate::plan::host::pg::make_or_copy(5, core::ptr::null_mut())? as u64;
    set::join_identity(join, 1, 3);
    set::join_args(join, make_rtr(1)?, make_rtr(2)?);
    set::join_quals(join, on_eq);
    Ok([rte_val, rte_sub, rte_join, join])
}
pub unsafe extern "C" fn sift_agg_mark_join_unnest(q: *mut c_void, apply: bool) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|op, a, b, c, _, in_u64, _| {
                if op == 1 {
                    unnest_left_join_impl(a, b, c != 0, in_u64)
                } else {
                    Ok([0; 4])
                }
            });
            let mut out = [0u64; 2];
            run_plan_tail_entry(10, &host, &[p2u(q), u64::from(apply)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
pub unsafe fn sift_agg_tests_bool_qual(p: *mut CAggPlan, clause: *mut c_void) -> *mut c_void {
    u2p(unsafe { run_pg(0u64, || tests_bool_qual_impl(p, p2u(clause))) })
}
pub unsafe extern "C" fn sift_agg_distinct_tests(d: *const c_void) -> *mut c_void {
    u2p(unsafe {
        run_pg(0u64, || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(12, &host, &[p2u(d)], &mut out)?;
            Ok(out[0])
        })
    })
}
pub unsafe fn sift_agg_implied_qual(
    root: *mut sift_abi::HostPlannerInfo,
    clause: *mut c_void,
) -> *mut c_void {
    u2p(unsafe { run_pg(0u64, || implied_qual_impl(p2u(root), p2u(clause))) })
}
pub unsafe extern "C" fn sift_agg_normalize_or_membership(q: *mut c_void) {
    if !unsafe { crate::plan::bridge::ast_helpers::sift_agg_query_has_or(q) } {
        return;
    }
    unsafe {
        run_pg((), || {
            let host = PtRestHost::new(&prednorm_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(13, &host, &[p2u(q)], &mut out)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_union_buckets_rewrite(
    q: *mut c_void,
    max_arms: *mut c_int,
) -> bool {
    unsafe {
        sift_pg_base::guard::write_opt(max_arms, 0);
        run_pg(false, || {
            let host = PtRestHost::new(&|op, a, b, c, d, in_u64, in_i32| {
                if op == 1 {
                    Ok([
                        build_key_filter_rs(
                            a,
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
                    build_values_and_join_rs(a, b, c as i32, d, in_u64, in_i32)
                } else {
                    Ok([0; 4])
                }
            });
            let mut out = [0u64; 2];
            run_plan_tail_entry(14, &host, &[p2u(q)], &mut out)?;
            if !max_arms.is_null() {
                *max_arms = out[1] as i32;
            }
            Ok(out[0] != 0)
        })
    }
}
