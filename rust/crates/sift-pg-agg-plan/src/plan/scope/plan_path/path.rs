use super::*;
use crate::plan::scope::pg as scope_pg;
/* ---- Path engine (`agg_plan_scope_path.c`) ---- */
pub fn path_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    _: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            105 => match c {
                0 => out[0] = scope_pg::relation(a, 5)?[1],
                1 => {
                    let p2 = scope_pg::plan_fields(a, 0, 2)?;
                    out[0] = u64::from((p2[3] & 4) != 0);
                    out[1] = p2[0];
                    out[2] = p2[1];
                    out[3] = p2[2];
                }
                2 => {
                    let pl = list_delete_ptr(scope_pg::relation(a, 5)?[1], b)?;
                    let _ = cat(1, a, 26, 1, &[pl])?;
                }
                3 => {
                    let p2 = scope_pg::plan_fields(a, 0, 2)?;
                    let p3 = scope_pg::plan_fields(a, 0, 3)?;
                    let rt = scope_pg::relation(b, 5)?[0];
                    let has_custom = cat(5, a, 11, 3, &[])?[0] != 0;
                    out[0] = u64::from((p2[3] & 2) != 0)
                        | (u64::from(p3[0] == rt) << 1)
                        | (u64::from((p2[3] & 4) == 0) << 2)
                        | (u64::from(has_custom) << 3);
                    out[1] = p2[1];
                }
                4 => {
                    let spk = scope_pg::plan_fields(a, 0, 3)?[1];
                    let cpk = scope_pg::plan_fields(b, 0, 3)?[1];
                    let mut ok = spk == 0 || scope_pg::expression(spk, cpk, 48)?[0] != 0;
                    if !ok {
                        let pk0_ec = scope_pg::node_fields(list_nth(spk, 0)?, 0, 27)?[0];
                        let mems = scope_pg::equivalence(pk0_ec, 1)?[1];
                        let cpar = scope_pg::plan_fields(b, 0, 3)?[2];
                        let cexprs =
                            scope_pg::plan_fields(scope_pg::relation(cpar, 5)?[0], 1, 9)?[0];
                        for i in 0..list_len(mems)? {
                            let em_ex = scope_pg::equivalence(list_nth(mems, i)?, 2)?[0];
                            if list_member(cexprs, em_ex)? {
                                ok = true;
                                break;
                            }
                        }
                    }
                    out[0] = u64::from(ok);
                }
                5 => {
                    let cpaths = scope_pg::plan_fields(a, 0, 4)?[0];
                    let fb = if cpaths != 0 { list_nth(cpaths, 0)? } else { 0 };
                    out[0] = fb;
                    out[1] = if fb != 0 {
                        scope_pg::plan_fields(fb, 0, 2)?[1]
                    } else {
                        0.0f64.to_bits()
                    };
                }
                _ => {}
            },
            106 => out[0] = cat(1, a, 8, 1, &[])?[0],
            107 => {
                let cpriv = scope_pg::plan_fields(a, 0, 4)?[1];
                if cpriv != 0 {
                    let scopes = list_nth(cpriv, 0)?;
                    if scopes != 0 {
                        let sp_ptr = cat(5, list_nth(scopes, 0)?, 8, 3, &[])?[0];
                        let sp = &*u2p::<CScopeSpec>(sp_ptr);
                        if !sp.scan {
                            out[0] = 1;
                            if c != 0 {
                                let keys_bound = sp.key_given || sp.key_rel;
                                let sexprs = list_nth(cpriv, 3)?;
                                let has_p = scope_pg::expression(sexprs, 0, 17)?[0] != 0;
                                out[1] = u64::from(!sp.has_member_subset && keys_bound && !has_p);
                            }
                        }
                    }
                }
            }
            108 => match c {
                0 | 1 => {
                    let cur = DETACHED_SKIP_PREAGG_OUT.with(Cell::get);
                    out[0] = if c == 0 { u64::from(a == cur) } else { cur };
                    out[1] = if a != 0 {
                        cat(5, a, 12, 3, &[])?[0]
                    } else {
                        (-1.0f64).to_bits()
                    };
                }
                2 => DETACHED_SKIP_PREAGG_OUT.with(|cell| cell.set(a)),
                3 => out[0] = cat(5, a, 4, 3, &[b])?[0],
                _ => {}
            },
            109 => {
                let cp = in_u64[0];
                let mut alt = in_u64[1];
                if alt != 0 {
                    let cpk = scope_pg::plan_fields(cp, 0, 3)?[1];
                    let apk = scope_pg::plan_fields(alt, 0, 3)?[1];
                    if cpk != 0 && scope_pg::expression(cpk, apk, 48)?[0] == 0 {
                        alt = cat(1, a, 5, 1, &[b, alt, cpk])?[0];
                    }
                    let cp4 = scope_pg::plan_fields(cp, 0, 4)?;
                    linitial_set(cp4[0], alt)?;
                    let cp2 = scope_pg::plan_fields(cp, 0, 2)?;
                    let a2 = scope_pg::plan_fields(alt, 0, 2)?;
                    let psafe = ((cp2[3] & 1) != 0) && ((a2[3] & 1) != 0) && ((a2[3] & 2) != 0);
                    let _ = cat(1, cp, 24, 1, &[cp2[0], cp2[1], u64::from(psafe)])?;
                    let scopes = list_nth(cp4[1], 0)?;
                    let mut ns = 0u64;
                    for i in 0..list_len(scopes)? {
                        let sp_ptr = cat(5, list_nth(scopes, i)?, 8, 3, &[])?[0];
                        (*u2p::<CScopeSpec>(sp_ptr)).fallback_final = true;
                        ns = lappend(ns, cat(5, sp_ptr, 7, 3, &[])?[0])?;
                    }
                    linitial_set(cp4[1], ns)?;
                }
                let _ = cat(1, b, 22, 1, &[cp])?;
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn scan_price(
    p: *mut CScopePlan,
    kept: f64,
    input_rel: u64,
    groups: f64,
    first: bool,
    fallback: u64,
) -> Result<(f64, f64, u64), SiftError> {
    let pl = unsafe { &*p };
    let rel = if pl.leaf.is_null() {
        p2u(pl.fact)
    } else {
        p2u(pl.leaf)
    };
    let ix = p2u(pl.leaf_index);
    let in_ch = scope_pg::relation(input_rel, 3)?[3];
    let in_rows = f64::from_bits(scope_pg::relation(input_rel, 4)?[0]);
    let p1 = cat(
        5,
        p2u(p),
        1,
        5,
        &[groups.to_bits(), in_rows.to_bits(), u64::from(first)],
    )?;
    let base_open = f64::from_bits(p1[0]);
    let base_scan = f64::from_bits(p1[1]);
    let fold_cost = f64::from_bits(p1[2]);
    let parts = f64::from_bits(p1[3]);
    let opened = if ix == 0 {
        0.0
    } else {
        (if pl.spec.by_key { parts } else { parts * kept }).max(1.0)
    };
    let ix_pages = if ix != 0 {
        scope_pg::plan_fields(ix, 0, 0)?[2] >> 40
    } else {
        0
    };
    let p2 = cat(5, p2u(p), 2, 5, &[opened.to_bits(), ix_pages])?;
    let parts_open_cost = f64::from_bits(p2[0]);
    let cold_share = if ix != 0 { f64::from_bits(p2[1]) } else { 0.0 };
    let psafe = (p2[2] & 1) != 0;
    let pw = (p2[2] >> 1) as u32 as i32;
    let fid = scope_pg::relation(p2u(pl.fact), 0)?[0];
    let join_c = f64::from_bits(cat(5, in_ch, 13, 3, &[fid])?[0])
        + f64::from_bits(scope_pg::plan_fields(fallback, 0, 2)?[1])
        - f64::from_bits(scope_pg::plan_fields(in_ch, 0, 2)?[1]);
    let cached = !pl.summary_index.is_null()
        && ix != 0
        && !pl.ops.is_null()
        && exec(
            5,
            p2u(pl.ops),
            11,
            1,
            &[scope_pg::plan_fields(ix, 0, 0)?[0]],
        )?[0]
            != 0;
    let key_array_exec_param = pl.spec.key_array
        && tag(p2u(pl.key_expr))? == 9
        && scope_pg::node_fields(p2u(pl.key_expr), 0, 20)?[0] == 1;
    let key_array_len = if pl.spec.by_key {
        cat(5, p2u(pl.key_expr), 6, 3, &[])?[0] as u32
    } else {
        0
    };
    let (cpu_op, cpu_tup, _, _, rand_pg, _) = cost_snapshot()?;
    let rel_rows = f64::from_bits(scope_pg::relation(rel, 4)?[0]);
    let r = scan_price_compute(ScanPriceIn {
        has_index: ix != 0,
        has_leaf: !pl.leaf.is_null(),
        cached,
        by_key: pl.spec.by_key,
        key_array_exec_param,
        first,
        kept,
        parts,
        parts_open_cost,
        cold_share,
        rel_rows,
        base_open,
        base_scan,
        groups,
        fold_cost,
        key_array_len,
        cpu_operator_cost: cpu_op,
        cpu_tuple_cost: cpu_tup,
        random_page_cost: rand_pg,
    });
    let is_nest = (scope_pg::plan_fields(in_ch, 0, 2)?[3] & 8) != 0;
    let pairs_est = if is_nest {
        f64::from_bits(scope_pg::relation(p2u(pl.pairs), 4)?[0])
            .max(1.0)
            .round()
    } else {
        0.0
    };
    let mk_fstr = |v: f64| -> Result<u64, SiftError> {
        let cs = cstr_to_pg(&format!("{v:.17}"))?;
        Ok(cat(1, p2u(cs), 3, 0, &[])?[0])
    };
    let mut prices = list_make1(mk_fstr(r.unit_open)?)?;
    for v in [
        r.scan,
        r.out_cost,
        pairs_est,
        join_c,
        parts,
        r.unit_part_cost,
    ] {
        prices = lappend(prices, mk_fstr(v)?)?;
    }
    prices = lappend(prices, cat(1, u64::from(psafe), 4, 0, &[])?[0])?;
    prices = lappend(prices, cat(1, pw as i64 as u64, 4, 0, &[])?[0])?;
    Ok((r.startup_cost, r.total_cost, prices))
}
pub fn scope_alike(a: *const CScopePlan, b: *const CScopePlan) -> Result<bool, SiftError> {
    unsafe {
        let (pa, pb) = (&*a, &*b);
        let (mut x, mut y) = (pa.spec, pb.spec);
        x.relid = 0;
        y.relid = 0;
        x.summary_oid = 0;
        y.summary_oid = 0;
        x.is_table = false;
        y.is_table = false;
        x.summary_gen = 0;
        y.summary_gen = 0;
        x.ord = 0;
        y.ord = 0;
        x.excl_col = 0;
        y.excl_col = 0;
        x.member_col = 0;
        y.member_col = 0;
        x.bin_band_meas = 0;
        y.bin_band_meas = 0;
        let mut xa: Vec<CSiftAggCall> =
            (crate::guard::opt_slice(pa.spec.agg, pa.spec.naggs.max(0) as usize)).to_vec();
        let mut ya: Vec<CSiftAggCall> =
            (crate::guard::opt_slice(pb.spec.agg, pb.spec.naggs.max(0) as usize)).to_vec();
        for a in &mut xa {
            a.arg.attno = 0;
        }
        for a in &mut ya {
            a.arg.attno = 0;
        }
        x.agg = xa.as_mut_ptr();
        y.agg = ya.as_mut_ptr();
        let sx = cat(5, p2u(&x), 7, 3, &[])?[0];
        let sy = cat(5, p2u(&y), 7, 3, &[])?[0];
        if !expr_eq(sx, sy)?
            || pa.once != pb.once
            || !bms_equal(p2u(pa.f8_aggs), p2u(pb.f8_aggs))?
            || !expr_eq(scope_exprs(pa)?, scope_exprs(pb)?)?
        {
            return Ok(false);
        }
        if !x.scan {
            return expr_eq(p2u(pa.scan_tlist), p2u(pb.scan_tlist));
        }
        let mut sa: Box<MaybeUninit<CSiftAggSpec>> = Box::new(MaybeUninit::uninit());
        let mut sb: Box<MaybeUninit<CSiftAggSpec>> = Box::new(MaybeUninit::uninit());
        ptr::copy_nonoverlapping(&pa.scan_top, sa.as_mut_ptr(), 1);
        ptr::copy_nonoverlapping(&pb.scan_top, sb.as_mut_ptr(), 1);
        let _ = exec(2, p2u(sa.as_mut_ptr()), 9, 1, &[3])?;
        let _ = exec(2, p2u(sb.as_mut_ptr()), 9, 1, &[3])?;
        Ok(expr_eq(p2u(pa.fact_tlist), p2u(pb.fact_tlist))?
            && expr_eq(
                cat(5, p2u(sa.as_ptr()), 13, 4, &[])?[0],
                cat(5, p2u(sb.as_ptr()), 13, 4, &[])?[0],
            )?)
    }
}
pub fn compile_scan_fact(
    p: *mut CScopePlan,
    extra: *mut sift_abi::PgGroupPathExtra,
    out_rel: *mut c_void,
) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let fbr = scope_pg::relation(p2u(pl.fact), 0)?[1];
    if scope_pg::expression(fbr, 0, 45)?[0] != 0 {
        return Ok(false);
    }
    let root = p2u(pl.root);
    let parse = scope_pg::relation(root, 6)?[0];
    let saved_tlist = scope_pg::query_fields(parse, 0)?[3];
    let saved_target = scope_pg::relation(p2u(out_rel), 5)?[0];
    let saved_upper = scope_pg::relation(root, 7)?[0];
    let saved_having = scope_pg::plan_fields(p2u(extra), 2, 9)?[0];
    let masked = pl.spec.by_key && !pl.scan_key_var.is_null();
    if masked {
        let kv0 = scope_pg::variable(p2u(pl.scan_key_var), 0)?;
        let kv1 = scope_pg::variable(p2u(pl.scan_key_var), 1)?;
        let tlen = scope_pg::expression(kv1[0], 0, 62)?[0];
        let dummy = cat(1, kv1[0], 1, 0, &[kv1[2], tlen, 0, 0, 1, kv1[1]])?[0];
        let mut_mask = |node: u64| -> Result<u64, SiftError> {
            Ok(cat(2, node, 2, 0, &[kv0[0], kv0[1], dummy, 0, 0, 0, 0, 9])?[0])
        };
        let _ = cat(5, root, 7, 6, &[0, mut_mask(saved_tlist)?])?;
        let mt = cat(1, saved_target, 2, 1, &[])?[0];
        let mt_exprs = mut_mask(scope_pg::plan_fields(saved_target, 1, 9)?[0])?;
        let _ = cat(5, root, 7, 6, &[5, mt, mt_exprs])?;
        let _ = cat(5, root, 7, 6, &[1, p2u(out_rel), mt])?;
        if saved_upper != 0 {
            let um = cat(1, saved_upper, 2, 1, &[])?[0];
            let um_exprs = mut_mask(scope_pg::plan_fields(saved_upper, 1, 9)?[0])?;
            let _ = cat(5, root, 7, 6, &[5, um, um_exprs])?;
            let _ = cat(5, root, 7, 6, &[2, um])?;
        }
        let _ = cat(5, root, 7, 6, &[3, p2u(extra), mut_mask(saved_having)?])?;
    }
    let ok = cat(5, p2u(p), 0, 5, &[p2u(extra), p2u(out_rel)])?[0] != 0;
    if masked {
        let _ = cat(5, root, 7, 6, &[0, saved_tlist])?;
        let _ = cat(5, root, 7, 6, &[1, p2u(out_rel), saved_target])?;
        let _ = cat(5, root, 7, 6, &[2, saved_upper])?;
        let _ = cat(5, root, 7, 6, &[3, p2u(extra), saved_having])?;
    }
    if !ok {
        return Ok(false);
    }
    if masked {
        let _ = cat(
            5,
            p2u(&mut pl.fact_tlist),
            2,
            4,
            &[copy_obj(p2u(pl.scan_key_var))?],
        )?;
    }
    Ok(true)
}
pub fn scope_exprs(p: &CScopePlan) -> Result<u64, SiftError> {
    let mut l = if !p.key_expr.is_null() {
        list_make1(p2u(p.key_expr))?
    } else {
        0
    };
    l = list_concat(l, p2u(p.lo_exprs))?;
    l = list_concat(l, p2u(p.hi_exprs))?;
    l = list_concat(l, p2u(p.dim_set_exprs))?;
    if !p.spec.topk && !p.spec.scan {
        l = list_concat(l, p2u(p.dim_null_exprs))?;
        l = list_concat(l, p2u(p.dim_flt_null_exprs))?;
        l = list_concat(l, p2u(p.lookup_null_exprs))?;
    }
    if p.spec.topk {
        let q3 = scope_pg::query_fields(scope_pg::relation(p2u(p.root), 6)?[0], 3)?;
        if p.spec.limit == 0 {
            l = lappend(l, q3[0])?;
        }
        if p.spec.offset < 0 {
            l = lappend(l, q3[1])?;
        }
    }
    if p.spec.has_member_cover && !p.member_cover_expr.is_null() {
        l = lappend(l, p2u(p.member_cover_expr))?;
    }
    if p.spec.scan {
        let mut lp: *mut c_void = u2p(l);
        let _ = cat(5, p2u(&p.scan_spec), 4, 5, &[p2u(&mut lp)])?;
        l = p2u(lp);
    }
    Ok(l)
}
pub fn input_layout(
    sp: *const CScopeSpec,
    n_ps: i32,
    n_exprs: i32,
    out: *mut CSiftScopeInputLayout,
) -> Result<(), SiftError> {
    unsafe {
        let (s, mut n_sets) = (&*sp, 0i32);
        for f in 0..s.ndim_filters.max(0) as usize {
            if (*s.dim_filters.add(f)).op == 7 {
                n_sets += 1;
            }
        }
        let (mut n_dn, mut n_dfn, mut n_lkn) = (0i32, 0i32, 0i32);
        if !s.topk && !s.scan {
            for i in 0..s.ngroup_dims.max(0) as usize {
                let j = (*s.dim_groups.add(i)).join;
                if j >= 0 && (*s.dim_joins.add(j as usize)).left {
                    n_dn += 1;
                }
            }
            for i in 0..list_len(p2u(s.join_filter_refs))? {
                let dj_idx = list_nth_int(list_nth(p2u(s.join_filter_refs), i)?, 0)? as usize;
                let dj = &*s.dim_joins.add(dj_idx);
                if dj.left && dj.nfilters > 0 {
                    n_dfn += 1;
                }
            }
            for lg in
                sift_pg_base::guard::opt_slice(s.lookup_groups, s.nlookup_groups.max(0) as usize)
            {
                if (*s.lookups.add(lg.lookup as usize)).left {
                    n_lkn += if lg.has_map_key { s.nmap_active } else { 1 };
                }
            }
        }
        match compute_input_layout(InputLayoutParams {
            nperiods: s.nperiods,
            ndim_joins: s.ndim_joins,
            key_rel: s.key_rel,
            has_member_rel: s.has_member_rel,
            nlookups: s.nlookups,
            key_given: s.key_given,
            nlo: s.nlo,
            nhi: s.nhi,
            n_sets,
            n_dim_nulls: n_dn,
            n_dim_flt_nulls: n_dfn,
            n_lookup_nulls: n_lkn,
            topk: s.topk,
            limit: s.limit,
            offset: s.offset,
            has_member_cover: s.has_member_cover,
            scan: s.scan,
            n_ps,
            n_exprs,
        }) {
            Ok(l) => {
                *out = CSiftScopeInputLayout {
                    ps_dim_joins: [l.ps_dim_joins.0, l.ps_dim_joins.1],
                    ps_key_rel: l.ps_key_rel,
                    ps_member_rel: l.ps_member_rel,
                    ps_lookups: [l.ps_lookups.0, l.ps_lookups.1],
                    expr_key: l.expr_key,
                    expr_lo: [l.expr_lo.0, l.expr_lo.1],
                    expr_hi: [l.expr_hi.0, l.expr_hi.1],
                    expr_dim_sets: [l.expr_dim_sets.0, l.expr_dim_sets.1],
                    expr_dim_nulls: [l.expr_dim_nulls.0, l.expr_dim_nulls.1],
                    expr_dim_flt_nulls: [l.expr_dim_flt_nulls.0, l.expr_dim_flt_nulls.1],
                    expr_lookup_nulls: [l.expr_lookup_nulls.0, l.expr_lookup_nulls.1],
                    expr_limit: l.expr_limit,
                    expr_offset: l.expr_offset,
                    expr_member_cover: l.expr_member_cover,
                    expr_scan_params: [l.expr_scan_params.0, l.expr_scan_params.1],
                    n_exprs: l.n_exprs,
                };
                Ok(())
            }
            Err(InputLayoutError::PsMismatch { actual, expected }) => Err(SiftError::invariant(
                format!("scope custom_ps count {actual} does not match layout {expected}"),
            )),
            Err(InputLayoutError::ScanExprTooSmall { actual, prefix }) => {
                Err(SiftError::invariant(format!(
                    "scope scan custom_exprs count {actual} is smaller than layout prefix {prefix}"
                )))
            }
            Err(InputLayoutError::ExprMismatch { actual, expected }) => Err(SiftError::invariant(
                format!("scope custom_exprs count {actual} does not match layout {expected}"),
            )),
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_input_layout(
    sp: *const CScopeSpec,
    n_ps: c_int,
    n_exprs: c_int,
    out: *mut CSiftScopeInputLayout,
) {
    unsafe { scope_pg_call((), || input_layout(sp, n_ps, n_exprs, out)) }
}
pub fn read_price(p: &CScopePlan) -> Result<(f64, f64), SiftError> {
    let src = if !p.summary_index.is_null() {
        p2u(p.summary_index)
    } else {
        p2u(p.index)
    };
    let (src_oid, src_hyp, src_pages) = if src != 0 {
        let info = scope_pg::plan_fields(src, 0, 0)?;
        (info[0], (info[2] & 4) != 0, info[2] >> 40)
    } else {
        (0, false, 0)
    };
    let view_nscope = if src != 0 && src != p2u(p.summary_index) && !src_hyp {
        let vr = cat(5, src_oid, 0, 2, &[0, 0])?;
        if vr[0] != 0 { (vr[1] >> 32) as u32 } else { 0 }
    } else {
        0
    };
    let leaf_pages = if !p.leaf.is_null() {
        scope_pg::relation(p2u(p.leaf), 4)?[1]
    } else {
        0
    };
    let fact_pages = scope_pg::relation(p2u(p.fact), 4)?[1];
    let sum_pages = (if src != 0 {
        src_pages as f64
    } else if !p.leaf.is_null() {
        leaf_pages as f64
    } else {
        1.0
    })
    .max(1.0);
    let nkeys = if !p.spec.by_key && !p.spec.key_array {
        1.0
    } else if p.spec.key_array {
        let al = cat(5, p2u(p.key_expr), 6, 3, &[])?[0] as u32;
        if al > 0 { f64::from(al) } else { 10.0 }
    } else if view_nscope > 0 {
        f64::from(view_nscope)
    } else if !p.pairs.is_null() {
        f64::from_bits(scope_pg::relation(p2u(p.pairs), 4)?[0]).max(1.0)
    } else {
        1.0
    };
    let (mut published, mut dirty_members, mut dirty_lookup_pages, mut member_ndv) =
        (true, 0i32, 0.0f64, 200.0f64);
    let force = (guc_snapshot()?.0 & 8) != 0;
    let has_ks = !force
        && !p.summary_index.is_null()
        && p.spec.key_given
        && key_state(
            p,
            &mut published,
            &mut dirty_members,
            &mut dirty_lookup_pages,
        )?;
    if has_ks && dirty_members > 0 {
        let matt = if !p.index.is_null() {
            fact_attno(p, p.layout.member_col)?
        } else {
            p.layout.member_col as i16
        };
        if matt > 0 {
            let fid = scope_pg::relation(p2u(p.fact), 0)?[0] as u32;
            let f_oid = scope_pg::range_table(rte_fetch(p2u(p.root), fid)?, 1)?[0];
            let mty = cat(3, f_oid, 2, 1, &[matt as u64])?[0];
            let mv = cat(1, u64::from(fid), 0, 0, &[mty, u64::MAX, 0, 0, matt as u64])?[0];
            let frows = scope_pg::relation(p2u(p.fact), 4)?[0];
            member_ndv = f64::from_bits(cat(5, p2u(p.root), 15, 3, &[list_make1(mv)?, frows])?[0])
                .max(1.0)
                .round();
        }
    }
    let cold_pgs = if src != 0 {
        src_pages
    } else if !p.leaf.is_null() {
        leaf_pages
    } else {
        fact_pages
    };
    let cold = f64::from_bits(cat(5, p2u(p), 2, 5, &[0, cold_pgs])?[1]);
    let parts = if p.spec.excl_col != 0 && !p.spec.topk && src != 0 {
        f64::from_bits(cat(5, src, 5, 5, &[])?[0])
    } else {
        0.0
    };
    let (cpu_op, cpu_tup, _, _, rand_pg, _) = cost_snapshot()?;
    Ok(read_price_compute(ReadPriceIn {
        cold,
        parts,
        sum_pages,
        fact_pages: fact_pages as f64,
        nkeys,
        nperiods: p.spec.nperiods,
        cpu_operator_cost: cpu_op,
        cpu_tuple_cost: cpu_tup,
        random_page_cost: rand_pg,
        has_key_state: has_ks,
        published,
        dirty_members,
        dirty_lookup_pages,
        member_ndv,
        topk: p.spec.topk,
    }))
}
