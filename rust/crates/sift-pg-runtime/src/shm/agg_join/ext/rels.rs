//! Extension callbacks for `agg_plan_join_a.c`: rels (121..125), period (160..169),
//! and test-dim ordering (220..226).

use sift_host::SiftError;
use sift_planner::join::order_plan::td_classify_above_join;
use sift_planner::join::order_plan::td_schedule_dims;
use sift_planner::join::pair_period::plan_bounds_range;

use crate::csys::store::sift_store_ops_any;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggExt;
use sift_pg_agg_plan::plan::abi::join::{
    CSiftAggExistsTestDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS,
};
use sift_pg_agg_plan::plan::join::pg::OID_BOOL;
use sift_pg_agg_plan::plan::join::pg::OID_DATE;
use sift_pg_agg_plan::plan::join::pg::OID_TEXT;
use sift_pg_agg_plan::plan::join::pg::jpg;
use sift_pg_agg_plan::plan::join::pg::jpg_in;
use sift_pg_agg_plan::plan::join::pg::jpg4;
use sift_pg_agg_plan::plan::join::pg::list_append;
use sift_pg_agg_plan::plan::join::pg::list_free;
use sift_pg_agg_plan::plan::join::pg::list_len;
use sift_pg_agg_plan::plan::join::pg::list_make_ptrs;
use sift_pg_agg_plan::plan::join::pg::list_nth;
use sift_pg_agg_plan::plan::join::pg::p_u64;
use sift_pg_agg_plan::plan::join::pg::pc_u64;
use sift_pg_agg_plan::plan::join::pg::pg_copy_object;
use sift_pg_agg_plan::plan::join::pg::pg_equal;
use sift_pg_agg_plan::plan::join::pg::pg_expr_type;
use sift_pg_agg_plan::plan::join::pg::pg_node_tag;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::u64_pm;

use crate::shm::agg_join::JoinExtCtx;
use crate::shm::agg_join::call_join;

use crate::abi::consts::DATEVAL_NOEND;
const BT_EQ: i64 = 3;

pub(crate) fn handle_rels_ext(op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        121 => {
            if c == 0 {
                let r0 = jpg4(58, b, 0, 0, &[])?;
                let relid = (r0[0] >> 32) as u32;
                let rte0 = jpg4(504, a, u64::from(relid), 0, &[0])?;
                let rtekind = (rte0[0] & 0xff) as u32;
                let rte_oid = rte0[1];
                let am = jpg4(127, 0, 0, 0, &[])?[0] as u32;
                let mut owner = rtekind == 0 && jpg(130, rte_oid, 1, 0)? != 0;
                let mut sifted = false;
                let r3 = jpg4(61, b, 0, 0, &[])?;
                let nix = list_len(r3[2])?;
                for i in 0..nix {
                    let ix = list_nth(r3[2], i)?;
                    let source = jpg(130, ix, 0, 1)? != 0;
                    let relam = jpg4(63, ix, 0, 0, &[])?[1] as u32;
                    owner |= source;
                    sifted |= source || relam == am;
                }
                out[0] = u64::from(relid) | (u64::from(owner) << 32) | (u64::from(sifted) << 33);
                out[1] = r3[3];
            } else {
                let child = jpg4(62, b, c as u64, 0, &[])?[0];
                out[0] = child;
                out[1] = if child != 0 {
                    jpg4(58, child, 0, 0, &[])?[0] >> 32
                } else {
                    0
                };
            }
        }
        122 => {
            out[0] = jpg4(127, 0, 0, 0, &[])?[3];
            out[1] = u64::from(sift_store_ops_any());
        }
        123 => {
            let rte0 = jpg4(504, a, c as u64, 0, &[0])?;
            let rtekind = (rte0[0] & 0xff) as u32;
            let rte1 = jpg4(504, a, c as u64, 1, &[0])?;
            if rtekind == 1 {
                out[0] = jpg(12, rte1[0], 0, 2)?;
            } else if rtekind == 5 {
                out[0] = jpg(12, rte1[1], 0, 2)?;
            } else if rtekind == 3 {
                out[0] = jpg(12, rte1[2], 0, 2)?;
            }
        }
        124 => {
            if b == 0 {
                let cp = jpg4(153, a, 0, 0, &[])?;
                let rows_bits = jpg4(67, a, 0, 0, &[])?[0];
                let mut rows = 0.0f64;
                if (cp[0] & 1) != 0 {
                    let priv0 = list_nth(cp[2], 0)?;
                    let spec = jpg(123, priv0, 0, 7)?;
                    rows = if jpg(123, spec, 0, 8)? != 0 {
                        0.0
                    } else {
                        f64::from_bits(rows_bits)
                    };
                    jpg(146, spec, 0, 1)?;
                } else if (cp[0] & 6) != 0 {
                    rows = f64::from_bits(rows_bits);
                }
                out[0] = rows.to_bits();
            } else {
                match b {
                    1 => {
                        let p = jpg4(504, a, 0, 3, &[])?;
                        out = [
                            u64::from(jpg4(58, p[2], 0, 0, &[])?[2] == 0),
                            jpg4(504, a, 0, 4, &[])?[0],
                            jpg4(67, a, 0, 0, &[])?[0],
                            jpg4(68, a, 0, 0, &[])?[1],
                        ];
                    }
                    2 => out[0] = list_len(jpg4(68, a, 0, 0, &[])?[1])? as u64,
                    _ => out[0] = jpg4(67, a, 0, 0, &[])?[0],
                }
            }
        }
        125 => {
            let te = jpg4(40, a, 0, 0, &[])?;
            out[..2].copy_from_slice(&te[..2]);
        }
        _ => {}
    }
    Ok(out)
}

fn mk_cmp(ty: u32, strategy: i32, a: u64, b: u64) -> Result<u64, SiftError> {
    let opf = jpg4(503, u64::from(ty), 0, 1, &[])?[0];
    let opno = jpg_in(
        18,
        opf,
        u64::from(ty),
        0,
        &[u64::from(ty), strategy as i64 as u64],
    )?;
    let ca = pg_copy_object(a)?;
    let cb = pg_copy_object(b)?;
    jpg_in(502, opno, ca, 0, &[u64::from(OID_BOOL), cb, 0, 0, 0])
}

fn mk_range_call(ctor: u32, range: u32, lo: u64, hi: u64, flags: &[u8]) -> Result<u64, SiftError> {
    jpg_in(
        16,
        u64::from(ctor),
        u64::from(range),
        4,
        &[lo, hi, u64_p(flags.as_ptr())],
    )
}

fn mk_date(d: i32) -> Result<u64, SiftError> {
    jpg_in(14, u64::from(OID_DATE), 0, 1, &[4, d as i64 as u64, 0, 1])
}

fn build_bounds_range_ast(
    lo_of: u64,
    hi_of: u64,
    ty: u32,
    range_oid: u32,
    ctor: u32,
    lo_inc: bool,
    hi_inc: bool,
) -> Result<u64, SiftError> {
    let plan = plan_bounds_range(ty, lo_inc, hi_inc);
    let mut upper = pg_copy_object(hi_of)?;
    if plan.int_max_nullif_width != 0 {
        let max_val: i64 = if plan.int_max_nullif_width == 4 {
            i64::from(i32::MAX)
        } else {
            i64::MAX
        };
        let cmax = jpg_in(
            14,
            u64::from(ty),
            0,
            1,
            &[plan.int_max_nullif_width as u64, max_val as u64, 0, 1],
        )?;
        let opf = jpg4(503, u64::from(ty), 0, 1, &[])?[0];
        let opno = jpg_in(18, opf, u64::from(ty), 0, &[u64::from(ty), BT_EQ as u64])?;
        let chi = pg_copy_object(hi_of)?;
        upper = jpg_in(
            502,
            opno,
            chi,
            0,
            &[u64::from(OID_BOOL), cmax, 0, 1, u64::from(ty)],
        )?;
    }
    let mut arms: Vec<u64> = Vec::with_capacity(7);
    let defres = jpg(14, u64::from(range_oid), 0, 0)?;
    arms.push(defres);
    if plan.need_date_lo_arm {
        let c1 = mk_cmp(OID_DATE, plan.cmp_strategy, lo_of, hi_of)?;
        let dlast = mk_date(plan.date_last_finite_day)?;
        let c2 = mk_cmp(OID_DATE, BT_EQ as i32, lo_of, dlast)?;
        let cond = jpg(16, list_make_ptrs(&[c1, c2])?, 0, 0)?;
        let res = if plan.date_lo_unbounded {
            let d1 = mk_date(DATEVAL_NOEND)?;
            let d2 = mk_date(DATEVAL_NOEND)?;
            mk_range_call(ctor, range_oid, d1, d2, b"[]\0")?
        } else {
            jpg(14, u64::from(range_oid), 0, 0)?
        };
        arms.push(cond);
        arms.push(res);
    }
    if plan.need_date_hi_arm {
        let c1 = mk_cmp(OID_DATE, plan.cmp_strategy, lo_of, hi_of)?;
        let dlast = mk_date(plan.date_last_finite_day)?;
        let c2 = mk_cmp(OID_DATE, BT_EQ as i32, hi_of, dlast)?;
        let cond = jpg(16, list_make_ptrs(&[c1, c2])?, 0, 0)?;
        let clo = pg_copy_object(lo_of)?;
        let dend = mk_date(DATEVAL_NOEND)?;
        let res = mk_range_call(ctor, range_oid, clo, dend, &plan.date_hi_flags)?;
        arms.push(cond);
        arms.push(res);
    }
    let cond = mk_cmp(ty, plan.cmp_strategy, lo_of, hi_of)?;
    let clo = pg_copy_object(lo_of)?;
    let res = mk_range_call(ctor, range_oid, clo, upper, &plan.flags)?;
    arms.push(cond);
    arms.push(res);
    let _ = OID_TEXT;
    jpg_in(502, u64::from(range_oid), 0, 1, &arms)
}

pub(crate) fn handle_period_ext(
    ctx: JoinExtCtx,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        match op {
            160 => {
                let d = &mut (&mut *p_u64::<CSiftAggJoinShape>(a)).dim[c as usize];
                let kexpr = in_u64[3];
                d.mode = in_u64[0] as u32;
                d.probe[0] = pc_u64(in_u64[1]);
                d.key[0] = if kexpr != 0 {
                    let kt = pg_expr_type(kexpr)?;
                    pc_u64(jpg_in(
                        501,
                        in_u64[2],
                        0,
                        2,
                        &[u64::from(kt), (-1i32) as u32 as u64, 0, 0],
                    )?)
                } else {
                    pc_u64(in_u64[2])
                };
                d.kexpr[0] = pc_u64(kexpr);
                d.nkeys = 1;
                if b != 0 {
                    d.range = p_u64(b);
                }
            }
            161 => {
                let sh = &mut *p_u64::<CSiftAggJoinShape>(a);
                sh.dim[(c & 0xffff) as usize].bound[((c >> 16) & 1) as usize] = p_u64(b);
            }
            162 => out[0] = jpg(13, a, 0, 1)?,
            163 => out[0] = call_join(11, &[a, b])?,
            164 => {
                if c == 0 {
                    out[0] = jpg(11, a, 0, 6)?;
                } else {
                    let quals = in_u64[0];
                    out[0] = jpg_in(120, a, b, 3, &[quals])?;
                    list_free(quals)?;
                }
            }
            165 => {
                out[0] = build_bounds_range_ast(
                    a,
                    b,
                    in_u64[0] as u32,
                    in_u64[1] as u32,
                    in_u64[2] as u32,
                    (c & 1) != 0,
                    (c & 2) != 0,
                )?;
            }
            166 => {
                let d = &mut (&mut *p_u64::<CSiftAggJoinShape>(a)).dim[c as usize];
                d.nkeys = 0;
                d.mode = b as u32;
                d.range = core::ptr::null_mut();
                d.on = core::ptr::null_mut();
            }
            167 => {
                let d = &mut (&mut *p_u64::<CSiftAggJoinShape>(a)).dim[c as usize];
                d.range = core::ptr::null_mut();
                d.bound[0] = core::ptr::null_mut();
                d.bound[1] = core::ptr::null_mut();
            }
            168 => {
                if let JoinExtCtx::PeriodPlaceRs { fn_ptr } = ctx {
                    out[0] = u64::from(fn_ptr(a, b, in_u64[0])?);
                }
            }
            169 => {
                let sh = &mut *p_u64::<CSiftAggJoinShape>(a);
                let ord = list_make_ptrs(in_u64)?;
                if c < 0 {
                    list_free(u64_pm(sh.resid))?;
                    sh.resid = p_u64(ord);
                } else {
                    let d = &mut sh.dim[c as usize];
                    list_free(u64_pm(d.on))?;
                    d.on = p_u64(ord);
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
    let tag = pg_node_tag(n)?;
    if tag == 34 {
        return Ok(true);
    }
    if tag == 35 {
        let s = jpg4(46, n, 0, 0, &[])?;
        return Ok(s[0] != 0 && setop_is_union_all(s[1])? && setop_is_union_all(s[2])?);
    }
    Ok(false)
}

fn nonjunk_tle_nth(tlist: u64, nth: i32) -> Result<u64, SiftError> {
    let mut k = 0i32;
    let n = list_len(tlist)?;
    for i in 0..n {
        let tle = list_nth(tlist, i)?;
        if jpg4(40, tle, 0, 0, &[])?[2] == 0 {
            k += 1;
            if k == nth {
                return Ok(tle);
            }
        }
    }
    Ok(0)
}

fn pk_lead_matches_expr(pathkeys: u64, expr: u64) -> Result<bool, SiftError> {
    if pathkeys == 0 || expr == 0 {
        return Ok(false);
    }
    let pk = list_nth(pathkeys, 0)?;
    let ec = jpg(22, pk, 0, 2)?;
    if ec == 0 {
        return Ok(true);
    }
    let eci = jpg4(50, ec, 0, 0, &[])?;
    if (eci[0] & 1) != 0 {
        return Ok(true);
    }
    let nm = list_len(eci[1])?;
    for i in 0..nm {
        let em = list_nth(eci[1], i)?;
        if pg_equal(jpg4(51, em, 0, 0, &[])?[0], expr)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn td_upper_useful_paths(root: u64, upper: u64) -> Result<u64, SiftError> {
    let gp = call_join(120, &[root, upper])?;
    let r0 = jpg4(52, root, 0, 0, &[])?;
    let q0 = jpg4(42, r0[0], 0, 0, &[])?;
    let q1 = jpg4(43, r0[0], 0, 0, &[])?;
    let q2 = jpg4(44, r0[0], 0, 0, &[])?;
    let tf = f64::from_bits(jpg4(54, root, 0, 0, &[])?[0]);
    let up_par = jpg4(60, upper, 0, 0, &[])?[1];
    if list_len(gp)? <= 1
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
    let mut pr = r0[1];
    while pr != 0 {
        let pr0 = jpg4(52, pr, 0, 0, &[])?;
        let pq = pr0[0];
        let pq0 = jpg4(42, pq, 0, 0, &[])?;
        let pq1 = jpg4(43, pq, 0, 0, &[])?;
        let pq2 = jpg4(44, pq, 0, 0, &[])?;
        let pq3 = jpg4(45, pq, 0, 0, &[])?;
        let ptf = f64::from_bits(jpg4(54, pr, 0, 0, &[])?[0]);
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
            if !setop_is_union_all(pq2[3])? || (pq0[3] != 0 && pq3[1] != 0) {
                return Ok(gp);
            }
            if pq1[0] != 0 {
                if pr0[1] != 0 {
                    return Ok(gp);
                }
                let sgc = list_nth(pq1[0], 0)?;
                let sgc_ref = jpg4(41, sgc, pq0[2], 0, &[])?[3];
                let mut k = 0i32;
                let ntl = list_len(pq0[2])?;
                for i in 0..ntl {
                    let tle = list_nth(pq0[2], i)?;
                    let ti = jpg4(40, tle, 0, 0, &[])?;
                    if ti[2] == 0 {
                        k += 1;
                    }
                    if ti[3] == sgc_ref {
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
            pr = pr0[1];
            continue;
        }
        if pr0[1] != 0
            || ((pq0[0] >> 8) & 1) != 0
            || pq0[3] == 0
            || list_len(pq3[1])? != 1
            || pg_node_tag(list_nth(pq3[1], 0)?)? != 34
        {
            return Ok(gp);
        }
        if pq1[0] != 0 {
            let sgc = list_nth(pq1[0], 0)?;
            let tle = jpg4(41, sgc, pq0[2], 0, &[])?[1];
            let rti = jpg(19, list_nth(pq3[1], 0)?, 0, 1)? as u32;
            if tle == 0 {
                return Ok(gp);
            }
            let te_expr = jpg4(40, tle, 0, 0, &[])?[0];
            if pg_node_tag(te_expr)? != 1 {
                return Ok(gp);
            }
            let vi = jpg4(31, te_expr, 0, 0, &[])?;
            let varno = vi[0] as u32;
            let varattno = (vi[0] >> 32) as i32;
            if varno != rti || varattno < 1 {
                return Ok(gp);
            }
            want_col = varattno;
        }
        break;
    }
    let ngp = list_len(gp)?;
    let mut cheapest = 0u64;
    for i in 0..ngp {
        let p = list_nth(gp, i)?;
        if cheapest == 0 || (jpg(23, p, cheapest, 0)? as i64) < 0 {
            cheapest = p;
        }
    }
    if cheapest == 0 {
        return Ok(gp);
    }
    let mut ctle_expr = 0u64;
    if want_col > 0 {
        let ctle = nonjunk_tle_nth(q0[2], want_col)?;
        if ctle == 0 {
            return Ok(gp);
        }
        ctle_expr = jpg4(40, ctle, 0, 0, &[])?[0];
    }
    let mut kept = 0u64;
    for i in 0..ngp {
        let p = list_nth(gp, i)?;
        let pk = jpg4(68, p, 0, 0, &[])?[3];
        if (jpg(23, p, cheapest, 0)? as i64) <= 0
            || (want_col > 0 && pk_lead_matches_expr(pk, ctle_expr)?)
        {
            kept = list_append(kept, p)?;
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        match op {
            220 => {
                let td = &mut *p_u64::<CSiftAggExistsTestDim>(a);
                if c == 0 {
                    out[0] = u64_p(td.rte.array);
                    out[1] = u64::from(td.rte.r#fn);
                } else if c == 1 {
                    td.stage = b as i32;
                } else {
                    out[0] = u64_p(td.ri);
                    out[1] = u64_pm(td.resid);
                    out[2] = u64_pm(td.elem_quals);
                }
            }
            221 => {
                let fact = u64_pm((&*pc_u64::<CSiftAggJoinShape>(b)).fact);
                let relid = jpg4(58, fact, 0, 0, &[])?[0] >> 32;
                let want: &[u8] = if c == 1 { b"array\0" } else { b"object\0" };
                out[0] = jpg_in(134, a, fact, 8, &[relid, in_u64[0], u64_p(want.as_ptr())])?;
            }
            222 => {
                let jp = in_u64[0];
                let other = in_u64[1];
                let co = in_u64[2];
                let jk = (c & 0xff) as u8;
                let keeps_td = (c & (1 << 8)) != 0;
                let keeps_other = (c & (1 << 9)) != 0;
                let td_outer = (c & (1 << 10)) != 0;
                let jd: u64 = if in_i32[0] >= 0 {
                    u64_p(&(&*pc_u64::<CSiftAggJoinShape>(b)).dim[in_i32[0] as usize])
                } else {
                    0
                };
                let other_unparam = jpg4(504, other, 0, 3, &[])?[3] == 0;
                let pne = other_unparam && call_join(124, &[a, jp, co])? != 0;
                let (mut hof, mut scov, mut odne, mut mso, mut mhi) =
                    (false, false, false, false, false);
                if jk == 1 {
                    let hp = jpg4(70, jp, 0, 0, &[])?;
                    hof = hp[1] != 0;
                    if td_outer && !keeps_td && !pne && !hof && jd != 0 {
                        scov = call_join(126, &[a, jd, hp[0], 1])? != 0;
                    }
                    if !td_outer && !keeps_td && hof {
                        odne = other_unparam && call_join(121, &[a, co, 1])? != 0;
                    }
                } else if jk == 2 {
                    let mp = jpg4(71, jp, 0, 0, &[])?;
                    mso = mp[1] != 0;
                    mhi = mp[2] != 0 && mp[0] != 0;
                    if !td_outer && !keeps_td && mhi && !pne && jd != 0 {
                        scov = call_join(126, &[a, jd, mp[0], 0])? != 0;
                    }
                }
                let (mode, any_row) = td_classify_above_join(
                    jk,
                    keeps_td,
                    keeps_other,
                    td_outer,
                    pne,
                    hof,
                    jd != 0,
                    scov,
                    odne,
                    mso,
                    mhi,
                );
                out[0] = u64::from(mode as u8);
                out[1] = u64::from(any_row);
            }
            223 => {
                let r0 = jpg4(52, a, 0, 0, &[])?;
                let q0 = jpg4(42, r0[0], 0, 0, &[])?;
                let q1 = jpg4(43, r0[0], 0, 0, &[])?;
                let q2 = jpg4(44, r0[0], 0, 0, &[])?;
                let tf = f64::from_bits(jpg4(54, a, 0, 0, &[])?[0]);
                if c == 0 {
                    let o = in_u64[0];
                    let no_lim = q2[1] == 0 && tf <= 0.0;
                    out[0] = u64::from(no_lim);
                    out[1] = if b != 0 && no_lim {
                        td_upper_useful_paths(a, b)?
                    } else {
                        0
                    };
                    out[2] = if b != 0 && ((jpg4(58, b, 0, 0, &[])?[0] >> 19) & 1) != 0 {
                        jpg4(60, b, 0, 0, &[])?[1]
                    } else {
                        0
                    };
                    out[3] = if o != 0 && ((jpg4(58, o, 0, 0, &[])?[0] >> 19) & 1) != 0 {
                        jpg4(60, o, 0, 0, &[])?[1]
                    } else {
                        0
                    };
                } else {
                    out[0] = u64::from(r0[1] == 0 && q2[1] == 0 && tf <= 0.0);
                    out[1] = u64::from(
                        b != 0
                            && jpg4(60, b, 0, 0, &[])?[1] == 0
                            && q1[0] == 0
                            && q1[2] == 0
                            && ((q0[0] >> 9) & 1) == 0,
                    );
                    out[2] = if b != 0 {
                        jpg4(60, b, 0, 0, &[])?[0]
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
                let x_ptr = jpg4(89, a, 0, 0, &[])?[3];
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                if c == 0 {
                    out[0] = u64::from(sh.td_empty_none);
                    out[1] = u64::from(sh.td_empty_any_row);
                } else if x_ptr != 0 {
                    let x = &mut *p_u64::<CSiftAggExt>(x_ptr);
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
