use super::*;
use crate::plan::host::scope::summary;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, exec, nodes};
use core::ffi::c_void;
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
                0 => out[0] = scope_pg::relation_paths(a as usize as *mut sift_abi::PgNode)?.1,
                1 => {
                    let p2 = nodes::path_startup_cost_fields(a)?;
                    out[0] = u64::from((p2.3 & 4) != 0);
                    out[1] = p2.0;
                    out[2] = p2.1;
                    out[3] = p2.2;
                }
                2 => {
                    let pl = list_delete_ptr(
                        scope_pg::relation_paths(a as usize as *mut sift_abi::PgNode)?.1 as usize
                            as *mut sift_abi::PgNode,
                        b as usize as *mut sift_abi::PgNode,
                    )?;
                    let _ = cat::set_reloptinfo_pathlist(a as usize as *mut sift_abi::PgNode, pl)?;
                }
                3 => {
                    let p2 = nodes::path_startup_cost_fields(a)?;
                    let p3 = nodes::path_pathtarget_fields(a)?;
                    let rt = scope_pg::relation_paths(b as usize as *mut sift_abi::PgNode)?.0
                        as usize as *mut sift_abi::PgNode;
                    let has_custom =
                        summary::join_has_custom_path(a as usize as *mut sift_abi::PgNode)? != 0;
                    out[0] = u64::from((p2.3 & 2) != 0)
                        | (u64::from(p3.0 == rt) << 1)
                        | (u64::from((p2.3 & 4) == 0) << 2)
                        | (u64::from(has_custom) << 3);
                    out[1] = p2.1;
                }
                4 => {
                    let spk = nodes::path_pathtarget_fields(a)?.1;
                    let cpk = nodes::path_pathtarget_fields(b)?.1;
                    let mut ok = spk.is_null() || nodes::pathkeys_contained(spk, cpk)? != 0;
                    if !ok {
                        let pk0_ec = nodes::descending(list_nth(spk as usize as u64, 0)?)?.0;
                        let mems = scope_pg::equivalence(pk0_ec, 1)?[1];
                        let cpar = nodes::path_pathtarget_fields(b)?.2;
                        let cexprs = nodes::pathtarget_exprs(scope_pg::relation_paths(cpar)?.0)?;
                        for item in crate::plan::scope::pg_leaf::list_ptrs(mems) {
                            let em_ex = scope_pg::equivalence(item, 2)?[0];
                            if list_member(cexprs, em_ex)? {
                                ok = true;
                                break;
                            }
                        }
                    }
                    out[0] = u64::from(ok);
                }
                5 => {
                    let cpaths =
                        nodes::custompath_custom_paths_fields(a as usize as *mut sift_abi::PgNode)?
                            .0;
                    let fb = if cpaths != 0 { list_nth(cpaths, 0)? } else { 0 };
                    out[0] = fb;
                    out[1] = if fb != 0 {
                        nodes::path_startup_cost_fields(fb)?.1
                    } else {
                        0.0f64.to_bits()
                    };
                }
                _ => {}
            },
            106 => out[0] = (cat::copy_path(a as usize as *mut sift_abi::PgNode)?) as usize as u64,
            107 => {
                let cpriv =
                    nodes::custompath_custom_paths_fields(a as usize as *mut sift_abi::PgNode)?.1;
                if cpriv != 0 {
                    let scopes = list_nth(cpriv, 0)?;
                    if scopes != 0 {
                        let sp_ptr = summary::scope_spec_unpack(
                            list_nth(scopes, 0)? as usize as *mut sift_abi::PgNode
                        )?;
                        let sp = &*sp_ptr.cast::<CScopeSpec>();
                        if !sp.scan {
                            out[0] = 1;
                            if c != 0 {
                                let keys_bound = sp.key_given || sp.key_rel;
                                let sexprs = list_nth(cpriv, 3)? as usize as *mut sift_abi::PgNode;
                                let has_p = nodes::has_param(sexprs.cast())? != 0;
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
                        summary::normal_cost(a as usize as *mut sift_abi::PgNode)?
                    } else {
                        (-1.0f64).to_bits()
                    };
                }
                2 => DETACHED_SKIP_PREAGG_OUT.with(|cell| cell.set(a)),
                3 => {
                    out[0] = summary::scope_out_float_sum_has_nan(
                        a as usize as *mut sift_abi::PgNode,
                        b as usize as *mut sift_abi::PgNode,
                    )?
                }
                _ => {}
            },
            109 => {
                let cp = in_u64[0] as usize as *mut sift_abi::PgNode;
                let mut alt = in_u64[1];
                if alt != 0 {
                    let cpk = nodes::path_pathtarget_fields((cp) as usize as u64)?.1;
                    let apk = nodes::path_pathtarget_fields(alt)?.1;
                    if !cpk.is_null() && nodes::pathkeys_contained(cpk, apk)? == 0 {
                        alt = cat::sort_path(
                            a as usize as *mut sift_abi::PgNode,
                            b as usize as *mut sift_abi::PgNode,
                            alt,
                            cpk,
                        )? as usize as u64;
                    }
                    let cp4 = nodes::custompath_custom_paths_fields(cp)?;
                    linitial_set(cp4.0, alt)?;
                    let cp2 = nodes::path_startup_cost_fields((cp) as usize as u64)?;
                    let a2 = nodes::path_startup_cost_fields(alt)?;
                    let psafe = ((cp2.3 & 1) != 0) && ((a2.3 & 1) != 0) && ((a2.3 & 2) != 0);
                    let _ = cat::set_path_startup_cost_fields(cp, cp2.0, cp2.1, u64::from(psafe))?;
                    let scopes = list_nth(cp4.1, 0)?;
                    let mut ns = 0u64;
                    for item in crate::plan::scope::pg_leaf::list_ptrs(scopes) {
                        let sp_ptr =
                            summary::scope_spec_unpack(item as usize as *mut sift_abi::PgNode)?;
                        (*sp_ptr.cast::<CScopeSpec>()).fallback_final = true;
                        ns = lappend(ns, summary::scope_spec_pack(sp_ptr)? as usize as u64)?;
                    }
                    linitial_set(cp4.1, ns)?;
                }
                let _ = cat::add_path(b as usize as *mut sift_abi::PgNode, cp)?;
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn scan_price(
    p: *mut CScopePlan,
    kept: f64,
    input_rel: *mut sift_abi::PgNode,
    groups: f64,
    first: bool,
    fallback: u64,
) -> Result<(f64, f64, u64), SiftError> {
    let pl = unsafe { &*p };
    let rel = if pl.leaf.is_null() { pl.fact } else { pl.leaf };
    let ix = pl.leaf_index;
    let in_ch = scope_pg::relation_shape(input_rel)?.3;
    let in_rows = f64::from_bits(scope_pg::relation_size(input_rel)?[0]);
    let p1 = cat::tail::group_plan_cost(
        p.cast(),
        groups.to_bits(),
        in_rows.to_bits(),
        u64::from(first),
    )?;
    let base_open = f64::from_bits(p1.0);
    let base_scan = f64::from_bits(p1.1);
    let fold_cost = f64::from_bits(p1.2);
    let parts = f64::from_bits(p1.3);
    let opened = if ix.is_null() {
        0.0
    } else {
        (if pl.spec.by_key { parts } else { parts * kept }).max(1.0)
    };
    let ix_pages = if !ix.is_null() {
        nodes::indexoptinfo_indexoid_fields(ix.cast())?.2 >> 40
    } else {
        0
    };
    let p2 = cat::tail::plan_scan_cost(p.cast(), opened.to_bits(), ix_pages)?;
    let parts_open_cost = f64::from_bits(p2.0);
    let cold_share = if !ix.is_null() {
        f64::from_bits(p2.1)
    } else {
        0.0
    };
    let psafe = (p2.2 & 1) != 0;
    let pw = (p2.2 >> 1) as u32 as i32;
    let fid = scope_pg::relation_base(pl.fact.cast())?.0;
    let join_c = f64::from_bits(summary::scope_join_cost(
        in_ch as usize as *mut sift_abi::PgNode,
        fid,
    )?) + f64::from_bits(nodes::path_startup_cost_fields(fallback)?.1)
        - f64::from_bits(nodes::path_startup_cost_fields(in_ch)?.1);
    let cached = !pl.summary_index.is_null()
        && !ix.is_null()
        && !pl.ops.is_null()
        && exec::host_operation(
            exec::HostOperation::Scope,
            pl.ops.cast_mut().cast(),
            11,
            [nodes::indexoptinfo_indexoid_fields(ix.cast())?.0],
        )?[0]
            != 0;
    let key_array_exec_param = pl.spec.key_array
        && tag((pl.key_expr) as usize as u64)? == 9
        && nodes::param_paramkind_fields(pl.key_expr.cast())? == 1;
    let key_array_len = if pl.spec.by_key {
        summary::const_array_len(pl.key_expr.cast())? as u32
    } else {
        0
    };
    let (cpu_op, cpu_tup, _, _, rand_pg, _) = cost_snapshot()?;
    let rel_rows = f64::from_bits(scope_pg::relation_size(rel.cast())?[0]);
    let r = scan_price_compute(ScanPriceIn {
        has_index: !ix.is_null(),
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
    let is_nest = (nodes::path_startup_cost_fields(in_ch)?.3 & 8) != 0;
    let pairs_est = if is_nest {
        f64::from_bits(scope_pg::relation_size(pl.pairs.cast())?[0])
            .max(1.0)
            .round()
    } else {
        0.0
    };
    let mk_fstr = |v: f64| -> Result<u64, SiftError> {
        let cs = cstr_to_pg(&format!("{v:.17}"))?;
        Ok(cat::make_string(cs.cast())?)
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
    prices = lappend(prices, cat::make_integer(u64::from(psafe))?)?;
    prices = lappend(prices, cat::make_integer(pw as i64 as u64)?)?;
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
        let sx = (summary::scope_spec_pack((&raw const x).cast_mut().cast())? as usize as u64)
            as usize as *mut sift_abi::PgNode;
        let sy = (summary::scope_spec_pack((&raw const y).cast_mut().cast())? as usize as u64)
            as usize as *mut sift_abi::PgNode;
        if !expr_eq(sx, sy)?
            || pa.once != pb.once
            || !bms_equal((pa.f8_aggs) as usize as u64, (pb.f8_aggs).cast())?
            || !expr_eq(
                scope_exprs(pa)? as usize as *mut sift_abi::PgNode,
                scope_exprs(pb)? as usize as *mut sift_abi::PgNode,
            )?
        {
            return Ok(false);
        }
        if !x.scan {
            return expr_eq(pa.scan_tlist.cast(), pb.scan_tlist.cast());
        }
        let mut sa: Box<MaybeUninit<CSiftAggSpec>> = Box::new(MaybeUninit::uninit());
        let mut sb: Box<MaybeUninit<CSiftAggSpec>> = Box::new(MaybeUninit::uninit());
        ptr::copy_nonoverlapping(&pa.scan_top, sa.as_mut_ptr(), 1);
        ptr::copy_nonoverlapping(&pb.scan_top, sb.as_mut_ptr(), 1);
        let _ = exec::clear_spec_relation(sa.as_mut_ptr().cast())?;
        let _ = exec::clear_spec_relation(sb.as_mut_ptr().cast())?;
        Ok(expr_eq(pa.fact_tlist.cast(), pb.fact_tlist.cast())?
            && expr_eq(
                (summary::spec_pack(sa.as_ptr().cast_mut().cast())? as usize as u64) as usize
                    as *mut sift_abi::PgNode,
                (summary::spec_pack(sb.as_ptr().cast_mut().cast())? as usize as u64) as usize
                    as *mut sift_abi::PgNode,
            )?)
    }
}
pub fn compile_scan_fact(
    p: *mut CScopePlan,
    extra: *mut sift_abi::PgGroupPathExtra,
    out_rel: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let fbr = scope_pg::relation_base(pl.fact.cast())?.1;
    if nodes::rinfos_may_raise(fbr)? != 0 {
        return Ok(false);
    }
    let root = pl.root.cast::<c_void>();
    let parse = scope_pg::planner_query(root.cast())?.0;
    let saved_tlist = scope_pg::query_shape(parse)?[3];
    let saved_target = scope_pg::relation_paths(out_rel)?.0 as usize as *mut sift_abi::PgNode;
    let saved_upper = scope_pg::upper_targets(root.cast())?.0;
    let saved_having = nodes::grouppathextradata_havingqual(extra.cast())?;
    let masked = pl.spec.by_key && !pl.scan_key_var.is_null();
    if masked {
        let kv0 = scope_pg::variable((pl.scan_key_var) as usize as u64, 0)?;
        let kv1 = scope_pg::variable((pl.scan_key_var) as usize as u64, 1)?;
        let tlen = nodes::type_len(kv1[0])?;
        let dummy = cat::make_const(kv1[0], kv1[2], tlen, 0, 1, kv1[1])?;
        let mut_mask = |node: u64| -> Result<u64, SiftError> {
            Ok(cat::cat_ap_var_mut_cb(
                node,
                2,
                kv0[0],
                kv0[1],
                dummy,
                0,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                0,
            )?
            .0)
        };
        let _ = cat::tail::planner_parse(root.cast(), mut_mask(saved_tlist)?)?;
        let mt = cat::copy_target(saved_target)?;
        let mt_exprs = mut_mask(nodes::pathtarget_exprs(saved_target as usize as u64)?)?;
        let _ = cat::tail::set_pathtarget_exprs(mt, mt_exprs)?;
        let _ = cat::tail::set_reloptinfo_reltarget(out_rel, mt)?;
        if !saved_upper.is_null() {
            let um = cat::copy_target(saved_upper)?;
            let um_exprs = mut_mask(nodes::pathtarget_exprs(saved_upper as usize as u64)?)?;
            let _ = cat::tail::set_pathtarget_exprs(um, um_exprs)?;
            let _ = cat::tail::set_plannerinfo_upper_targets_upperrel_group_agg(root.cast(), um)?;
        }
        let _ =
            cat::tail::set_grouppathextradata_havingqual(extra.cast(), mut_mask(saved_having)?)?;
    }
    let ok = cat::tail::compile_scan_fact(p.cast(), extra.cast(), out_rel)? != 0;
    if masked {
        let _ = cat::tail::planner_parse(root.cast(), saved_tlist)?;
        let _ = cat::tail::set_reloptinfo_reltarget(out_rel, saved_target)?;
        let _ =
            cat::tail::set_plannerinfo_upper_targets_upperrel_group_agg(root.cast(), saved_upper)?;
        let _ = cat::tail::set_grouppathextradata_havingqual(extra.cast(), saved_having)?;
    }
    if !ok {
        return Ok(false);
    }
    if masked {
        let _ = cat::tail::target_list_add(
            (&raw mut pl.fact_tlist).cast(),
            copy_obj((pl.scan_key_var) as usize as u64)?,
        )?;
    }
    Ok(true)
}
pub fn scope_exprs(p: &CScopePlan) -> Result<u64, SiftError> {
    let mut l = if !p.key_expr.is_null() {
        list_make1((p.key_expr) as usize as u64)?
    } else {
        0
    };
    l = list_concat(l, (p.lo_exprs) as usize as u64)?;
    l = list_concat(l, (p.hi_exprs) as usize as u64)?;
    l = list_concat(l, (p.dim_set_exprs) as usize as u64)?;
    if !p.spec.topk && !p.spec.scan {
        l = list_concat(l, (p.dim_null_exprs) as usize as u64)?;
        l = list_concat(l, (p.dim_flt_null_exprs) as usize as u64)?;
        l = list_concat(l, (p.lookup_null_exprs) as usize as u64)?;
    }
    if p.spec.topk {
        let q3 = scope_pg::query_limits(scope_pg::planner_query(p.root.cast())?.0)?;
        if p.spec.limit == 0 {
            l = lappend(l, q3.0)?;
        }
        if p.spec.offset < 0 {
            l = lappend(l, q3.1)?;
        }
    }
    if p.spec.has_member_cover && !p.member_cover_expr.is_null() {
        l = lappend(l, (p.member_cover_expr) as usize as u64)?;
    }
    if p.spec.scan {
        let mut lp: *mut sift_abi::PgNode = u2p(l);
        let _ = cat::tail::collect_spec_params(
            (&raw const p.scan_spec).cast_mut().cast(),
            (&raw mut lp).cast(),
        )?;
        l = (lp) as usize as u64;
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
        for df in sift_pg_base::guard::opt_slice(s.dim_filters, s.ndim_filters.max(0) as usize) {
            if df.op == 7 {
                n_sets += 1;
            }
        }
        let (mut n_dn, mut n_dfn, mut n_lkn) = (0i32, 0i32, 0i32);
        if !s.topk && !s.scan {
            let dim_joins =
                sift_pg_base::guard::opt_slice(s.dim_joins, s.ndim_joins.max(0) as usize);
            let lookups = sift_pg_base::guard::opt_slice(s.lookups, s.nlookups.max(0) as usize);
            for dg in sift_pg_base::guard::opt_slice(s.dim_groups, s.ngroup_dims.max(0) as usize) {
                if dg.join >= 0 && dim_joins.get(dg.join as usize).is_some_and(|dj| dj.left) {
                    n_dn += 1;
                }
            }
            for i in 0..list_len((s.join_filter_refs) as usize as u64)? {
                let dj_idx =
                    list_nth_int(list_nth((s.join_filter_refs) as usize as u64, i)?, 0)? as usize;
                if let Some(dj) = dim_joins.get(dj_idx)
                    && dj.left
                    && dj.nfilters > 0
                {
                    n_dfn += 1;
                }
            }
            for lg in
                sift_pg_base::guard::opt_slice(s.lookup_groups, s.nlookup_groups.max(0) as usize)
            {
                if lookups.get(lg.lookup as usize).is_some_and(|lk| lk.left) {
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
        p.summary_index.cast_mut()
    } else {
        p.index.cast()
    };
    let (src_oid, src_hyp, src_pages) = if !src.is_null() {
        let info = nodes::indexoptinfo_indexoid_fields(src.cast())?;
        (info.0, (info.2 & 4) != 0, info.2 >> 40)
    } else {
        (0, false, 0)
    };
    let view_nscope = if !src.is_null() && src != p.summary_index.cast_mut() && !src_hyp {
        let vr = crate::plan::scope::pg::cat_ops::rel_card_view(src_oid, false, 0, false)?;
        if vr[0] != 0 { (vr[1] >> 32) as u32 } else { 0 }
    } else {
        0
    };
    let leaf_pages = if !p.leaf.is_null() {
        scope_pg::relation_size(p.leaf.cast())?[1]
    } else {
        0
    };
    let fact_pages = scope_pg::relation_size(p.fact.cast())?[1];
    let sum_pages = (if !src.is_null() {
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
        let al = summary::const_array_len(p.key_expr.cast())? as u32;
        if al > 0 { f64::from(al) } else { 10.0 }
    } else if view_nscope > 0 {
        f64::from(view_nscope)
    } else if !p.pairs.is_null() {
        f64::from_bits(scope_pg::relation_size(p.pairs.cast())?[0]).max(1.0)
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
            let fid = scope_pg::relation_base(p.fact.cast())?.0 as u32;
            let f_oid = scope_pg::range_relation(rte_fetch(p.root.cast(), fid)?)?.0;
            let mty = cat::tail::attribute_type(f_oid, matt as u64)?[0];
            let mv = cat::make_var(u64::from(fid), mty, u64::MAX, 0, matt as u64)?;
            let frows = scope_pg::relation_size(p.fact.cast())?[0];
            member_ndv = f64::from_bits(cat::tail::estimate_groups(
                p.root.cast(),
                list_make1((mv) as usize as u64)?,
                frows,
            )?)
            .max(1.0)
            .round();
        }
    }
    let cold_pgs = if !src.is_null() {
        src_pages
    } else if !p.leaf.is_null() {
        leaf_pages
    } else {
        fact_pages
    };
    let cold = f64::from_bits(
        cat::tail::plan_scan_cost(core::ptr::from_ref(p).cast_mut().cast(), 0, cold_pgs)?.1,
    );
    let parts = if p.spec.excl_col != 0 && !p.spec.topk && !src.is_null() {
        f64::from_bits(cat::tail::index_part_count(src.cast())?)
    } else {
        0.0
    };
    // Only member COUNT(DISTINCT) (not fact-PK count folded to COUNT(*) or dim distinct)
    // triggers `range_fill_dsets`, and only for windows with partial calendar-month bounds.
    let has_member_distinct =
        unsafe { sift_pg_base::guard::opt_slice(p.spec.agg, p.spec.naggs.max(0) as usize) }
            .iter()
            .any(|a| a.kind == sift_abi::agg::SAGG_COUNT_DISTINCT && a.fclause != 1024);
    let dist_day_periods = if has_member_distinct && p.spec.ranged {
        unsafe { crate::plan::scope::window::sift_agg_scope_partial_month_periods(p) }
    } else {
        0
    };
    let want_dist_days = dist_day_periods > 0;
    let dist_day_members = if want_dist_days {
        if !p.pairs.is_null() {
            f64::from_bits(scope_pg::relation_size(p.pairs.cast())?[0]).max(1.0) / nkeys.max(1.0)
        } else {
            member_ndv
        }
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
        want_dist_days,
        dist_day_members,
        dist_day_periods,
    }))
}
