mod derived;
use self::derived::derived_dimension;
use super::abi::{
    CSiftScopeDerivedDim, CSiftScopeDimExec, CSiftScopeDimExt, CSiftScopeDimGroupExec, CSiftScopeFilterExec,
    CSiftScopeJoinExt, CSiftScopeJoinKeys, DerivedDimCache, SCOPE_FCLAUSE_DIM_EQ_INT, SCOPE_FCLAUSE_DIM_EQ_STR,
    SCOPE_FCLAUSE_DIM_TAG_MASK, SCOPE_FCLAUSE_DIST_NOTNULL, SDFLT_EQ_STR, SIFT_SCOPE_DIM_EXT_MAX_KEYS,
    SIFT_SCOPE_DIM_JOIN_MAX_KEYS, flat_need,
};
use super::time_member::dist_check;
use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::common::{Datum, Oid, ScopeAggAccC, check_interrupts_rs, ci128_to_i128, scope_rec_size};
use crate::f2::scope::exec::dimensions::sift_f2_scope_select_dim;
use crate::f2::scope::store::delta::range::range_cube;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::delta::serve::{key_cube, window_cube};
use crate::host::agg_class_of_oid;
use crate::host::fmix64 as c_fmix64;
use crate::scope::exec::run::core::{dim_sets_prepare, sort_dedup_key_idx};
use crate::scope::exec::run::cube::OwnedCube;
use crate::scope::exec::run::pg::{
    child_next, child_rescan, css_meta, datum_copy, f2s_pg_datum_op, init_and_eval_expr, list_int_pair, list_len,
    list_nth, list_str, pg_alloc, scope_dict_find, scope_dict_text, scube_distinct, scube_flatten_leaves, slot_col,
    type_ops,
};
use crate::scope::exec::views::SpecView;
use crate::scope::leaf::call_host_init;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, ExecCSiftAggCall as CSiftAggCall, SiftScopeCubeAccC};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{
    SAGG_AVG, SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use sift_abi::pg::{BOOLOID, FLOAT4OID, INT8OID, NUMERICOID};
use sift_abi::sorted::sort_dedup;
use sift_f2_agg::scope::exec_ext::month_is_whole;
use sift_f2_agg::scope::merge_lookup::{SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_NULL, SIFT_SDIM_DICT};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{
    SIFT_SCOPE_NO_MONTH, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP, scope_month_end, scope_month_first,
    scope_month_of,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::Node;

pub fn dim_ext_needed(sp: &CScopeSpec) -> bool {
    let spec = SpecView::new(sp);
    if sp.nlookups > 0 {
        return true;
    }
    if !sp.has_dim_usage {
        return false;
    }
    if sp.map_each || sp.ndim_joins > 0 || sp.ngroup_dims > 1 || sp.nkey_rel_groups > 0 {
        return true;
    }
    if spec.dim_groups().iter().any(|g| g.join == -2) {
        return true;
    }
    for a in spec.aggs() {
        if a.kind == SAGG_MIN
            || a.kind == SAGG_MAX
            || (a.fclause & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0
            || (1..=63).contains(&a.fclause)
            || (a.kind != SAGG_COUNT_STAR
                && (a.arg.typid == NUMERICOID || a.restype == NUMERICOID || agg_class_of_oid(a.restype) == SAGG_C_F64))
        {
            return true;
        }
    }
    false
}

unsafe fn prepare_one_dim_join(
    dps: &mut sift_pg_sys::pg::PlanState,
    sp: &CScopeSpec,
    jk: &mut CSiftScopeJoinKeys,
    ext: Option<&mut CSiftScopeDimExt>,
    join_idx: usize,
    retry_active: bool,
) -> Result<i32, SiftError> {
    unsafe {
        let is_ext = ext.is_some();
        let max_keys = if is_ext { SIFT_SCOPE_DIM_EXT_MAX_KEYS } else { SIFT_SCOPE_DIM_JOIN_MAX_KEYS };
        let dj = &SpecView::new(sp).dim_joins()[join_idx];
        let n_flt = if is_ext { dj.nfilters.max(0) as usize } else { 0 };
        let n_out = if is_ext { dj.nout.max(0) as usize } else { 0 };
        let mut out_len = vec![0i16; n_out];
        let mut out_byval = vec![false; n_out];
        if is_ext {
            let natts = crate::scope::exec::run::pg::output_attrs(dps, 1, &mut out_len, &mut out_byval)?;
            if (natts as usize) < 1 + n_out + n_flt {
                return Ok(0);
            }
            if retry_active || sp.nperiods > 0 {
                child_rescan(dps)?;
            }
        }
        let mut keys: Vec<i64> = Vec::new();
        let mut vals: Vec<Datum> = Vec::new();
        let mut nulls: Vec<bool> = Vec::new();
        let mut row_match: Vec<Vec<bool>> = (0..n_flt).map(|_| Vec::new()).collect();
        let active_fks: &[i64] = match ext.as_ref() {
            Some(ex) if retry_active => {
                let je = &opt_slice(ex.joins, sp.ndim_joins.max(0) as usize)[join_idx];
                opt_slice(je.active_fks, je.n_active_fks.max(0) as usize)
            }
            _ => &[],
        };
        while let Some(sl) = {
            check_interrupts_rs()?;
            child_next(dps)?
        } {
            let (d, isnull, typid, _, _) = slot_col(sl, 1)?;
            if isnull {
                continue;
            }
            let mut v = 0i64;
            if !crate::host::sift_col_int_datum(typid, d, &mut v) {
                return Ok(0);
            }
            if is_ext && retry_active && active_fks.binary_search(&v).is_err() {
                continue;
            }
            if keys.len() >= max_keys {
                return Ok(if is_ext && !retry_active { -1 } else { 0 });
            }
            keys.push(v);
            for c in 0..n_out {
                let (od, onull, _, _, _) = slot_col(sl, (2 + c) as i32)?;
                nulls.push(onull);
                vals.push(if onull { 0 } else { datum_copy(od, out_byval[c], out_len[c])?.0 });
            }
            for s in 0..n_flt {
                let (fd, fnull, _, _, _) = slot_col(sl, (2 + n_out + s) as i32)?;
                row_match[s].push(!fnull && fd != 0);
            }
        }
        let n = keys.len();
        let Some(ex) = ext else {
            let u = sort_dedup(&mut keys);
            let out = pg_alloc(u.max(1) * size_of::<i64>(), false)?.cast::<i64>();
            sift_pg_base::guard::write_slice(out, &keys[..u]);
            jk.keys = out;
            jk.nkeys = u as i32;
            return Ok(1);
        };
        let (sorted_keys, ord) = sort_dedup_key_idx(&keys);
        if sorted_keys.len() != n {
            return Ok(0);
        }
        let je = &mut opt_slice_mut(ex.joins, sp.ndim_joins.max(0) as usize)[join_idx];
        if n_out > 0 {
            let cap = (n.max(1) * 2).next_power_of_two().max(16);
            let mask = (cap - 1) as u32;
            je.n_out = n_out as i32;
            je.pk_mask = mask;
            je.pk_keys = pg_alloc(cap * size_of::<i64>(), true)?.cast();
            je.pk_used = pg_alloc(cap, true)?;
            je.pk_vals = pg_alloc(cap * n_out * size_of::<Datum>(), true)?.cast();
            je.pk_nulls = pg_alloc(cap * n_out * size_of::<bool>(), true)?.cast();
            let pk_used = opt_slice_mut(je.pk_used, cap);
            let pk_keys = opt_slice_mut(je.pk_keys, cap);
            let pk_vals = opt_slice_mut(je.pk_vals, cap * n_out);
            let pk_nulls = opt_slice_mut(je.pk_nulls, cap * n_out);
            for (i, &key_i) in keys.iter().enumerate() {
                let mut h = (c_fmix64(key_i as u64) as u32) & mask;
                while pk_used[h as usize] != 0 && pk_keys[h as usize] != key_i {
                    h = (h + 1) & mask;
                }
                let hu = h as usize;
                pk_used[hu] = 1;
                pk_keys[hu] = key_i;
                pk_vals[hu * n_out..(hu + 1) * n_out].copy_from_slice(&vals[i * n_out..(i + 1) * n_out]);
                pk_nulls[hu * n_out..(hu + 1) * n_out].copy_from_slice(&nulls[i * n_out..(i + 1) * n_out]);
            }
        }
        if n_flt > 0 {
            let fkeys = pg_alloc(n_flt * size_of::<*mut i64>(), true)?.cast::<*mut i64>();
            let fn_arr = pg_alloc(n_flt * size_of::<i32>(), true)?.cast::<i32>();
            let fkeys_s = opt_slice_mut(fkeys, n_flt);
            let fn_s = opt_slice_mut(fn_arr, n_flt);
            for s in 0..n_flt {
                let mut fk = Vec::new();
                for (i, &orig) in ord.iter().enumerate() {
                    if row_match[s][orig as usize] {
                        fk.push(sorted_keys[i]);
                    }
                }
                let buf = pg_alloc(fk.len().max(1) * size_of::<i64>(), false)?.cast::<i64>();
                sift_pg_base::guard::write_slice(buf, fk.as_ref());
                fkeys_s[s] = buf;
                fn_s[s] = fk.len() as i32;
            }
            je.filter_keys = fkeys;
            je.filter_nkeys = fn_arr;
        }
        let sk_buf = pg_alloc(n.max(1) * size_of::<i64>(), false)?.cast::<i64>();
        sift_pg_base::guard::write_slice(sk_buf, &sorted_keys[..n]);
        jk.keys = sk_buf;
        jk.nkeys = n as i32;
        Ok(1)
    }
}

pub unsafe fn dim_prepare_common(
    css: &mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    sc: &ScopeHandle,
    dx: &mut CSiftScopeDimExec,
    mut ext: Option<&mut CSiftScopeDimExt>,
    retry_active: bool,
    query_cx: Option<&sift_abi::HostMemCtx>,
    derived_cache: &mut DerivedDimCache,
) -> Result<i32, SiftError> {
    let css_p = ptr::from_mut(css);
    unsafe {
        let cm = css_meta(css);
        let layout = super::abi::scope_input_layout(sp, cm.nps, cm.nexprs);
        let ndj = sp.ndim_joins.max(0) as usize;
        let ndf = sp.ndim_filters.max(0) as usize;
        let ngd = sp.ngroup_dims.max(0) as usize;
        if !retry_active {
            dx.joins = pg_alloc(ndj.max(1) * size_of::<CSiftScopeJoinKeys>(), true)?.cast();
            dx.filters = pg_alloc(ndf.max(1) * size_of::<CSiftScopeFilterExec>(), true)?.cast();
            if let Some(ex) = ext.as_deref_mut() {
                ex.joins = pg_alloc(ndj.max(1) * size_of::<CSiftScopeJoinExt>(), true)?.cast();
                ex.groups = pg_alloc(ngd.max(1) * size_of::<CSiftScopeDimGroupExec>(), true)?.cast();
                ex.use_ext = true;
            }
        }
        let dx_joins = opt_slice_mut(dx.joins, ndj);
        for (k, dps) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(cm.ps_list.cast())
            .skip(layout.ps_dim_joins.0.max(0) as usize)
            .take(ndj)
            .enumerate()
        {
            let rc = prepare_one_dim_join(
                &mut *dps.cast::<sift_pg_sys::pg::PlanState>(),
                sp,
                &mut dx_joins[k],
                ext.as_deref_mut(),
                k,
                retry_active,
            )?;
            if rc <= 0 {
                return Ok(rc);
            }
        }
        let spec = SpecView::new(sp);
        let lists = spec.lists();
        let sp_dim_groups = spec.dim_groups();
        let sp_dim_joins = spec.dim_joins();
        if let Some(ex) = ext.as_deref_mut() {
            let ex_groups = opt_slice_mut(ex.groups, ngd);
            for (g, dg) in ex_groups.iter_mut().zip(sp_dim_groups) {
                let (Some(ops), len, byval) = type_ops(dg.r#type)? else { return Ok(0) };
                g.coll = dg.coll;
                g.typlen = len;
                g.typbyval = byval;
                ops.install(g);
            }
        }
        let dx_filters = opt_slice_mut(dx.filters, ndf);
        for (fe, flt) in dx_filters.iter_mut().zip(spec.dim_filters()) {
            if flt.op == SDFLT_EQ_STR {
                let bytes = list_str(
                    lists.dimensions.ok_or_else(|| SiftError::invariant("missing dimension values"))?,
                    flt.str_idx,
                );
                let code = scope_dict_find(sc.meta(), bytes)?;
                fe.str_code = if code >= 0 { code } else { -1 };
                fe.str_missing = code < 0;
            }
        }
        dim_sets_prepare(css, sp, sc, dx)?;
        if let Some(ex) = ext.as_deref_mut() {
            let mut expr_at = layout.expr_dim_nulls.0;
            let ex_groups = opt_slice_mut(ex.groups, ngd);
            for (g, dg) in ex_groups.iter_mut().zip(sp_dim_groups) {
                let jk = dg.join;
                if jk < 0 || !sp_dim_joins[jk as usize].left {
                    continue;
                }
                let ne = list_nth(cm.expr_list.cast(), expr_at);
                expr_at += 1;
                let (val, isnull, _) = init_and_eval_expr(
                    cm.ps.cast::<sift_pg_sys::pg::PlanState>().as_mut(),
                    &*ne.cast(),
                    cm.ec.cast::<sift_abi::PgExprContext>().as_mut(),
                )?;
                g.null_isnull = isnull;
                g.null_val = if isnull { 0 } else { datum_copy(val, g.typbyval, g.typlen)?.0 };
            }
            let ex_joins = opt_slice_mut(ex.joins, ndj);
            for (je, dj) in ex_joins.iter_mut().zip(sp_dim_joins) {
                if dj.left && dj.nfilters > 0 {
                    je.filter_nulls = pg_alloc(dj.nfilters as usize * size_of::<bool>(), true)?.cast();
                }
            }
            let naggs = sp.naggs.max(0) as usize;
            let na = naggs.max(1);
            ex.fclause_code = pg_alloc(na * size_of::<i64>(), true)?.cast();
            ex.fclause_missing = pg_alloc(na * size_of::<bool>(), true)?.cast();
            let fc_code = opt_slice_mut(ex.fclause_code, naggs);
            let fc_miss = opt_slice_mut(ex.fclause_missing, naggs);
            for (j, a) in spec.aggs().iter().enumerate() {
                let fc = a.fclause;
                let tag = fc & SCOPE_FCLAUSE_DIM_TAG_MASK;
                let idx = (fc >> 16) & 0x7FFF;
                if tag == SCOPE_FCLAUSE_DIM_EQ_STR {
                    let bytes = list_str(
                        lists.dimensions.ok_or_else(|| SiftError::invariant("missing dimension values"))?,
                        idx,
                    );
                    let code = scope_dict_find(sc.meta(), bytes)?;
                    fc_code[j] = if code >= 0 { code } else { -1 };
                    fc_miss[j] = code < 0;
                } else if tag == SCOPE_FCLAUSE_DIM_EQ_INT {
                    let bytes = list_str(
                        lists.dimensions.ok_or_else(|| SiftError::invariant("missing dimension values"))?,
                        idx,
                    );
                    let v = core::str::from_utf8(bytes).ok().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
                    fc_code[j] = v;
                }
            }
            let mut flt_at = layout.expr_dim_flt_nulls.0;
            if let Some(jfr) = lists.join_filters {
                let njfr = list_len(ptr::from_ref(jfr).cast());
                for r in 0..njfr {
                    let (jk, sl) = list_int_pair(jfr, r);
                    let nulls = ex_joins[jk as usize].filter_nulls;
                    if !nulls.is_null() {
                        let ne = list_nth(cm.expr_list.cast(), flt_at);
                        flt_at += 1;
                        let (fd, fn_null, _) = init_and_eval_expr(
                            cm.ps.cast::<sift_pg_sys::pg::PlanState>().as_mut(),
                            &*ne.cast(),
                            cm.ec.cast::<sift_abi::PgExprContext>().as_mut(),
                        )?;
                        let sl_u = sl as usize;
                        opt_slice_mut(nulls, sl_u + 1)[sl_u] = !fn_null && fd != 0;
                    }
                }
            }
            let has_derived = sp_dim_groups.iter().any(|dg| dg.join == -2);
            if has_derived {
                let cached = derived_cache.0;
                if !cached.is_null() {
                    let cached_s = opt_slice(cached, ngd);
                    for (dg, cd) in sp_dim_groups.iter().zip(cached_s) {
                        if dg.join == -2 && cd.state.is_null() {
                            return Ok(0);
                        }
                    }
                    ex.derived = cached;
                } else {
                    let dims = lists.dimensions.map_or(ptr::null(), |v| ptr::from_ref(v).cast());
                    let nds = list_len(dims);
                    let mut derived = vec![CSiftScopeDerivedDim::NONE; ngd.max(1)];
                    let mut ok = true;
                    for (dst, dg) in derived.iter_mut().zip(sp_dim_groups).filter(|(_, dg)| dg.join == -2) {
                        let expr = PgRef::from_raw(list_nth(dims, dg.attr).cast::<Node>());
                        let made = match expr {
                            Some(expr) if dg.attr < nds => derived_dimension(&*css_p, expr)?,
                            _ => None,
                        };
                        ok = made.is_some();
                        let Some(made) = made else { break };
                        *dst = made;
                    }
                    let qcx = query_cx.map_or(ptr::null_mut(), |cx| ptr::from_ref(cx).cast_mut());
                    let arr = McxtRef::from_raw(qcx).alloc_slice(&derived)?.as_mut_ptr();
                    derived_cache.0 = arr;
                    ex.derived = arr;
                    if !ok {
                        return Ok(0);
                    }
                }
            }
        }
        Ok(1)
    }
}

pub unsafe fn collect_active_fks(
    sp: &CScopeSpec,
    cubes: &[SiftScopeCubeAccC],
    ext: &mut CSiftScopeDimExt,
) -> Result<bool, SiftError> {
    unsafe {
        let ndj = sp.ndim_joins.max(0) as usize;
        let sp_dim_joins = SpecView::new(sp).dim_joins();
        let ext_joins = opt_slice_mut(ext.joins, ndj);
        for (je, dj) in ext_joins.iter_mut().zip(sp_dim_joins) {
            let dim = dj.dim;
            if (sp.dim_mask & (1u32 << (dim as u32))) == 0 {
                continue;
            }
            let mut fks = Vec::new();
            for cube in cubes {
                check_interrupts_rs()?;
                if cube.row_count == 0 {
                    continue;
                }
                let (mut sd, mut nk, mut slot) = (None, 0u32, -1i32);
                if sp.use_rollup >= 0 {
                    let Some((s, n, _, ds)) = sift_f2_scope_select_dim(cube, sp.use_rollup, 0) else {
                        return Ok(false);
                    };
                    sd = Some(s);
                    nk = n;
                    slot = ds[dim as usize];
                }
                if slot < 0 {
                    let Some((s, n, _, ds)) = sift_f2_scope_select_dim(cube, -1, 1u32 << (dim as u32)) else {
                        return Ok(false);
                    };
                    sd = Some(s);
                    nk = n;
                    slot = ds[dim as usize];
                }
                let Some(sdr) = sd else {
                    return Ok(false);
                };
                if slot < 0 {
                    return Ok(false);
                }
                let rsz = scope_rec_size(&cube.shape, nk);
                for i in 0..(sdr.ngroups as usize) {
                    check_interrupts_rs()?;
                    let rec = sdr.groups.cast::<u8>().byte_add(i * rsz);
                    let cnt = core::ptr::read_unaligned(rec.byte_add((nk as usize) * size_of::<i64>()).cast::<u64>());
                    let kval = rec.byte_add((slot as usize) * size_of::<i64>()).cast::<i64>().read_unaligned();
                    if cnt == 0 || kval == SIFT_SCOPE_DIM_NULL {
                        continue;
                    }
                    if fks.len() >= SIFT_SCOPE_DIM_EXT_MAX_KEYS {
                        return Ok(false);
                    }
                    fks.push(kval);
                }
            }
            let u = sort_dedup(&mut fks);
            let buf = pg_alloc(u.max(1) * size_of::<i64>(), false)?.cast::<i64>();
            sift_pg_base::guard::write_slice(buf, &fks[..u]);
            je.active_fks = buf;
            je.n_active_fks = u as i32;
        }
        Ok(true)
    }
}

#[inline]
unsafe fn num_op(op: i32, fval: f64, lo: u64, hi: i64, i0: i32, k0: i64) -> Result<Datum, SiftError> {
    call_host_init(0usize, |out, err| unsafe { f2s_pg_datum_op(op, fval, lo, hi, i0, 0, k0, ptr::null(), out, err) })
}

#[inline]
unsafe fn f8_to_datum(restype: Oid, v: f64) -> Result<Datum, SiftError> {
    if restype == FLOAT4OID { unsafe { num_op(0, v, 0, 0, 0, 0) } } else { Ok(v.to_bits() as Datum) }
}

pub unsafe fn scope_acc_datum(
    a: &CSiftAggCall,
    acc: &ScopeAggAccC,
    stored_float: bool,
    has_rows: bool,
) -> Result<(Datum, bool), SiftError> {
    unsafe {
        if !has_rows && a.kind == SAGG_SUM && (1..=63).contains(&a.fclause) {
            return Ok((0, true));
        }
        if a.kind == SAGG_COUNT_STAR
            || a.kind == SAGG_COUNT
            || a.kind == SAGG_COUNT_DISTINCT
            || (1..=63).contains(&a.fclause)
        {
            return Ok((acc.cnt as Datum, false));
        }
        if acc.cnt == 0 {
            return Ok((0, true));
        }
        if a.kind == SAGG_MIN || a.kind == SAGG_MAX {
            let bits = if a.kind == SAGG_MIN { acc.min_bits } else { acc.max_bits };
            if stored_float {
                let v = f64::from_bits(bits as u64);
                let d = if a.restype == NUMERICOID { num_op(2, v, 0, 0, 0, 0)? } else { f8_to_datum(a.restype, v)? };
                return Ok((d, false));
            }
            if agg_class_of_oid(a.restype) == SAGG_C_F64 {
                let div = if a.arg.scale > 0 { 10.0_f64.powi(a.arg.scale) } else { 1.0 };
                return Ok((f8_to_datum(a.restype, (bits as f64) / div)?, false));
            }
            if a.arg.typid == NUMERICOID {
                let hi = if bits < 0 { -1 } else { 0 };
                return Ok((num_op(4, 0.0, bits as u64, hi, a.arg.scale, 0)?, false));
            }
            return Ok((sift_abi::datum::from_int(a.arg.typid, bits), false));
        }
        if stored_float {
            if a.restype == NUMERICOID {
                let op = if a.kind == SAGG_SUM { 2 } else { 3 };
                return Ok((num_op(op, acc.sum_f, 0, 0, 0, acc.cnt as i64)?, false));
            }
            let v = if a.kind == SAGG_AVG { acc.sum_f / (acc.cnt as f64) } else { acc.sum_f };
            return Ok((f8_to_datum(a.restype, v)?, false));
        }
        let sum128 = ci128_to_i128(acc.sum);
        if agg_class_of_oid(a.restype) == SAGG_C_F64 {
            let div = if a.arg.scale > 0 { 10.0_f64.powi(a.arg.scale) } else { 1.0 };
            let mut v = (sum128 as f64) / div;
            if a.kind == SAGG_AVG {
                v /= acc.cnt as f64;
            }
            return Ok((f8_to_datum(a.restype, v)?, false));
        }
        let lo = sum128 as u64;
        let hi = (sum128 >> 64) as i64;
        if a.kind == SAGG_SUM {
            if a.restype == INT8OID && (sum128 > i128::from(i64::MAX) || sum128 < i128::from(i64::MIN)) {
                let _ = num_op(6, 0.0, 0, 0, 0, 0)?;
            }
            let d =
                if a.restype == INT8OID { (sum128 as i64) as Datum } else { num_op(4, 0.0, lo, hi, a.arg.scale, 0)? };
            return Ok((d, false));
        }
        Ok((num_op(5, 0.0, lo, hi, a.arg.scale, acc.cnt as i64)?, false))
    }
}

pub unsafe fn scope_agg_datum(a: &CSiftAggCall, c: &SiftScopeCubeAccC) -> Result<(Datum, bool), SiftError> {
    unsafe {
        if a.kind == SAGG_COUNT_DISTINCT {
            let d = if a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL && c.shape.ndsets >= 2 { 1 } else { 0 };
            let n = if c.row_count > 0 { scube_distinct(c, d) } else { 0 };
            return Ok((n as Datum, false));
        }
        if a.kind == SAGG_COUNT_STAR && a.fclause == 0 {
            return Ok((c.row_count as Datum, false));
        }
        let att = a.arg.attno as usize;
        let l = &opt_slice(c.leaf, att + 1)[att];
        let nn = c.row_count.saturating_sub(l.nnull);
        if a.fclause > 0 {
            let mask = (a.fclause - 1) as u32;
            let mut cnt = if (mask & 32) != 0 { l.nnull } else { 0 };
            for b in 0..5 {
                if ((mask >> b) & 1) != 0 {
                    cnt = cnt.wrapping_add(l.bin_n[b]);
                }
            }
            let isnull = a.kind == SAGG_SUM && c.row_count == 0;
            return Ok((cnt as Datum, isnull));
        }
        let acc = ScopeAggAccC { cnt: nn, sum: l.sum, sum_f: l.sum_f, min_bits: l.min, max_bits: l.max, last_eid: 0 };
        let stored_float = (l.zflags & SIFT_SLA_FLOAT) != 0;
        scope_acc_datum(a, &acc, stored_float, c.row_count > 0)
    }
}

pub unsafe fn dim_input_datum(sc: &ScopeHandle, dim: i32, typid: Oid, gkey: i64) -> Result<(Datum, bool), SiftError> {
    let kind = sc.meta().dim_desc[dim as usize].kind;
    if u32::from(kind) == SIFT_SDIM_DICT {
        if gkey == SIFT_SCOPE_DIM_DICT_NULL {
            return Ok((0, true));
        }
        return match unsafe { scope_dict_text(sc.meta(), gkey as u32)? } {
            Some(d) => Ok((d, false)),
            None => Ok((0, true)),
        };
    }
    if gkey == SIFT_SCOPE_DIM_NULL {
        return Ok((0, true));
    }
    let d = if typid == BOOLOID { usize::from(gkey != 0) } else { sift_abi::datum::from_int(typid, gkey) };
    Ok((d, false))
}

pub unsafe fn scope_col_check(
    sc: Option<&ScopeHandle>,
    sp: &CScopeSpec,
    w: Option<&ScopeMonthWindowC>,
    grain: u32,
    month: i32,
    a: &CSiftAggCall,
    c: &SiftScopeCubeAccC,
    dset1_meas: i32,
    dval_out: &mut u64,
    is_dist: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        *is_dist = false;
        if c.row_count == 0 {
            return Ok(true);
        }
        if a.kind == SAGG_COUNT_DISTINCT {
            *is_dist = true;
            return dist_check(sc, sp, w, grain, month, a, c, dset1_meas, dval_out);
        }
        if a.kind != SAGG_COUNT_STAR {
            let att = a.arg.attno as usize;
            let l = &opt_slice(c.leaf, att + 1)[att];
            if (l.zflags & SIFT_SLA_SKIP) != 0 {
                return Ok(false);
            }
            if a.fclause > 0 && (l.zflags & SIFT_SLA_BINS) == 0 && l.nnull < c.row_count {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub fn window_month_cube(
    sc: &ScopeHandle,
    key: i64,
    mut q: CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    month: i32,
    out: &mut SiftScopeCubeAccC,
    inexact: &mut bool,
) -> Result<bool, SiftError> {
    if w.ranged && !month_is_whole(w, month) {
        let end = scope_month_end(month);
        if w.hi_max && end == i64::MAX {
            *inexact = true;
            return Ok(false);
        }
        return window_cube(sc, key, &q, w.lo.max(scope_month_first(month)), w.hi.min(end), out);
    }
    q.month = month;
    let mut exact = false;
    let has = key_cube(sc, key, &q, out, &mut exact)?;
    *inexact |= !exact;
    Ok(has)
}

/// The cube of one key in a window; `None` when the key has no rows there.
///
/// # Safety
/// `root` is null or the root of `key`.
pub(crate) unsafe fn read_cube(
    sc: &ScopeHandle,
    root: Option<&SiftScopeL2RootC>,
    key: i64,
    q: CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    inexact: &mut bool,
) -> Result<Option<OwnedCube>, SiftError> {
    check_interrupts_rs()?;
    if w.empty {
        return Ok(None);
    }
    // SAFETY: each reader fills an empty cube, and `root` is the caller's promise.
    unsafe {
        let (mut cube, mut served) = (OwnedCube::default(), false);
        let has = range_cube(sc, key, &q, w.ranged, w.has_lo, w.hi_max, w.lo, w.hi, cube.raw_mut(), &mut served)?;
        if served {
            return Ok(has.then_some(cube));
        }
        let mut whole = |q: &CSiftScopeQueryNeeds| {
            let (mut cube, mut exact) = (OwnedCube::default(), false);
            let has = key_cube(sc, key, q, cube.raw_mut(), &mut exact)?;
            *inexact |= !exact;
            Ok::<_, SiftError>(has.then_some(cube))
        };
        if !w.ranged {
            return whole(&q);
        }
        let (mut first, mut last) = (w.first, w.last);
        let open_ended = !w.has_lo || w.hi_max;
        let mut months = None;
        if open_ended && sc.changed().is_empty() {
            let own = SiftScopeL2RootC { scope_key: key, ..SiftScopeL2RootC::default() };
            let root = root.unwrap_or(&own);
            months = Some(crate::scope::exec::run::pg::scope_months_live_vec(sc.meta(), root, sc.entity().as_ref())?);
        } else if open_ended {
            let all = whole(&CSiftScopeQueryNeeds {
                month: SIFT_SCOPE_NO_MONTH,
                has_need: q.has_need,
                need: q.need,
                unfiltered_excl: q.unfiltered_excl,
                ..CSiftScopeQueryNeeds::default()
            })?;
            let Some(all) = all.filter(|c| c.has_time) else { return Ok(None) };
            if !w.has_lo {
                first = scope_month_of(all.time_min);
            }
            if w.hi_max {
                last = scope_month_of(all.time_max);
            }
            if i64::from(last) - i64::from(first) >= 600 {
                *inexact = true;
                return Ok(None);
            }
        }
        let months = months.unwrap_or_else(|| (first..=last).collect());
        let flat = flat_need(&q);
        let mut sum: Option<OwnedCube> = None;
        for month in months.into_iter().filter(|m| (first..=last).contains(m)) {
            let mut cube = OwnedCube::default();
            if !window_month_cube(sc, key, q, w, month, cube.raw_mut(), inexact)? {
                continue;
            }
            if flat {
                scube_flatten_leaves(cube.raw_mut());
            }
            match &mut sum {
                Some(sum) => sum.merge(&cube)?,
                None => sum = Some(cube),
            }
        }
        Ok(sum)
    }
}
