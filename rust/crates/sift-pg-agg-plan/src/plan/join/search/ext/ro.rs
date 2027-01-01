use crate::plan::abi::join::CSiftAggJoinShape;
use crate::plan::expr::jsonb_check;
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{
    ExprMutate, OID_JSONB, SIFT_AGG_ARM_SINGLE, SIFT_AGG_PGX_RELID, SVD_ARITH, SVD_NUM_EXPR, SVD_PG_EXPR,
    bms_singleton, p_u64, pc_u64, pg_copy_object, pg_cost_gucs, pg_node_tag, pg_var_info, u64_p,
};
use crate::plan::join::search::{HOST, exports, reads::FactReads};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_col_api::agg_join::host::JoinHost;
use sift_col_api::agg_join::{dim_guard, dim_guard_tree, td_order};
use sift_host::SiftError;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{borrow::PgSet, planner::live};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
#[repr(C)]
struct PgExprFactMap {
    p: *mut u8,
    sh: *mut u8,
    it: *const CSiftAggPgItem,
}
fn pk_ec_in(pks: PgListRef<'_, sys::Node>, ec: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    for pk in pks.iter().flatten() {
        if join_host::pathkey_pk_eclass(pk.as_ptr().cast())? == ec.as_ptr().cast() {
            return Ok(true);
        }
    }
    Ok(false)
}
impl ExprMutate for PgExprFactMap {
    fn step(&mut self, node: u64) -> Result<u64, SiftError> {
        unsafe {
            if node == 0 {
                return Ok(0);
            }
            let m = self;
            if pg_node_tag(p_u64(node))? == 1 {
                let (varno, varattno, _, varlevelsup, _, _, _) = pg_var_info(p_u64(node))?;
                let (k, it) = (i32::from(varattno) - 1, &*m.it);
                if varno == SIFT_AGG_PGX_RELID && varlevelsup == 0 && k >= 0 && k < it.nin {
                    let col = &it.col[k as usize];
                    let mut attno = i32::from(col.attno);
                    if col.src == 0 && col.jleaf == 0 && col.jmember == 0 && attno > 0 {
                        let p1 = join_host::structs::tail::element_plan(m.p.cast());
                        let p2 = join_host::structs::tail::aggregate_ops(PgRef::from_raw(m.p.cast()))?;
                        let is_table = (&*p1.spec.cast::<CSiftAggSpec>()).is_table;
                        if !is_table {
                            let ix: *mut u8 = p_u64(p2[3]);
                            attno = if !ix.is_null() {
                                let ncols = ((join_host::structs::tail::index(ix.cast())?[2] >> 16) & 0xffff) as i32;
                                if attno <= ncols {
                                    join_host::structs::tail::index_size(ix.cast(), (attno - 1) as u64)?[2] as i64
                                        as i32
                                } else {
                                    0
                                }
                            } else {
                                0
                            };
                        }
                        if attno > 0 {
                            let fact = (&*m.sh.cast::<CSiftAggJoinShape>()).fact;
                            let frelid = join_host::structs::relation(fact.cast())?[0] >> 32;
                            return join_host::complex::ast_copy_3(
                                PgRef::from_raw(p_u64(node)),
                                frelid,
                                frelid,
                                attno as u64,
                                attno as u64,
                            )
                            .map(|out| out[0].addr() as u64);
                        }
                    }
                }
                return pg_copy_object(p_u64(node));
            }
            join_host::mutate_expr(node, m)
        }
    }
}
fn virtual_expr_may_raise_after(
    root: u64,
    expr: Option<PgRef<'_, sys::Node>>,
    quals: Option<PgRef<'_, sys::Node>>,
) -> Result<bool, SiftError> {
    let Some(expr) = expr else {
        return Ok(false);
    };
    Ok(if root != 0 {
        crate::ile::safety::planned_virtual_expr_may_raise_after_impl(
            p_u64(root),
            crate::pg::opt_abi(Some(expr)),
            quals.map_or(ptr::null_mut(), |q| q.as_ptr().cast()),
        )?
    } else {
        crate::ile::safety::node_may_raise_impl(expr.as_ptr().cast())?
    })
}
fn pre_derive_raises(
    p_r: PgRef<'_, sift_pg_sys::pg::Node>,
    sh_r: Option<PgRef<'_, CSiftAggJoinShape>>,
    quals_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
) -> Result<bool, SiftError> {
    let p: *mut u8 = p_r.as_ptr().cast();
    let sh: *mut u8 = sh_r.map_or(ptr::null_mut(), |r| r.as_ptr().cast());
    let quals: *mut u8 = quals_r.map_or(ptr::null_mut(), |r| r.as_ptr().cast());
    unsafe {
        let p0 = join_host::structs::tail::aggregate_plan(p.cast())?;
        let p1 = join_host::structs::tail::element_plan(p.cast());
        let p3 = join_host::structs::tail::aggregate_flags(p.cast())?;
        if ((p3[0] >> 1) & 1) != 0 {
            return Ok(true);
        }
        let sp = &*p1.spec.cast::<CSiftAggSpec>();
        let nd = (sp.nderive as usize).min(sp.derive.len());
        for k in 0..nd {
            let dk = sp.derive[k].kind;
            if dk == SVD_ARITH || dk == SVD_NUM_EXPR {
                return Ok(true);
            }
            if dk == SVD_PG_EXPR {
                let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
                sift_pg_base::pg::pg_try_call(|| {
                    crate::plan::s1::exports::sift_agg_pgexpr_item(
                        p1.spec.cast(),
                        (&raw const sp.derive[k]).cast(),
                        (&raw mut it).cast(),
                    )
                })?;
                let mut expr = it.expr;
                if !quals.is_null() && !sh.is_null() {
                    let mut map = PgExprFactMap { p: p.cast(), sh: sh.cast(), it: &raw const it };
                    expr = p_u64(map.step(u64_p(expr))?);
                }
                if virtual_expr_may_raise_after(p0[0], PgRef::from_raw(expr.cast()), quals_r)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub(crate) fn handle_ro_ext(op: u32, a_raw: u64, b: u64, c: i32, in_u64: &[u64]) -> Result<[u64; 4], SiftError> {
    let a: *mut u8 = p_u64(a_raw);
    unsafe {
        let mut out = [0u64; 4];
        match op {
            240 => {
                let memo = sift_pg_base::pg::planner::live::<sys::MemoizePath, _>(a)?;
                out[0] = u64_p(memo.param_exprs().as_ptr());
                out[1] = memo.subpath().and_then(|p| p.parent()).map_or(0, |r| u64_p(r.relids().as_ptr()));
            }
            241 => {
                let (r0, r2) = (join_host::structs::relation(a.cast())?, join_host::structs::relation_paths(a.cast())?);
                out = [r2[0], r2[1], (r0[0] >> 19) & 1, 0];
            }
            242 => {
                if c == 0 {
                    let rc = join_host::structs::case_when(ptr::null_mut(), PgRef::from_raw(a.cast()))?;
                    out[0] = rc[2];
                    out[1] = rc[3];
                } else {
                    out[0] = u64::from(super::pairs::rel_index_key(
                        sift_pg_base::pg::planner::live(a)?,
                        sift_pg_base::pg::planner::live(p_u64::<u8>(b))?,
                        sift_pg_base::pg::planner::live(p_u64::<u8>(in_u64[0]))?,
                    )?);
                }
            }
            243 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                if c == 0 {
                    if p0[3] == 0 {
                        return Ok(out);
                    }
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    out[0] = 1 | (u64::from(x.elem.semi) << 1) | (u64::from(!x.resid.is_null()) << 2);
                    out[1] = if x.elem.semi { x.nmain } else { x.td_after } as u64;
                } else {
                    let d = (c - 1) as usize;
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let xd = &x.dim[d];
                    let mut ok = x.on[d].is_null()
                        && !xd.first_row
                        && !xd.probed
                        && xd.nkeys > 0
                        && exports::join_dim_rel_ok(
                            sift_pg_base::pg::planner::live(p_u64::<u8>(p0[0]))?,
                            sift_pg_base::pg::planner::live(sh.dim[d].rel)?,
                            sh.nd,
                        )?;
                    for k in 0..xd.nkeys.max(0) as usize {
                        if !ok {
                            break;
                        }
                        let key_is_col = xd.kres[k] == 0 && xd.kcol[k] > 0;
                        if !key_is_col
                            || xd.fsrc[k] != 0
                            || xd.kx[k] != 0
                            || xd.fatt[k] <= 0
                            || xd.fatt[k] >= 16384
                            || xd.ftype[k] == OID_JSONB
                        {
                            ok = false;
                        }
                    }
                    out[0] = u64::from(xd.mode);
                    out[1] = u64::from(ok);
                }
            }
            244 => {
                let pks3 = join_host::structs::planner_keys(PgRef::from_raw(a.cast()))?;
                let qpk = join_host::structs::planner_params(a.cast())?[0];
                if c == 0 {
                    let spk = p_u64::<u8>(join_host::structs::tail::path_keys(p_u64(b))?[3]);
                    let ec = if let Some(pk) = client::list_ptrs(spk.cast()).next() {
                        join_host::pathkey_pk_eclass(pk.cast())?
                    } else {
                        ptr::null_mut::<c_void>().cast()
                    };
                    out[0] = u64::from(match PgRef::from_raw(ec.cast()) {
                        Some(ec_r) => {
                            !pk_ec_in(PgListRef::from_raw(p_u64(pks3[0])), ec_r)?
                                && !pk_ec_in(PgListRef::from_raw(p_u64(pks3[1])), ec_r)?
                                && !pk_ec_in(PgListRef::from_raw(p_u64(pks3[2])), ec_r)?
                                && !pk_ec_in(PgListRef::from_raw(p_u64(pks3[3])), ec_r)?
                                && !pk_ec_in(PgListRef::from_raw(p_u64(qpk)), ec_r)?
                        }
                        None => false,
                    });
                } else {
                    let s: *mut u8 = p_u64(in_u64[0]);
                    let q: *mut u8 = p_u64(in_u64[1]);
                    let unused = c == 2;
                    let s_pk = join_host::structs::tail::path_keys(s.cast())?[3];
                    let q_pk = p_u64::<u8>(join_host::structs::tail::path_keys(q.cast())?[3]);
                    let same_or_better = join_host::pathkeys_contained(s_pk, PgRef::from_raw(q_pk.cast()))? != 0;
                    let s1 = join_host::structs::tail::path_costs(s.cast())?;
                    let q1 = join_host::structs::tail::path_costs(q.cast())?;
                    let sc = f64::from_bits(s1[2]);
                    let qc = f64::from_bits(q1[2]);
                    let gucs = pg_cost_gucs()?;
                    let d_cmp =
                        join_host::structs::tail::disabled(PgRef::from_raw(q.cast()), PgRef::from_raw(s.cast()))?;
                    let not_more_dis = d_cmp[0] == 0;
                    let less_dis = d_cmp[1] != 0;
                    let cost_beats = if less_dis {
                        true
                    } else {
                        let _ = gucs.disable_cost;
                        if same_or_better { qc < sc } else { qc * 1.02 <= sc }
                    };
                    let q0 = join_host::complex::tail::path_info(q.cast())?;
                    let s0 = join_host::complex::tail::path_info(s.cast())?;
                    let o0 = join_host::structs::relation(p_u64(b))?;
                    let par_ok = ((q0[0] >> 11) & 1) != 0 || ((s0[0] >> 11) & 1) == 0 || ((o0[0] >> 19) & 1) == 0;
                    let mut order_ok = unused || same_or_better;
                    if !order_ok && matches!(o0[0] & 0xff, 4 | 5) {
                        let par_r = p_u64::<u8>(join_host::structs::planner(a.cast())?[1]);
                        let par_ok_lim = par_r.is_null() || {
                            let pp = join_host::structs::planner(par_r.cast())?[0];
                            join_host::structs::query_limits(pp)?[1] == 0
                                && f64::from_bits(join_host::structs::planner_costs(par_r.cast())?[0]) <= 0.0
                        };
                        if par_ok_lim {
                            let sp = crate::plan::host::pg::sort_path(a.cast(), p_u64(b), q.cast(), p_u64(s_pk), -1.0)?;
                            if (join_host::compare_paths(sp, s.cast(), 0, &[])?[0] as i64) < 0 {
                                order_ok = true;
                            }
                        }
                    }
                    if !order_ok {
                        order_ok = (pks3[0] == 0
                            || join_host::pathkeys_contained(pks3[0], PgRef::from_raw(q_pk.cast()))? != 0)
                            && (pks3[1] == 0
                                || join_host::pathkeys_contained(pks3[1], PgRef::from_raw(q_pk.cast()))? != 0)
                            && (pks3[2] == 0
                                || join_host::pathkeys_contained(pks3[2], PgRef::from_raw(q_pk.cast()))? != 0)
                            && (pks3[3] == 0
                                || join_host::pathkeys_contained(pks3[3], PgRef::from_raw(q_pk.cast()))? != 0)
                            && (qpk == 0 || join_host::pathkeys_contained(qpk, PgRef::from_raw(q_pk.cast()))? != 0);
                    }
                    out[0] = u64::from(cost_beats && not_more_dis && par_ok && order_ok);
                }
            }
            245 => {
                let r0 = join_host::structs::planner(a.cast())?;
                let pks3 = join_host::structs::planner_keys(PgRef::from_raw(a.cast()))?;
                let qpk = join_host::structs::planner_params(a.cast())?[0];
                if c == 0 {
                    let q1 = join_host::structs::query_clauses(r0[0])?;
                    out[0] = u64::from(
                        q1[0] != 0 && pks3[2] != 0 && pks3[0] == 0 && pks3[1] == 0 && pks3[3] == 0 && r0[1] == 0,
                    );
                } else if c == 1 {
                    let pk = p_u64::<u8>(join_host::structs::tail::path_keys(p_u64(b))?[3]);
                    let res = join_host::complex::tail::pathkeys_prefix(
                        PgRef::from_raw(p_u64(pks3[2])),
                        PgRef::from_raw(pk.cast()),
                    )?;
                    out[0] = u64::from(res.0 != 0 || (res.1 as i64) > 0);
                } else {
                    let q2 = join_host::structs::query_limits(r0[0])?;
                    let tf = f64::from_bits(join_host::structs::planner_costs(a.cast())?[0]);
                    out[0] = u64::from(q2[1] != 0 || tf > 0.0);
                    out[1] = u64::from(pks3[0] != 0 || pks3[1] != 0 || pks3[2] != 0 || pks3[3] != 0 || qpk != 0);
                }
            }
            246 => {
                let reads = FactReads {
                    root: live(a)?,
                    fact: c as u32,
                    elements: PgSet::from_raw(p_u64(in_u64[1])),
                    probe: None,
                };
                let paths = PgListRef::<sys::Node>::from_raw(p_u64(b));
                let state = reads.evaluate(paths.of::<sys::Path>(), PgRef::from_raw(p_u64(in_u64[0])), true)?;
                out[0] = state.reads.into();
                out[1] = u64_p(crate::plan::join::pg::bms_from_u32s(state.none_rels.as_slice())?);
            }
            247 => {
                out[0] = if c == 0 {
                    u64::from(dim_guard::eq_builtin_nonraising(&HOST, u64_p(a), b, in_u64[0])?)
                } else {
                    u64::from({
                        let dr = (&HOST).bms_read(in_u64[0])?;
                        dim_guard::dim_expr_non_null(&HOST, u64_p(a), b, &dr)?
                    })
                };
            }
            248 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                let erelid = join_host::structs::relation(sh.elem.cast())?[0] >> 32;
                let frelid = join_host::structs::relation(sh.fact.cast())?[0] >> 32;
                let fns = join_host::complex::tail::planner_entry(PgRef::from_raw(a.cast()), erelid)
                    .map(|r| r.functions())
                    .unwrap_or_default();
                for rtf in fns.of::<sift_pg_sys::pg::RangeTblFunction>() {
                    let expr = rtf.funcexpr().as_ptr().cast();
                    let is_fe = pg_node_tag(expr)? == 5;
                    let (kind, arg0) = if is_fe {
                        let fe = join_host::structs::function(expr)?;
                        let kp = jsonb_check::sift_agg_jsonb_srf_want_type(fe[0] as u32);
                        (kp.cast::<c_void>().cast_mut(), fe[3])
                    } else {
                        (ptr::null_mut::<c_void>(), 0)
                    };
                    if crate::ile::safety::planned_expr_may_raise_impl(a.cast(), expr)?
                        && (kind.is_null()
                            || !crate::ile::jsonb::planned_expr_typeof_checked(
                                PgRef::from_raw(a.cast()),
                                PgRef::from_raw(sh.fact.cast()),
                                frelid as u32,
                                arg0,
                                crate::guard::cstr_or_empty(kind.cast()),
                            )?)
                    {
                        out[0] = 1;
                        break;
                    }
                }
            }
            249 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let p1 = join_host::structs::tail::element_plan(a.cast());
                    let p3 = join_host::structs::tail::aggregate_flags(a.cast())?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let sp = &*p1.spec.cast::<CSiftAggSpec>();
                    let fact = sh.fact;
                    let fbri = p_u64::<u8>(join_host::structs::relation(fact.cast())?[2]);
                    let pe = !sh.sub_qual.is_null()
                        && crate::plan::join::pg::bms_num_members(p_u64(
                            join_host::structs::restriction_relids(
                                crate::plan::join::search::ptr_cast(sh.sub_qual),
                                0,
                            )?[0],
                        ))? > 0;
                    let (mut nontest, mut tests, mut guarded) = (false, false, false);
                    for ri in client::list_ptrs(fbri.cast()) {
                        let r0 = join_host::structs::restriction(ri.cast(), 0)?;
                        guarded |=
                            u64_p(crate::plan::qual::filter::guarded_qual_impl(p_u64(p0[0]), fact.cast(), ri.cast())?)
                                != r0[0];
                        if ((r0[1] >> 3) & 1) != 0 || (pe && ri == crate::plan::join::search::ptr_cast(sh.sub_qual)) {
                            continue;
                        }
                        if crate::plan::unnest::exists::plan::unnest_test_ri_inner(
                            &*a.cast(),
                            PgRef::from_raw(ri.cast()),
                        )? {
                            tests |= crate::plan::host::pg::ast_subplans(crate::pg::node_ptr(r0[0]))? != 0
                                || crate::ile::safety::planned_expr_may_raise_after_impl(
                                    p_u64(p0[0]),
                                    crate::pg::node_ptr(r0[0]),
                                    core::ptr::null_mut(),
                                )?;
                        } else if crate::ile::safety::planned_expr_may_raise_after_impl(
                            p_u64(p0[0]),
                            crate::pg::node_ptr(crate::plan::join::pg::u64_p(
                                crate::ile::jsonb::strip_safe_json_casts(a.cast(), p_u64(r0[0]))?,
                            )),
                            core::ptr::null_mut(),
                        )? {
                            nontest = true;
                        }
                    }
                    if tests && crate::ile::jsonb_exact::sift_agg_unnest_tests_exact_safe(a.cast())? {
                        tests = false;
                    }
                    let iq_safe = sp.indexqual.is_null()
                        || !crate::ile::safety::planned_expr_may_raise_after_impl(
                            p_u64(p0[0]),
                            crate::pg::node_ptr(crate::plan::join::pg::u64_p(
                                crate::ile::jsonb::strip_safe_json_casts(a.cast(), sp.indexqual.cast())?,
                            )),
                            core::ptr::null_mut(),
                        )?;
                    let dns_ok = if p0[3] != 0 {
                        let m = (&*pc_u64::<CSiftAggExt>(p0[3])).dim_null_skips_fact;
                        let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                        sh.dim
                            .iter()
                            .take(sh.nd as usize)
                            .enumerate()
                            .all(|(i, d)| m & (1 << i) == 0 || (d.nkeys != 0 && d.on.is_null()))
                    } else {
                        false
                    };
                    out[0] = u64::from(nontest)
                        | (u64::from(tests) << 1)
                        | (u64::from(guarded) << 2)
                        | (u64::from(
                            p0[3] == 0
                                || crate::plan::unnest::plan::where_order_unsafe_inner(
                                    &mut *a.cast(),
                                    PgListRef::from_raw(fbri.cast()),
                                )?,
                        ) << 3)
                        | (((p3[0] >> 4) & 1) << 4)
                        | (u64::from(iq_safe) << 5)
                        | (u64::from(dns_ok) << 6);
                    out[1] = if !sh.elem.is_null() { join_host::structs::relation(sh.elem.cast())?[1] } else { 0 };
                } else if c == 1 {
                    out[0] = u64::from(td_order::preserved_exists_reads(&HOST, u64_p(a), b, in_u64[0] != 0)?);
                } else if c == 2 {
                    let x = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                    out[0] = (&*x.cast::<CSiftAggExt>()).nmain as u64;
                } else if (3..100).contains(&c) {
                    let x = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[3]);
                    out[0] = u64::from((&*x.cast::<CSiftAggExt>()).dim[(c - 3) as usize].mode);
                } else if c < 0 {
                    let d = &(&*pc_u64::<CSiftAggJoinShape>(b)).dim[((-c) - 1) as usize];
                    out[0] = u64::from(dim_guard::shape_dim_provably_non_empty(
                        &HOST,
                        u64_p(a),
                        u64_p(ptr::from_ref(d).cast::<c_void>().cast_mut()),
                    )?);
                } else if c == 100 {
                    let reads = FactReads {
                        root: live(a)?,
                        fact: in_u64[0] as u32,
                        elements: PgSet::from_raw(p_u64(in_u64[1])),
                        probe: None,
                    };
                    let state = reads.output(live(p_u64::<u8>(b))?, true)?;
                    out[0] = state.reads.into();
                    out[1] = u64_p(crate::plan::join::pg::bms_from_u32s(state.none_rels.as_slice())?);
                } else if c == 101 {
                    let ov = {
                        let ids = PgSet::from_raw(p_u64(in_u64[0]));
                        let target =
                            sift_planner::join::shape_plan::RelSet::from_slice(&ids.iter().collect::<Vec<_>>());
                        let (ok, m) = super::super::reads::dimension_mask(&*pc_u64(b), &target, true);
                        [u64::from(ok), m as u64]
                    };
                    out[0] = ov[0];
                    out[1] = ov[1];
                    if in_u64[2] == 1 {
                        out[2] = u64_p(
                            exports::join_first_quals(
                                sift_pg_base::pg::planner::live(a)?,
                                sift_pg_base::pg::planner::live(p_u64::<u8>(in_u64[1]))?,
                            )?
                            .as_ptr(),
                        );
                    }
                }
            }
            250 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let x = &mut *p_u64::<CSiftAggExt>(p0[3]);
                if c == 0 {
                    x.cut_equi_only = false;
                    x.dim_empty_none = 0;
                } else if c == 1 {
                    x.quals_first = false;
                    x.empty_reads = 0;
                } else if c == 2 {
                    x.quals_first = false;
                    x.cut_equi_only = true;
                    x.empty_reads = in_u64[0] as u32;
                } else {
                    if in_u64[0] != 0 {
                        x.quals_first = true;
                    }
                    x.empty_reads = in_u64[1] as u32;
                    x.dim_empty_none = in_u64[2] as u32;
                    if x.empty_reads == 1 && x.first_quals.is_null() {
                        x.first_quals = if b != 0 {
                            p_u64(b)
                        } else {
                            exports::join_first_quals(
                                sift_pg_base::pg::planner::live(p_u64::<u8>(p0[0]))?,
                                sift_pg_base::pg::planner::live(p_u64::<u8>(in_u64[3]))?,
                            )?
                            .as_ptr()
                            .cast()
                        };
                    }
                }
            }
            251 => {
                if c >= 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let ov = {
                        let (ok, g, ar) =
                            dim_guard_tree::shape_dim_guards(&HOST, p0[0], p0[2], b, (c as u64) as usize)?;
                        [u64::from(ok), g as u64, ar as u64]
                    };
                    let xd = &mut (&mut *p_u64::<CSiftAggExt>(p0[3])).dim[c as usize];
                    xd.guard_dims = ov[1] as u32;
                    xd.guard_any_row = ov[2] as u32;
                    out[0] = ov[0];
                } else if c == -3 {
                    exports::join_refuse_unread_lookup()?;
                } else if c == -1 {
                    out[0] = u64::from(crate::plan::pb::join_star::join_eclasses_raise_rs(
                        PgRef::from_raw(a.cast()),
                        p_u64(b),
                    )?);
                } else if crate::plan::pb::join_safety::join_rel_raises_impl(
                    sift_pg_base::pg::planner::live(a)?,
                    sift_pg_base::pg::planner::live(p_u64::<u8>(in_u64[0]))?,
                    sift_pg_base::pg::borrow::PgSet::from_raw(p_u64(in_u64[1])),
                )? {
                    let one = p_u64::<u8>(bms_singleton(in_u64[3] as u32)?);
                    let ok = crate::plan::pb::exports::card::sift_agg_join_dim_always_read(
                        PgRef::from_raw(a.cast()),
                        PgRef::from_raw(p_u64::<PgNode>(b).cast()),
                        one.cast(),
                    )? && crate::plan::pb::exports::card::sift_agg_join_path_always_read_first(
                        PgRef::from_raw(a.cast()),
                        PgRef::from_raw(p_u64::<PgNode>(in_u64[2]).cast()),
                        one.cast(),
                        false,
                    )?;
                    out[0] = u64::from(!ok);
                }
            }
            252 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let p1 = join_host::structs::tail::element_plan(a.cast());
                let sp = &*p1.spec.cast::<CSiftAggSpec>();
                let parse = join_host::structs::planner(p_u64(b))?[0];
                let tlist = p_u64::<u8>(join_host::structs::query_flags(parse)?[2]);
                let having = p_u64::<u8>(join_host::structs::query_limits(parse)?[0]);
                let jexpr_r = if p0[3] != 0 {
                    let je = (&*pc_u64::<CSiftAggExt>(p0[3])).jexpr;
                    virtual_expr_may_raise_after(b, PgRef::from_raw(je.cast()), None)?
                } else {
                    false
                };
                out[0] = u64::from(
                    spec_gen_raises(sp)?
                        || PgRef::from_raw(a.cast()).map_or(Ok(false), |ar| pre_derive_raises(ar, None, None))?
                        || jexpr_r
                        || crate::ile::safety::planned_expr_may_raise_impl(p_u64(b), sp.filter.cast())?
                        || crate::ile::safety::planned_expr_may_raise_impl(p_u64(b), tlist.cast())?
                        || crate::ile::safety::planned_expr_may_raise_impl(p_u64(b), having.cast())?,
                );
            }
            253 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let p1 = join_host::structs::tail::element_plan(a.cast());
                if c == 0 {
                    let sp = &*p1.spec.cast::<CSiftAggSpec>();
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let gen_r = spec_gen_raises(sp)?;
                    let (jexpr_r, xresid_r) = if p0[3] != 0 {
                        let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                        (
                            virtual_expr_may_raise_after(p0[0], PgRef::from_raw(x.jexpr.cast()), None)?,
                            virtual_expr_may_raise_after(p0[0], PgRef::from_raw(x.resid.cast()), None)?,
                        )
                    } else {
                        (false, false)
                    };
                    let resid_r =
                        crate::ile::safety::planned_rinfos_may_raise_impl(crate::pg::u64_ptr(p0[0]), sh.resid.cast())?
                            || xresid_r;
                    let pdr = PgRef::from_raw(a.cast()).map_or(Ok(false), |ar| {
                        pre_derive_raises(ar, PgRef::from_raw(p_u64(b)), PgRef::from_raw(p_u64(in_u64[0])))
                    })?;
                    let piped = p0[3] != 0 && crate::plan::host::inlines::sift_agg_ext_piped(p_u64(p0[3]));
                    let keeps = crate::plan::cte::cols_api::piped_keeps_fact_rs(PgRef::from_raw(a.cast()))?;
                    out[0] = u64::from(piped)
                        | (u64::from(gen_r) << 1)
                        | (u64::from(jexpr_r) << 2)
                        | (u64::from(resid_r) << 3)
                        | (u64::from(pdr) << 4)
                        | (u64::from(keeps) << 5);
                } else if c < 100 {
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let idx = (c - 1) as usize;
                    out[0] = u64::from(x.dim[idx].mode);
                    out[1] = u64::from(!x.on[idx].is_null());
                } else {
                    let j = (c - 100) as usize;
                    let pq: *mut u8 = p_u64(in_u64[0]);
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let mut r = crate::plan::pb::exports::join::sift_agg_join_dim_raises(
                        PgRef::from_raw(p_u64(p0[0])),
                        PgRef::from_raw(crate::plan::join::search::ptr_cast(&raw const sh.dim[j])),
                        PgRef::from_raw(pq.cast()),
                    )? || virtual_expr_may_raise_after(p0[0], PgRef::from_raw(x.on[j].cast()), None)?;
                    for k in 0..sh.dim[j].nkeys.max(0) as usize {
                        if r {
                            break;
                        }
                        if x.dim[j].kx[k] > 0
                            && crate::ile::safety::planned_expr_may_raise_after_impl(
                                p_u64(p0[0]),
                                crate::plan::join::search::ptr_cast(sh.dim[j].probe[k]),
                                pq.cast(),
                            )?
                        {
                            r = true;
                        }
                    }
                    out[0] = u64::from(r);
                }
            }
            254 => match c {
                0 => out[0] = u64_p((&*a.cast::<CSiftAggJoinShape>()).elem_nest),
                1 => {
                    out[0] = u64::from(crate::ile::safety::planned_expr_may_raise_after_impl(
                        a.cast(),
                        p_u64(b),
                        p_u64(in_u64[0]),
                    )?)
                }
                2 => {
                    out[0] = u64::from(crate::ile::safety::query_expr_may_raise_impl(
                        p_u64(join_host::structs::planner(a.cast())?[0]),
                        p_u64(b),
                    )?)
                }
                3 => {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let pe_unk = (&*pc_u64::<CSiftAggExt>(p0[3])).probe_empty == 4;
                    let mem_r = crate::plan::pb::exports::join::sift_agg_join_memoize_params_may_raise(
                        PgRef::from_raw(p_u64::<PgNode>(p0[0]).cast()),
                        PgRef::from_raw(p_u64::<PgNode>(b).cast()),
                    )?;
                    let td_reord =
                        pc_u64::<CSiftAggJoinShape>(b).as_ref().map_or(Ok(false), exports::join_test_dims_reordered)?;
                    out[0] = u64::from(pe_unk) | (u64::from(mem_r) << 1) | (u64::from(td_reord) << 2);
                }
                4 => {
                    let rel = p_u64::<u8>(join_host::structs::tail::aggregate_plan(a.cast())?[1]);
                    let tuples_bits = join_host::structs::relation_size(rel.cast())?[1];
                    crate::plan::pb::exports::sift_agg_arm_refused_rows(
                        PgRef::from_raw(SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut().cast()),
                        12,
                        None,
                        f64::from_bits(tuples_bits),
                    )?;
                    out[0] = u64::from(crate::plan::host::inlines::agg_refused_at(PgRef::from_raw(a.cast()), 12, None));
                }
                _ => {
                    out[0] = u64::from(crate::plan::host::inlines::agg_refused_at(PgRef::from_raw(a.cast()), 12, None))
                }
            },
            255 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let has_pc = ((join_host::structs::planner(p_u64(p0[0]))?[3] >> 1) & 1) != 0;
                    let fbri = p_u64::<u8>(join_host::structs::relation(sh.fact.cast())?[2]);
                    let fr = crate::ile::safety::planned_rinfos_may_raise_impl(crate::pg::u64_ptr(p0[0]), fbri.cast())?;
                    let lat_safe = super::super::arms::post_join_safe(&*a.cast(), sh)?;
                    out[0] = u64::from(has_pc) | (u64::from(fr) << 1) | (u64::from(lat_safe) << 2);
                    out[1] = if !sh.elem.is_null() { join_host::structs::relation(sh.elem.cast())?[1] } else { 0 };
                } else if c == 1 {
                    let reads = FactReads {
                        root: live(a)?,
                        fact: in_u64[0] as u32,
                        elements: PgSet::from_raw(p_u64(in_u64[1])),
                        probe: Some(in_u64[2] != 0),
                    };
                    out[0] = reads.output(live(p_u64::<u8>(b))?, false)?.reads.into();
                } else {
                    out[0] = u64::from(super::super::probe::key_first(
                        live(a)?,
                        live(p_u64::<u8>(b))?,
                        in_u64[0] as u32,
                        PgSet::from_raw(p_u64(in_u64[1])),
                    )?);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
pub(in crate::plan::join::search) fn spec_gen_raises(sp: &CSiftAggSpec) -> Result<bool, SiftError> {
    Ok((!sp.gen_written.is_null() && crate::plan::cte::cols_api::gen_raises_rs(sp.gen_written.cast())?)
        || (!sp.genref.is_null() && crate::plan::cte::cols_api::gen_raises_rs(sp.genref.cast())?))
}
