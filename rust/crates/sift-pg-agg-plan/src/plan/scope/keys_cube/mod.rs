#[cfg(feature = "host-pg")]
pub mod keys;
#[cfg(feature = "host-pg")]
mod two_level;
#[cfg(feature = "host-pg")]
mod two_level_arm;
#[cfg(feature = "host-pg")]
mod two_level_lookup;
#[cfg(feature = "host-pg")]
mod two_level_mat_cte;
#[cfg(feature = "host-pg")]
mod two_level_outer;
#[cfg(feature = "host-pg")]
mod two_level_periods;
#[cfg(feature = "host-pg")]
mod two_level_union;
use crate::guard;
use crate::plan::abi::scope::{
    CScopeListCubeFilter, CScopePlan, CSiftScopeLeg, SCOPE_LAYOUT_LC_STR, SCOPE_MAX_LC_COLS_C,
    plain_agg_col,
};
use crate::plan::consts::{OID_INT8, OID_TEXT};
use crate::plan::scope::dim_compose::scalar_dim;
use crate::plan::scope::lookup_map::map_each::{
    const_double, expected_path, fn_rel_isolated, fn_rel_path,
};
use crate::plan::scope::match_driver::{
    sift_agg_scope_match_two_paths, sift_agg_scope_pairs_joined, sift_agg_scope_pairs_ok,
};
use crate::plan::scope::matching::pairs::{cte_query, plain_table};
use crate::plan::scope::matching::{key_clause, plain_rel_rte};
use crate::plan::scope::periods::cover::outer_join;
use crate::plan::scope::periods::{is_int_eq_op, is_int_type};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    PgScopeHost, TryAuxCtx, bms_is_member, copy_obj, cstr_to_pg, expr_eq, expr_type_mod_coll,
    init_aux_scope_plan, lappend, lcons, list_len, list_make1, list_nth, list_nth_oid, p2u,
    pg_alloc_typed, rte_fetch, scope_pg_call, strip_relabel, tag, text_datum_to_string, u2p,
};
use crate::plan::scope::plan_driver::sift_agg_scope_compile_summary_rel;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::{fact_attno, fact_ok, index_col, measure_of};
use crate::plan::scope::window::sift_agg_scope_windows_whole_units;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_vec::scope_plan::cube_dim_engine::{
    DE_WALK_EXPR_NODE, DerivedDimState, derived_dim_visit_node, lc_assign_group_slot,
    lc_finalize_flags_ok, lc_find_or_add_out_col, lc_path_matches_col, map_path_key_ok,
    run_derived_dim_precheck, run_lc_agg, run_lc_prepare_where, run_map_arg_chain,
    run_try_list_cube,
};
use sift_vec::scope_plan::keys_engine::{
    key_count_ok_pure, run_bin_filter, run_distinct_count, run_key_filter, run_scan_by_key_ok,
};
use sift_vec::scope_plan::route_engine::{run_any_sublink_lhs, run_route_match_query};
use sift_vec::scope_plan::{ScopeHost, ScopeHostExt};
#[inline]
pub fn mm_test(w: &[u64; 2], bit: u32) -> bool {
    let idx = (bit >> 6) as usize;
    idx < 2 && ((w[idx] >> (bit & 63)) & 1) != 0
}
/* ---- Derived dim & map arg chain (`agg_plan_scope_b.c`) ---- */
fn match_dim_ref(p: *const CScopePlan, n: u64) -> Result<Option<(i32, u32, i32, u32)>, SiftError> {
    if n == 0 {
        return Ok(None);
    }
    let t = tag(n)?;
    if t != 1 && t != 3 && t != 4 {
        return Ok(None);
    }
    let mut kind = 0u8;
    let d = scalar_dim(p, u2p(n), &mut kind)?;
    if d < 0 {
        return Ok(None);
    }
    let (ty, tm, coll) = if t == 1 {
        let v1 = scope_pg::variable(n, 1)?;
        (v1[0] as u32, v1[1] as i64 as i32, v1[2] as u32)
    } else {
        expr_type_mod_coll(n)?
    };
    if nodes::collation_deterministic(u64::from(coll))? == 0 {
        return Ok(None);
    }
    Ok(Some((d, ty, tm, coll)))
}
fn de_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    _: &[u64],
    _: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            200 => {
                if let Some((d, ty, tm, co)) = match_dim_ref(u2p(a), b)? {
                    out[0] = 1;
                    out[1] = d as u64;
                    out[2] = u64::from(ty) | ((tm as u32 as u64) << 32);
                    out[3] = u64::from(co);
                }
            }
            201 => {
                if c == 0 {
                    if nodes::lookup_subplan_ok(a, b)? != 0 {
                        out[0] = 1;
                        out[1] = nodes::subplan_paramids(b as usize as *mut sift_abi::PgNode)?;
                    }
                } else {
                    let sps = nodes::alternativesubplan_subplans(b)?;
                    for sp in crate::plan::scope::pg_leaf::list_ptrs(sps) {
                        if nodes::lookup_subplan_ok(a, sp)? != 0 {
                            out[0] = sp;
                            break;
                        }
                    }
                }
            }
            202 => {
                out[0] = cat::walk_expr_children(a)?;
            }
            203 => {
                let (t, bare) = strip_relabel(a)?;
                if t == 2 {
                    let kc = scope_pg::constant(bare, 0)?;
                    if kc[0] == 0 && kc[1] as u32 == OID_TEXT {
                        let s = text_datum_to_string(kc[2])?;
                        if map_path_key_ok(s.as_bytes(), b != 0) {
                            out[0] = 1;
                            let cs = cstr_to_pg(&s)?;
                            out[1] = cat::make_string(cs.cast())?;
                        }
                    }
                }
            }
            204 => {
                let cv = scope_pg::constant(a, 0)?[2];
                let r = cat::tail::array_info(cv)?;
                let mut ok = r.0 != 0;
                let mut seg = 0u64;
                if ok {
                    let n = r.1 as usize;
                    let els = guard::opt_slice(u2p::<u64>(r.2), n);
                    let nls = guard::opt_slice(u2p::<bool>(r.3), n);
                    for i in 0..n {
                        if nls[i] {
                            ok = false;
                            break;
                        }
                        let s = text_datum_to_string(els[i])?;
                        if !map_path_key_ok(s.as_bytes(), true) {
                            ok = false;
                            break;
                        }
                        let cs = cstr_to_pg(&s)?;
                        seg = lappend(seg, cat::make_string(cs.cast())?)?;
                    }
                }
                out[0] = u64::from(ok);
                out[1] = seg;
            }
            205 => {
                let r = cat::tail::cte_columns(a as usize as *mut sift_abi::PgNode)?;
                let v = r.0;
                let sub = r.1;
                let mut ok = v != 0 && scope_pg::variable(v, 0)?[2] == 0;
                if ok {
                    for item in crate::plan::scope::pg_leaf::list_ptrs(sub) {
                        let sp = nodes::string_value(item)?;
                        let s = guard::cstr_or_empty(sp.cast::<c_char>());
                        if !map_path_key_ok(s.as_bytes(), true) {
                            ok = false;
                            break;
                        }
                    }
                }
                out[0] = if ok { v } else { 0 };
                out[1] = sub;
            }
            206 => {
                out[0] = if c == 0 {
                    lcons(a, b)? as usize as u64
                } else {
                    lappend(b, a)?
                };
            }
            _ => {}
        }
        Ok(out)
    }
}
fn walk_dim_rec(
    host: &PgScopeHost<'_>,
    p: *mut sift_abi::PgNode,
    root: u64,
    n: u64,
    st: &mut DerivedDimState,
) -> Result<(), SiftError> {
    let (action, aux) = derived_dim_visit_node(host, (p) as usize as u64, root, n, st)?;
    match action {
        2 => {
            let kids = host.ext0(DE_WALK_EXPR_NODE, n, 0, 0)?[0];
            let nk = host.slist_len(kids)?;
            for i in 0..nk {
                if st.bad {
                    break;
                }
                walk_dim_rec(host, p, root, host.slist_nth(kids, i)?, st)?;
            }
            host.slist_free(kids)?;
            Ok(())
        }
        3 => {
            let saved_len = st.subparams.len();
            let np = host.slist_len(aux)?;
            for i in 0..np {
                st.subparams.push(host.slist_nth_int(aux, i)?);
            }
            let kids = host.ext0(DE_WALK_EXPR_NODE, n, 0, 0)?[0];
            let nk = host.slist_len(kids)?;
            for i in 0..nk {
                if st.bad {
                    break;
                }
                walk_dim_rec(host, p, root, host.slist_nth(kids, i)?, st)?;
            }
            host.slist_free(kids)?;
            st.subparams.truncate(saved_len);
            Ok(())
        }
        4 => walk_dim_rec(host, p, root, aux, st),
        _ => Ok(()),
    }
}
pub fn derived_dim_match(
    p: *const CScopePlan,
    g: *const sift_abi::PgNode,
    dim_out: &mut i32,
    mask_out: &mut u32,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&de_ext);
    let root = (unsafe { (*p).root }) as usize as u64;
    let mut state = DerivedDimState::default();
    if !run_derived_dim_precheck(&h, root, p2u(g))? {
        return Ok(false);
    }
    walk_dim_rec(
        &h,
        p.cast_mut().cast(),
        root,
        (g.cast_mut()) as usize as u64,
        &mut state,
    )?;
    let Some((d, m)) = state.finish() else {
        return Ok(false);
    };
    *dim_out = d;
    *mask_out = m;
    Ok(true)
}
fn apply_dim_rewrites(
    expr: u64,
    origs: &[u64],
    vals: &[*mut sift_abi::PgNode],
) -> Result<u64, SiftError> {
    if origs.is_empty() {
        return Ok(expr);
    }
    Ok(cat::cat_ap_var_mut_cb(
        expr,
        4,
        0,
        0,
        ptr::null_mut(),
        0,
        origs.as_ptr().cast_mut().cast(),
        vals.as_ptr().cast_mut().cast(),
        origs.len() as u64,
    )?
    .0)
}
fn collect_dim_rewrites(
    p: *const CScopePlan,
    n: u64,
    origs: &mut Vec<u64>,
    vals: &mut Vec<*mut sift_abi::PgNode>,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(true);
    }
    let t = tag(n)?;
    if t == 20 {
        let root = unsafe { (*p).root }.cast::<c_void>();
        let sps = nodes::alternativesubplan_subplans(n)?;
        for sp in crate::plan::scope::pg_leaf::list_ptrs(sps) {
            if nodes::lookup_subplan_ok((root) as usize as u64, sp)? != 0 {
                let cp = copy_obj(sp)?;
                let (mut o2, mut v2) = (Vec::new(), Vec::new());
                if !collect_dim_rewrites(p, cp, &mut o2, &mut v2)? {
                    return Ok(false);
                }
                let repl = apply_dim_rewrites(cp, &o2, &v2)? as usize as *mut sift_abi::PgNode;
                origs.push(n);
                vals.push(repl);
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if let Some((d, ty, tm, co)) = match_dim_ref(p, n)? {
        let v = cat::cat_ap_make_var(
            u64::from(ty),
            tm as i64 as u64,
            u64::from(co),
            (d + 1) as u64,
        )?;
        origs.push(n);
        vals.push(v);
        return Ok(true);
    }
    let kids = cat::walk_expr_children(n)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
        if !collect_dim_rewrites(p, item, origs, vals)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn derived_dim_rewrite(
    p: *const CScopePlan,
    g: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = copy_obj((g) as usize as u64)?;
    let (mut origs, mut vals) = (Vec::new(), Vec::new());
    if !collect_dim_rewrites(p, cp, &mut origs, &mut vals)? {
        return Ok(ptr::null_mut());
    }
    let out = apply_dim_rewrites(cp, &origs, &vals)?;
    if out == 0 {
        return Ok(ptr::null_mut());
    }
    let _ = nodes::fix_ops(out)?;
    Ok(u2p(out))
}
pub fn map_arg_chain(e: u64, path_out: Option<&mut u64>) -> Result<u64, SiftError> {
    let h = PgScopeHost::new(&de_ext);
    let (v, path) = run_map_arg_chain(&h, e)?;
    if v == 0 {
        return Ok(0);
    }
    if let Some(po) = path_out {
        *po = path;
    }
    Ok(v)
}
/* ---- List cube (`agg_plan_scope_b.c`) ---- */
pub(super) fn lc_var_col_idx(
    p: *const CScopePlan,
    n: *mut sift_abi::PgNode,
    use_val: bool,
) -> Result<Option<i32>, SiftError> {
    let pl = unsafe { &*p };
    let (t, inner) = strip_relabel((n) as usize as u64)?;
    if t != 1 {
        return Ok(None);
    }
    let v0 = scope_pg::variable(inner, 0)?;
    let lc_id = scope_pg::relation_base(pl.lc_rel.cast())?.0;
    let att = v0[1] as i16 as i32;
    if v0[0] != lc_id || v0[2] != 0 || att < 1 || att > pl.lc_ncols {
        return Ok(None);
    }
    let idx = if use_val {
        pl.lc_col_val[(att - 1) as usize]
    } else {
        pl.lc_col_str[(att - 1) as usize]
    };
    Ok(if idx < 0 { None } else { Some(i32::from(idx)) })
}
pub(super) fn lc_prepare_schema(p: *mut CScopePlan) -> Result<Option<i32>, SiftError> {
    lc_prepare_schema_ex(p, false, false)
}
pub(super) fn lc_prepare_schema_ex(
    p: *mut CScopePlan,
    want_mapped: bool,
    want_pf: bool,
) -> Result<Option<i32>, SiftError> {
    unsafe {
        let pl = &mut *p;
        if pl.lc_rel.is_null() || pl.layout.nlist_cubes == 0 {
            return Ok(None);
        }
        let (mut col, mut path, mut rtf) = (0i32, 0u64, ptr::null_mut::<sift_abi::PgNode>());
        if !fn_rel_path(
            pl.root,
            pl.lc_rel.cast_const().cast(),
            p,
            want_mapped,
            true,
            Some(&mut col),
            None,
            Some(&mut path),
            Some(&mut *(&raw mut rtf).cast()),
        )? {
            return Ok(None);
        }
        let Some(wp) = expected_path(p, col, path, "[]")? else {
            return Ok(None);
        };
        let ncols = cat::tail::schema_col(p.cast(), 0, 0)?[0] as i32;
        let want_complete: u8 = if want_mapped { 3 } else { 1 };
        let mut matched = -1i32;
        for g in 0..pl.layout.nlist_cubes as usize {
            let lc = &pl.layout.list_cubes[g];
            if (lc.complete & 3) == want_complete
                && (!want_pf || (lc.complete & 4) != 0)
                && (lc.parent_leaf as i32) < ncols
            {
                let ci = cat::tail::schema_col(p.cast(), 0, u64::from(lc.parent_leaf))?;
                let pstr = guard::cstr_or_empty(u2p::<c_char>(ci[2]));
                if ci[2] != 0 && pstr == wp {
                    matched = g as i32;
                    break;
                }
            }
        }
        if matched < 0 {
            return Ok(None);
        }
        let rtf_info = nodes::rangetblfunction_funcexpr_fields(rtf.cast())?;
        let nnames = list_len(rtf_info.1)?;
        if nnames <= 0 || nnames > SCOPE_MAX_LC_COLS_C as i32 {
            return Ok(None);
        }
        pl.lc_ncols = nnames;
        pl.lc_col_str[..nnames as usize].fill(-1);
        pl.lc_col_val[..nnames as usize].fill(-1);
        let lc = pl.layout.list_cubes[matched as usize];
        for att in 0..nnames as usize {
            let cn_ptr = nodes::string_value(list_nth(rtf_info.1, att as i32)?)?;
            let cn = guard::cstr_or_empty(cn_ptr.cast::<c_char>());
            let ct = list_nth_oid(rtf_info.2, att as i32)?;
            if ct == OID_TEXT {
                pl.lc_col_str[att] = find_lc_leaf(p, &lc.str_leaf[..lc.nstr as usize], &wp, cn)?;
            }
            if pl.lc_col_str[att] < 0 && matches!(ct, 701 | 700 | 21 | 23 | 20) {
                pl.lc_col_val[att] = find_lc_leaf(p, &lc.val_leaf[..lc.nval as usize], &wp, cn)?;
            }
        }
        Ok(Some(matched))
    }
}
fn find_lc_leaf(p: *const CScopePlan, leaves: &[u16], wp: &str, cn: &str) -> Result<i8, SiftError> {
    for (idx, &leaf) in leaves.iter().enumerate() {
        let ci = cat::tail::schema_col(p.cast_mut().cast(), 0, u64::from(leaf))?;
        if ci[2] != 0 {
            let lp = unsafe { guard::cstr_or_empty(u2p::<c_char>(ci[2])) };
            if lc_path_matches_col(lp.as_bytes(), wp.as_bytes(), cn.as_bytes()) {
                return Ok(idx as i8);
            }
        }
    }
    Ok(-1)
}
pub(super) fn lc_ext(
    tc: Option<&TryAuxCtx>,
    matched_cell: Option<&core::cell::Cell<i32>>,
    op: u32,
    a: *mut sift_abi::PgNode,
    b: u64,
    c: i32,
    _in_u64: &[u64],
    in_i32: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            100 => {
                out[0] = u64::from(if c == 0 {
                    fn_rel_path(
                        a.cast(),
                        u2p(b),
                        ptr::null(),
                        false,
                        true,
                        None,
                        None,
                        None,
                        None,
                    )?
                } else {
                    let tc_ref =
                        tc.ok_or_else(|| SiftError::invariant("missing scope target context"))?;
                    let rels = (*tc_ref.semi).rels;
                    fn_rel_isolated(a.cast(), u2p(b), (rels) as usize as u64)?
                });
            }
            101 => {
                let tc = tc.ok_or_else(|| SiftError::invariant("missing scope target context"))?;
                let mut p = init_aux_scope_plan(tc, in_i32[0], in_i32[1], outer_join(tc.root)?)?;
                p.lc_rel = a.cast();
                let lc_lat = scope_pg::relation_base(a)?.2;
                if !p.fact.is_null()
                    && !p.pairs.is_null()
                    && !p.outer
                    && bms_is_member(scope_pg::relation_base(p.fact.cast())?.0 as i32, lc_lat)?
                    && fact_ok(tc.root, p.fact.cast())?
                    && scope_pg::relation_shape(p.pairs.cast())?.2 == 0
                    && sift_agg_scope_pairs_ok(&mut p)
                    && sift_agg_scope_pairs_joined(&mut p)
                    && sift_agg_scope_compile_summary_rel(&mut p, tc.extra, tc.out)
                {
                    let copy = pg_alloc_typed::<CScopePlan>(1, false)?;
                    *copy = p;
                    add_path_parts(
                        list_make1((copy.cast::<c_void>()) as usize as u64)?,
                        tc.input_rel,
                        tc.out,
                        tc.extra,
                    )?;
                    out[0] = 1;
                }
            }
            102 => {
                let p = a.cast::<CScopePlan>();
                if c == 0 || c == 1 {
                    if let Some(idx) =
                        lc_var_col_idx(p, b as usize as *mut sift_abi::PgNode, c == 1)?
                    {
                        out[0] = 1;
                        out[1] = idx as i64 as u64;
                    } else {
                        out[1] = (-1i64) as u64;
                    }
                } else {
                    let pl = &*p;
                    out[0] = if c == 2 {
                        u64::from(pl.spec.lc_nfilters)
                    } else {
                        u64::from(pl.spec.list_cube)
                    };
                }
            }
            103 => {
                let p = &mut *a.cast::<CScopePlan>();
                let mut vidx = -1i16;
                if b != 0 {
                    vidx = list_len((p.spec.lc_filter_vals) as usize as u64)? as i16;
                    let s = text_datum_to_string(scope_pg::constant(b, 0)?[2])?;
                    let cs = cstr_to_pg(&s)?;
                    let st_node = cat::make_string(cs.cast())?;
                    p.spec.lc_filter_vals =
                        u2p(lappend((p.spec.lc_filter_vals) as usize as u64, st_node)?);
                }
                out[0] = u64::from(p.spec.lc_nfilters);
                let idx = p.spec.lc_nfilters as usize;
                p.spec.lc_filters[idx] = CScopeListCubeFilter {
                    str_idx: in_i32[0] as u8,
                    op: in_i32[1] as u8,
                    is_where: c as u8,
                    val_idx: vidx,
                };
                p.spec.lc_nfilters += 1;
            }
            104 => {
                let p = a.cast::<CScopePlan>();
                if c == 0 {
                    if let Some(m) = lc_prepare_schema(p)? {
                        if let Some(cell) = matched_cell {
                            cell.set(m);
                        }
                        out[0] = 1;
                        out[1] = scope_pg::relation_base((*p).lc_rel.cast())?.1;
                    }
                } else {
                    let pl = &mut *p;
                    pl.spec.list_cube = true;
                    pl.spec.lc_group_idx = matched_cell.map_or(0, |c| c.get() as u8);
                }
            }
            105 => {
                let r = cat::tail::unfiltered_aggregate_kind(a)?;
                out[0] = r.0;
                out[1] = r.1;
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn try_list_cube(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    let (rels, folded) = unsafe { (((*tc.semi).rels) as usize as u64, (*tc.semi).folded) };
    let _ext = PgScopeHost::bind(|op, a, b, c, iu, ii, ib| {
        lc_ext(
            Some(tc),
            None,
            op,
            a as usize as *mut sift_abi::PgNode,
            b,
            c,
            iu,
            ii,
            ib,
        )
    });
    let h = PgScopeHost::new(&_ext);
    if run_try_list_cube(&h, p2u(tc.root), rels, folded)? {
        return Ok(true);
    }
    two_level::try_two_level_list_cube(tc)
}
pub fn list_cube_prepare(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let matched = core::cell::Cell::new(-1i32);
    let _ext = PgScopeHost::bind(|op, a, b, c, iu, ii, ib| {
        lc_ext(
            None,
            Some(&matched),
            op,
            a as usize as *mut sift_abi::PgNode,
            b,
            c,
            iu,
            ii,
            ib,
        )
    });
    let h = PgScopeHost::new(&_ext);
    run_lc_prepare_where(&h, p2u(p))
}
pub fn list_cube_group(
    p: *mut CScopePlan,
    g: *mut sift_abi::PgNode,
    slot_out: &mut i32,
) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    if !pl.spec.list_cube {
        return Ok(false);
    }
    let Some(sidx) = lc_var_col_idx(p, g, false)? else {
        return Ok(false);
    };
    let Some(slot) = lc_assign_group_slot(
        &mut pl.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR],
        &mut pl.spec.lc_ngroup_strs,
        sidx as u8,
    ) else {
        return Ok(false);
    };
    *slot_out = slot;
    Ok(true)
}
pub fn list_cube_out_col(p: *mut CScopePlan, n: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    let pl = unsafe { &mut *p };
    if !pl.spec.list_cube {
        return Ok(-1);
    }
    let Some(sidx) = lc_var_col_idx(p, n.cast_mut(), false)? else {
        return Ok(-1);
    };
    let nf = pl.spec.lc_nfilters as usize;
    let mut triples = [(0u8, 0u8, 0u8); 16];
    for f in 0..nf.min(16) {
        triples[f] = (
            pl.spec.lc_filters[f].str_idx,
            pl.spec.lc_filters[f].op,
            pl.spec.lc_filters[f].is_where,
        );
    }
    Ok(lc_find_or_add_out_col(
        &mut pl.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR],
        &mut pl.spec.lc_ngroup_strs,
        &triples[..nf.min(16)],
        sidx as u8,
    ))
}
pub(super) fn with_lc_host<R>(f: impl FnOnce(&PgScopeHost<'_>) -> R) -> R {
    let h = PgScopeHost::new(&|op, x, y, c, iu, ii, ib| {
        lc_ext(
            None,
            None,
            op,
            x as usize as *mut sift_abi::PgNode,
            y,
            c,
            iu,
            ii,
            ib,
        )
    });
    f(&h)
}
pub fn list_cube_agg(
    p: *mut CScopePlan,
    written: *mut sift_abi::PgNode,
    a: *mut sift_abi::PgNode,
    g: *mut CSiftAggCall,
) -> Result<bool, SiftError> {
    let Some((kind, att, typ, fc)) = with_lc_host(|h| run_lc_agg(h, p2u(p), p2u(a)))? else {
        return Ok(false);
    };
    let restype = nodes::aggref_args_fields(written)?.2 as u32;
    unsafe {
        let mut call: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        call.kind = kind as u32;
        call.arg = plain_agg_col(att, typ, 0);
        call.restype = restype;
        call.fclause = fc;
        *g = call;
    }
    Ok(true)
}
pub fn list_cube_finalize(p: *mut CScopePlan) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        if !pl.spec.list_cube {
            return Ok(true);
        }
        let whole = sift_agg_scope_windows_whole_units(p);
        Ok(lc_finalize_flags_ok(
            sift_vec::scope_plan::cube_dim_engine::LcFinalizeFlagsOkArgs {
                has_dim_usage: pl.spec.has_dim_usage,
                by_member: pl.spec.by_member,
                has_distinct_agg: pl.has_distinct_agg,
                nlookups: pl.spec.nlookups,
                nbin_bands: pl.spec.nbin_bands,
                nperiods: pl.spec.nperiods,
                nkey_rel_groups: pl.spec.nkey_rel_groups,
                month_shifted: pl.spec.month_shifted,
                map_each: pl.spec.map_each,
                windows_whole: whole,
            },
        ))
    }
}
