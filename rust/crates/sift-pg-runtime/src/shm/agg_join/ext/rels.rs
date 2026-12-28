use crate::abi::consts::DATEVAL_NOEND;
use crate::csys::store::sift_store_ops_any;
use crate::shm::agg_join::{HOST, JoinExtCtx};
use core::ffi::c_void;
use core::ptr;
use sift_col_api::agg_join::common;
use sift_col_api::agg_join::dim_guard;
use sift_col_api::agg_join::dim_guard_tree;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggExt;
use sift_pg_agg_plan::plan::abi::join::{
    CSiftAggExistsTestDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS,
};
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::{
    OID_DATE, OID_TEXT, list_append, list_free, list_len, list_make_ptrs, list_nth, p_u64, pc_u64,
    pg_copy_object, pg_equal, pg_expr_type, pg_node_tag,
};
use sift_planner::join::order_plan::{
    TdClassifyAboveJoinArgs, td_classify_above_join, td_schedule_dims,
};
use sift_planner::join::pair_period::plan_bounds_range;
const BT_EQ: i64 = 3;
pub(crate) fn handle_rels_ext(op: u32, a: *mut u8, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        121 => {
            if c == 0 {
                let r0 = join_host::structs::relation((b as usize as *mut u8).cast())?;
                let relid = (r0[0] >> 32) as u32;
                let rte0 = join_host::complex::tail::planner_rte_info(a.cast(), u64::from(relid))?;
                let rtekind = (rte0.0 & 0xff) as u32;
                let rte_oid = rte0.1;
                let am = join_host::ext::catalog()?[0] as u32;
                let mut owner = rtekind == 0 && join_host::ext::rel_owned(rte_oid)? != 0;
                let mut sifted = false;
                let r3 = join_host::structs::relation_subquery((b as usize as *mut u8).cast())?;
                let nix = list_len(r3[2] as usize as *mut sift_abi::PgList)?;
                for i in 0..nix {
                    let ix = list_nth(r3[2] as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
                    let source = join_host::ext::index_owned(ix.cast())? != 0;
                    let relam = join_host::structs::tail::index(ix.cast())?[1] as u32;
                    owner |= source;
                    sifted |= source || relam == am;
                }
                out[0] = u64::from(relid) | (u64::from(owner) << 32) | (u64::from(sifted) << 33);
                out[1] = r3[3];
            } else {
                let child = join_host::structs::relation_partitions(
                    (b as usize as *mut u8).cast(),
                    c as u64,
                )?[0];
                out[0] = child;
                out[1] = if child != 0 {
                    join_host::structs::relation((child as usize as *mut u8).cast())?[0] >> 32
                } else {
                    0
                };
            }
        }
        122 => {
            out[0] = join_host::ext::catalog()?[3];
            out[1] = u64::from(sift_store_ops_any());
        }
        123 => {
            let rte0 = join_host::complex::tail::planner_rte_info(a.cast(), c as u64)?;
            let rtekind = (rte0.0 & 0xff) as u32;
            let rte1 = join_host::complex::tail::rte_children(a.cast(), c as u64)?;
            if rtekind == 1 {
                out[0] = join_host::volatile(rte1.0)?;
            } else if rtekind == 5 {
                out[0] = join_host::volatile(rte1.1)?;
            } else if rtekind == 3 {
                out[0] = join_host::volatile(rte1.2)?;
            }
        }
        124 => {
            if b == 0 {
                let cp = join_host::ext::tail::custom_path(a.cast())?;
                let rows_bits = join_host::structs::tail::path_costs(a.cast())?[0];
                let mut rows = 0.0f64;
                if (cp[0] & 1) != 0 {
                    let priv0 =
                        list_nth(cp[2] as usize as *mut sift_abi::PgList, 0)?.cast::<c_void>();
                    let spec = join_host::ext::spec_unpack(priv0.cast(), ptr::null_mut())?;
                    rows = if join_host::ext::has_numeric_paths(spec)? != 0 {
                        0.0
                    } else {
                        f64::from_bits(rows_bits)
                    };
                    join_host::ext::tail::spec_free(spec)?;
                } else if (cp[0] & 6) != 0 {
                    rows = f64::from_bits(rows_bits);
                }
                out[0] = rows.to_bits();
            } else {
                match b {
                    1 => {
                        let p = join_host::complex::tail::path_info(a.cast())?;
                        out = [
                            u64::from(
                                join_host::structs::relation((p[2] as usize as *mut u8).cast())?[2]
                                    == 0,
                            ),
                            join_host::complex::tail::path_children(a.cast())?[0],
                            join_host::structs::tail::path_costs(a.cast())?[0],
                            join_host::structs::tail::path_keys(a.cast())?[1],
                        ];
                    }
                    2 => {
                        out[0] = list_len(
                            join_host::structs::tail::path_keys(a.cast())?[1] as usize
                                as *mut sift_abi::PgList,
                        )? as u64
                    }
                    _ => out[0] = join_host::structs::tail::path_costs(a.cast())?[0],
                }
            }
        }
        125 => {
            let te = join_host::structs::target(a.cast())?;
            out[..2].copy_from_slice(&te[..2]);
        }
        _ => {}
    }
    Ok(out)
}
fn mk_cmp(ty: u32, strategy: i32, a: *mut u8, b: *mut u8) -> Result<u64, SiftError> {
    let opf = join_host::complex::type_cache(u64::from(ty))?.0;
    let opno = join_host::family_member(opf, u64::from(ty), u64::from(ty), strategy as i64 as u64)?;
    let ca = pg_copy_object(a.cast())? as usize as *mut u8;
    let cb = pg_copy_object(b.cast())? as usize as *mut u8;
    join_host::complex::boolean_operator(opno, ca.cast(), cb.cast()).map(|out| u64_p(out[0]))
}
fn mk_range_call(
    ctor: u32,
    range: u32,
    lo: *mut u8,
    hi: *mut u8,
    flags: &[u8],
) -> Result<*mut u8, SiftError> {
    join_host::text_datum(
        u64::from(ctor),
        u64::from(range),
        lo.cast(),
        hi.cast(),
        flags.as_ptr().cast_mut().cast(),
    )
    .map(|out| out[0])
    .map(|p| p.cast())
}
fn mk_date(d: i32) -> Result<*mut u8, SiftError> {
    join_host::make_const(u64::from(OID_DATE), 4, d as i64 as u64, 1).map(|out| out[0].cast())
}
fn build_bounds_range_ast(
    lo_of: *mut u8,
    hi_of: *mut u8,
    ty: u32,
    range_oid: u32,
    ctor: u32,
    lo_inc: bool,
    hi_inc: bool,
) -> Result<*mut u8, SiftError> {
    let plan = plan_bounds_range(ty, lo_inc, hi_inc);
    let mut upper = pg_copy_object(hi_of.cast())? as usize as *mut u8;
    if plan.int_max_nullif_width != 0 {
        let max_val: i64 = if plan.int_max_nullif_width == 4 {
            i64::from(i32::MAX)
        } else {
            i64::MAX
        };
        let cmax = join_host::make_const(
            u64::from(ty),
            plan.int_max_nullif_width as u64,
            max_val as u64,
            1,
        )?[0];
        let opf = join_host::complex::type_cache(u64::from(ty))?.0;
        let opno = join_host::family_member(opf, u64::from(ty), u64::from(ty), BT_EQ as u64)?;
        let chi = pg_copy_object(hi_of.cast())? as usize as *mut u8;
        upper =
            join_host::complex::null_if_expression(opno, chi.cast(), cmax, u64::from(ty))?.cast();
    }
    let mut arms: Vec<*mut u8> = Vec::with_capacity(7);
    let defres = join_host::null_const(u64::from(range_oid))?;
    arms.push(defres.cast());
    if plan.need_date_lo_arm {
        let c1 = mk_cmp(OID_DATE, plan.cmp_strategy, lo_of, hi_of)?;
        let dlast = mk_date(plan.date_last_finite_day)?;
        let c2 = mk_cmp(OID_DATE, BT_EQ as i32, lo_of, dlast)?;
        let cond = join_host::make_and(list_make_ptrs(&[c1, c2])?)?;
        let res = if plan.date_lo_unbounded {
            let d1 = mk_date(DATEVAL_NOEND)?;
            let d2 = mk_date(DATEVAL_NOEND)?;
            mk_range_call(ctor, range_oid, d1, d2, b"[]\0")?
        } else {
            join_host::null_const(u64::from(range_oid))?.cast()
        };
        arms.push(cond.cast());
        arms.push(res);
    }
    if plan.need_date_hi_arm {
        let c1 = mk_cmp(OID_DATE, plan.cmp_strategy, lo_of, hi_of)?;
        let dlast = mk_date(plan.date_last_finite_day)?;
        let c2 = mk_cmp(OID_DATE, BT_EQ as i32, hi_of, dlast)?;
        let cond = join_host::make_and(list_make_ptrs(&[c1, c2])?)?;
        let clo = pg_copy_object(lo_of.cast())? as usize as *mut u8;
        let dend = mk_date(DATEVAL_NOEND)?;
        let res = mk_range_call(ctor, range_oid, clo, dend, &plan.date_hi_flags)?;
        arms.push(cond.cast());
        arms.push(res);
    }
    let cond = mk_cmp(ty, plan.cmp_strategy, lo_of, hi_of)? as usize as *mut u8;
    let clo = pg_copy_object(lo_of.cast())? as usize as *mut u8;
    let res = mk_range_call(ctor, range_oid, clo, upper, &plan.flags)?;
    arms.push(cond);
    arms.push(res);
    let _ = OID_TEXT;
    let arms_n: Vec<*mut sift_abi::PgNode> = arms.iter().map(|p| p.cast()).collect();
    join_host::complex::build_expr(u64::from(range_oid), ptr::null_mut(), 1, &arms_n)
        .map(|out| out[0].cast())
}
pub(crate) fn handle_period_ext(
    ctx: JoinExtCtx,
    op: u32,
    a: *mut u8,
    b: u64,
    c: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            160 => {
                let d = &mut (&mut *a.cast::<CSiftAggJoinShape>()).dim[c as usize];
                let kexpr = in_u64[3] as usize as *mut u8;
                d.mode = in_u64[0] as u32;
                d.probe[0] = pc_u64(in_u64[1]);
                d.key[0] = if !kexpr.is_null() {
                    let kt = pg_expr_type(kexpr.cast())?;
                    pc_u64(
                        join_host::complex::make_var(
                            in_u64[2],
                            0,
                            u64::from(kt),
                            (-1i32) as u32 as u64,
                            0,
                        )?[0],
                    )
                } else {
                    pc_u64(in_u64[2])
                };
                d.kexpr[0] = kexpr.cast_const().cast();
                d.nkeys = 1;
                if b != 0 {
                    d.range = p_u64(b);
                }
            }
            161 => {
                let sh = &mut *a.cast::<CSiftAggJoinShape>();
                sh.dim[(c & 0xffff) as usize].bound[((c >> 16) & 1) as usize] = p_u64(b);
            }
            162 => out[0] = join_host::variables(a.cast(), ptr::null_mut(), 1)?[0],
            163 => out[0] = u64::from(common::in_target(&HOST, u64_p(a), b)?),
            164 => {
                if c == 0 {
                    out[0] = join_host::actual_clauses(a.cast())?;
                } else {
                    let quals = in_u64[0];
                    out[0] = join_host::ext::planned_expr_may_raise_after(
                        a.cast(),
                        (b as usize as *mut u8).cast(),
                        (quals as usize as *mut u8).cast(),
                    )?;
                    list_free(quals)?;
                }
            }
            165 => {
                out[0] = u64_p(build_bounds_range_ast(
                    a,
                    b as usize as *mut u8,
                    in_u64[0] as u32,
                    in_u64[1] as u32,
                    in_u64[2] as u32,
                    (c & 1) != 0,
                    (c & 2) != 0,
                )?);
            }
            166 => {
                let d = &mut (&mut *a.cast::<CSiftAggJoinShape>()).dim[c as usize];
                d.nkeys = 0;
                d.mode = b as u32;
                d.range = ptr::null_mut();
                d.on = ptr::null_mut();
            }
            167 => {
                let d = &mut (&mut *a.cast::<CSiftAggJoinShape>()).dim[c as usize];
                d.range = ptr::null_mut();
                d.bound[0] = ptr::null_mut();
                d.bound[1] = ptr::null_mut();
            }
            168 => {
                if let JoinExtCtx::PeriodPlaceRs { fn_ptr } = ctx {
                    out[0] = u64::from(fn_ptr(u64_p(a), b, in_u64[0])?);
                }
            }
            169 => {
                let sh = &mut *a.cast::<CSiftAggJoinShape>();
                let ord = list_make_ptrs(in_u64)?.cast::<sift_abi::PgList>();
                if c < 0 {
                    list_free(u64_p(sh.resid))?;
                    sh.resid = ord;
                } else {
                    let d = &mut sh.dim[c as usize];
                    list_free(u64_p(d.on))?;
                    d.on = ord;
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
fn setop_is_union_all(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let tag = pg_node_tag((n as usize as *mut u8).cast())?;
    if tag == 34 {
        return Ok(true);
    }
    if tag == 35 {
        let s = join_host::structs::set_operation((n as usize as *mut u8).cast())?;
        return Ok(s[0] != 0 && setop_is_union_all(s[1])? && setop_is_union_all(s[2])?);
    }
    Ok(false)
}
fn nonjunk_tle_nth(tlist: *mut u8, nth: i32) -> Result<*mut u8, SiftError> {
    let mut k = 0i32;
    let n = list_len(tlist.cast())?;
    for i in 0..n {
        let tle = list_nth(tlist.cast(), i)?.cast::<c_void>();
        if join_host::structs::target(tle.cast())?[2] == 0 {
            k += 1;
            if k == nth {
                return Ok(tle.cast());
            }
        }
    }
    Ok(ptr::null_mut())
}
fn pk_lead_matches_expr(pathkeys: *mut u8, expr: *mut u8) -> Result<bool, SiftError> {
    if pathkeys.is_null() || expr.is_null() {
        return Ok(false);
    }
    let pk = list_nth(pathkeys.cast(), 0)?.cast::<c_void>();
    let ec = join_host::pathkey_pk_eclass(pk.cast())?;
    if ec.is_null() {
        return Ok(true);
    }
    let eci = join_host::structs::equivalence(ec)?;
    if (eci[0] & 1) != 0 {
        return Ok(true);
    }
    let nm = list_len(eci[1] as usize as *mut sift_abi::PgList)?;
    for i in 0..nm {
        let em = list_nth(eci[1] as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
        if pg_equal(
            (join_host::structs::member(em.cast())?[0] as usize as *mut u8).cast(),
            expr.cast(),
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn td_upper_useful_paths(root: u64, upper: u64) -> Result<u64, SiftError> {
    let gp = dim_guard::guard_paths(&HOST, root, upper)?;
    let r0 = join_host::structs::planner((root as usize as *mut u8).cast())?;
    let q0 = join_host::structs::query_flags(r0[0])?;
    let q1 = join_host::structs::query_clauses(r0[0])?;
    let q2 = join_host::structs::query_limits(r0[0])?;
    let tf =
        f64::from_bits(join_host::structs::planner_costs((root as usize as *mut u8).cast())?[0]);
    let up_par = join_host::structs::relation_paths((upper as usize as *mut u8).cast())?[1];
    if list_len(gp as usize as *mut sift_abi::PgList)? <= 1
        || q1[0] != 0
        || q1[2] != 0
        || ((q0[0] >> 9) & 1) != 0
        || q2[1] != 0
        || tf > 0.0
        || up_par != 0
    {
        return Ok(gp);
    }
    let mut want_col = 0i32;
    let mut pr = r0[1] as usize as *mut u8;
    while !pr.is_null() {
        let pr0 = join_host::structs::planner(pr.cast())?;
        let pq = pr0[0];
        let pq0 = join_host::structs::query_flags(pq)?;
        let pq1 = join_host::structs::query_clauses(pq)?;
        let pq2 = join_host::structs::query_limits(pq)?;
        let pq3 = join_host::structs::query_tree(pq)?;
        let ptf = f64::from_bits(join_host::structs::planner_costs(pr.cast())?[0]);
        if pq1[1] != 0
            || pq1[3] != 0
            || pq1[2] != 0
            || ((pq0[0] >> 9) & 1) != 0
            || pq2[1] != 0
            || ptf > 0.0
        {
            return Ok(gp);
        }
        if pq2[3] != 0 {
            if !setop_is_union_all(pq2[3])? || (pq0[3] != 0 && !pq3[1].is_null()) {
                return Ok(gp);
            }
            if pq1[0] != 0 {
                if pr0[1] != 0 {
                    return Ok(gp);
                }
                let sgc = list_nth(pq1[0] as usize as *mut sift_abi::PgList, 0)?.cast::<c_void>();
                let sgc_ref = join_host::structs::sort_group(sgc.cast(), pq0[2])?[3];
                let mut k = 0i32;
                let ntl = list_len(pq0[2] as usize as *mut sift_abi::PgList)?;
                for i in 0..ntl {
                    let tle =
                        list_nth(pq0[2] as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
                    let ti = join_host::structs::target(tle.cast())?;
                    if ti[2] == 0 {
                        k += 1;
                    }
                    if ti[3] as usize as *mut u8 == sgc_ref.cast() {
                        if ti[2] != 0 {
                            return Ok(gp);
                        }
                        want_col = k;
                        break;
                    }
                }
                if want_col <= 0 {
                    return Ok(gp);
                }
                break;
            }
            pr = pr0[1] as usize as *mut u8;
            continue;
        }
        if pr0[1] != 0
            || ((pq0[0] >> 8) & 1) != 0
            || pq0[3] == 0
            || list_len(pq3[1].cast())? != 1
            || pg_node_tag(list_nth(pq3[1].cast(), 0)?.cast())? != 34
        {
            return Ok(gp);
        }
        if pq1[0] != 0 {
            let sgc = list_nth(pq1[0] as usize as *mut sift_abi::PgList, 0)?.cast::<c_void>();
            let tle = join_host::structs::sort_group(sgc.cast(), pq0[2])?[1];
            let rti = join_host::rangetblref_rtindex(list_nth(pq3[1].cast(), 0)?.cast())? as u32;
            if tle.is_null() {
                return Ok(gp);
            }
            let te_expr = join_host::structs::target(tle)?[0] as usize as *mut u8;
            if pg_node_tag(te_expr.cast())? != 1 {
                return Ok(gp);
            }
            let vi = join_host::structs::variable(te_expr.cast())?;
            let varno = vi[0] as u32;
            let varattno = (vi[0] >> 32) as i32;
            if varno != rti || varattno < 1 {
                return Ok(gp);
            }
            want_col = varattno;
        }
        break;
    }
    let ngp = list_len(gp as usize as *mut sift_abi::PgList)?;
    let mut cheapest = ptr::null_mut::<c_void>();
    for i in 0..ngp {
        let p = list_nth(gp as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
        if cheapest.is_null()
            || (join_host::compare_paths(p.cast(), cheapest.cast(), 0, &[])?[0] as i64) < 0
        {
            cheapest = p;
        }
    }
    if cheapest.is_null() {
        return Ok(gp);
    }
    let mut ctle_expr = ptr::null_mut::<c_void>();
    if want_col > 0 {
        let ctle = nonjunk_tle_nth(q0[2] as usize as *mut u8, want_col)?;
        if ctle.is_null() {
            return Ok(gp);
        }
        ctle_expr = (join_host::structs::target(ctle.cast())?[0] as usize as *mut u8).cast();
    }
    let mut kept = 0u64;
    for i in 0..ngp {
        let p = list_nth(gp as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
        let pk = join_host::structs::tail::path_keys(p.cast())?[3] as usize as *mut u8;
        if (join_host::compare_paths(p.cast(), cheapest.cast(), 0, &[])?[0] as i64) <= 0
            || (want_col > 0 && pk_lead_matches_expr(pk, ctle_expr.cast())?)
        {
            kept = list_append(kept, u64_p(p))?;
        }
    }
    Ok(if kept != 0 { kept } else { gp })
}
pub(crate) fn handle_td_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            220 => {
                let td = &mut *p_u64::<CSiftAggExistsTestDim>(a);
                if c == 0 {
                    out[0] = u64_p(td.rte.array.cast_mut());
                    out[1] = u64::from(td.rte.r#fn);
                } else if c == 1 {
                    td.stage = b as i32;
                } else {
                    out[0] = u64_p(td.ri.cast_mut());
                    out[1] = u64_p(td.resid);
                    out[2] = u64_p(td.elem_quals);
                }
            }
            221 => {
                let fact = (&*pc_u64::<CSiftAggJoinShape>(b)).fact;
                let relid = join_host::structs::relation(fact.cast())?[0] >> 32;
                let want: &[u8] = if c == 1 { b"array\0" } else { b"object\0" };
                out[0] = join_host::ext::jsonb_expr_typeof_checked(
                    (a as usize as *mut u8).cast(),
                    fact.cast(),
                    relid,
                    in_u64[0],
                    want.as_ptr().cast_mut().cast(),
                )?;
            }
            222 => {
                let jp = in_u64[0];
                let other = in_u64[1] as usize as *mut u8;
                let co = in_u64[2];
                let jk = (c & 0xff) as u8;
                let keeps_td = (c & (1 << 8)) != 0;
                let keeps_other = (c & (1 << 9)) != 0;
                let td_outer = (c & (1 << 10)) != 0;
                let jd: u64 = if in_i32[0] >= 0 {
                    u64_p(
                        (&raw const (&*pc_u64::<CSiftAggJoinShape>(b)).dim[in_i32[0] as usize])
                            .cast_mut()
                            .cast::<c_void>(),
                    )
                } else {
                    0
                };
                let other_unparam = join_host::complex::tail::path_info(other.cast())?[3] == 0;
                let pne =
                    other_unparam && dim_guard::join_dim_provably_non_empty(&HOST, a, jp, co)?;
                let (mut hof, mut scov, mut odne, mut mso, mut mhi) =
                    (false, false, false, false, false);
                if jk == 1 {
                    let hp = join_host::structs::tail::hash_path((jp as usize as *mut u8).cast())?;
                    hof = hp[1] != 0;
                    if td_outer && !keeps_td && !pne && !hof && jd != 0 {
                        scov =
                            dim_guard_tree::shape_strict_clauses_cover(&HOST, a, jd, hp[0], true)?;
                    }
                    if !td_outer && !keeps_td && hof {
                        odne =
                            other_unparam && dim_guard::dim_provably_non_empty(&HOST, a, co, true)?;
                    }
                } else if jk == 2 {
                    let mp = join_host::structs::tail::merge_path((jp as usize as *mut u8).cast())?;
                    mso = mp[1] != 0;
                    mhi = mp[2] != 0 && mp[0] != 0;
                    if !td_outer && !keeps_td && mhi && !pne && jd != 0 {
                        scov =
                            dim_guard_tree::shape_strict_clauses_cover(&HOST, a, jd, mp[0], false)?;
                    }
                }
                let (mode, any_row) = td_classify_above_join(TdClassifyAboveJoinArgs {
                    join_kind: jk,
                    keeps_td_side: keeps_td,
                    keeps_other_side: keeps_other,
                    td_outer,
                    provably_non_empty: pne,
                    hash_outer_first: hof,
                    has_single_dim: jd != 0,
                    strict_clauses_cover: scov,
                    other_dim_non_empty: odne,
                    merge_sorts_outer: mso,
                    merge_has_innersort_and_clauses: mhi,
                });
                out[0] = u64::from(mode as u8);
                out[1] = u64::from(any_row);
            }
            223 => {
                let r0 = join_host::structs::planner((a as usize as *mut u8).cast())?;
                let q0 = join_host::structs::query_flags(r0[0])?;
                let q1 = join_host::structs::query_clauses(r0[0])?;
                let q2 = join_host::structs::query_limits(r0[0])?;
                let tf = f64::from_bits(
                    join_host::structs::planner_costs((a as usize as *mut u8).cast())?[0],
                );
                if c == 0 {
                    let o = in_u64[0] as usize as *mut u8;
                    let no_lim = q2[1] == 0 && tf <= 0.0;
                    out[0] = u64::from(no_lim);
                    out[1] = if b != 0 && no_lim {
                        td_upper_useful_paths(a, b)?
                    } else {
                        0
                    };
                    let partial_paths = |rel: *mut u8| -> Result<u64, SiftError> {
                        if !rel.is_null()
                            && ((join_host::structs::relation(rel.cast())?[0] >> 19) & 1) != 0
                        {
                            Ok(join_host::structs::relation_paths(rel.cast())?[1])
                        } else {
                            Ok(0)
                        }
                    };
                    out[2] = partial_paths(b as usize as *mut u8)?;
                    out[3] = partial_paths(o)?;
                } else {
                    out[0] = u64::from(r0[1] == 0 && q2[1] == 0 && tf <= 0.0);
                    out[1] = u64::from(
                        b != 0
                            && join_host::structs::relation_paths((b as usize as *mut u8).cast())?
                                [1]
                                == 0
                            && q1[0] == 0
                            && q1[2] == 0
                            && ((q0[0] >> 9) & 1) == 0,
                    );
                    out[2] = if b != 0 {
                        join_host::structs::relation_paths((b as usize as *mut u8).cast())?[0]
                    } else {
                        0
                    };
                }
            }
            224 => {
                let nmain = (a as usize).min(SIFT_STAR_MAX_DIMS);
                let nt = (b as usize).min(16);
                let mut after = [0u32; SIFT_STAR_MAX_DIMS];
                let mut pre = [0u32; 16];
                let mut has_post = [false; 16];
                for i in 0..nmain {
                    after[i] = in_u64[i] as u32;
                }
                for t in 0..nt {
                    pre[t] = in_u64[nmain + t] as u32;
                    has_post[t] = (in_u64[nmain + t] >> 32) != 0;
                }
                let mut order = [0i32; SIFT_STAR_MAX_DIMS];
                let mut pos = [0i32; SIFT_STAR_MAX_DIMS];
                let mut stages = [0i32; 16];
                let min_stage_opt = td_schedule_dims(
                    nmain,
                    &after[..nmain],
                    &pre[..nt],
                    &has_post[..nt],
                    &mut order[..nmain],
                    &mut pos[..nmain],
                    &mut stages[..nt],
                );
                let ok = min_stage_opt.is_some();
                let min_stage = min_stage_opt.unwrap_or(nmain as i32);
                out[0] = u64::from(ok);
                out[1] = min_stage as u64;
                let ob = SIFT_STAR_MAX_DIMS * 4;
                for (i, &v) in order.iter().enumerate() {
                    if (i + 1) * 4 <= io_u8.len() {
                        io_u8[i * 4..(i + 1) * 4].copy_from_slice(&v.to_ne_bytes());
                    }
                }
                for (i, &v) in stages.iter().enumerate() {
                    let off = ob + i * 4;
                    if off + 4 <= io_u8.len() {
                        io_u8[off..off + 4].copy_from_slice(&v.to_ne_bytes());
                    }
                }
            }
            225 => {
                let sh = &mut *p_u64::<CSiftAggJoinShape>(a);
                if c == 0 {
                    sh.td_empty_none = in_u64[0] as u32;
                    sh.td_empty_any_row = in_u64[1] as u32;
                } else if c == 1 {
                    sh.td_split = false;
                    sh.td_bad = false;
                    sh.td_after = in_u64[0] as i32;
                    sh.td_empty_none = 0;
                    sh.td_empty_any_row = 0;
                } else if c == 2 {
                    sh.td_bad = true;
                } else {
                    let n = in_i32.len().min(SIFT_STAR_MAX_DIMS);
                    let orig = sh.dim;
                    for p in 0..n {
                        sh.dim[p] = orig[in_i32[p] as usize];
                    }
                    sh.td_after = in_u64[0] as i32;
                    sh.td_empty_none = in_u64[1] as u32;
                    sh.td_empty_any_row = in_u64[2] as u32;
                    sh.td_split = true;
                }
            }
            226 => {
                let x_ptr =
                    join_host::structs::tail::aggregate_plan((a as usize as *mut u8).cast())?[3]
                        as usize as *mut u8;
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                if c == 0 {
                    out[0] = u64::from(sh.td_empty_none);
                    out[1] = u64::from(sh.td_empty_any_row);
                } else if !x_ptr.is_null() {
                    let x = &mut *x_ptr.cast::<CSiftAggExt>();
                    x.quals_first = false;
                    x.empty_reads = in_u64[0] as u32;
                    x.dim_empty_none = in_u64[1] as u32;
                    x.dim_null_skips_fact = in_u64[2] as u32;
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
