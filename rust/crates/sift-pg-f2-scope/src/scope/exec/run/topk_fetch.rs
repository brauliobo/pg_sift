use super::abi::{
    CScopeTopkDim, SCOPE_COL_HEAP, SCOPE_COL_KEY, SCOPE_TOPK_MAX, SIFT_SMETA_NULL_FILTERED,
};
use super::topk::{TopnMultiArgs, cell_datum, convert_int_fk, rel_schema_first, topn_multi};
use crate::f2::scope::common::Datum;
use crate::scope::exec::run::core::scope_key_datum;
use crate::scope::exec::run::pg::{
    btree_close, btree_eq_col, btree_eval, btree_open, btree_probe, css_meta, datum_copy,
    eval_expr, init_expr, list_first_int, list_len, list_nth, pg_alloc, scope_view, slot_col,
    tlist_varattno, type_ops,
};
use crate::shared::{CScopeSpec, ExecCSiftAggSpec as CSiftAggSpec};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::scope_col_decode;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
const SCOPE_COL_TOPK_DIM: i32 = 2;
struct TopkFetchDim {
    leaf_pos: usize,
    vals: Vec<Datum>,
    nulls: Vec<bool>,
}
unsafe fn copy_slot_col(
    slot: *mut sift_abi::HostSlot,
    att: i32,
    err: &mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    unsafe {
        let (v, isnull, _, len, byval) = slot_col(slot, att, err)?;
        if isnull {
            Ok((0, true))
        } else {
            Ok((datum_copy(v, byval, len, err)?.0, false))
        }
    }
}
#[derive(Debug)]
pub struct TopkRunArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9, 'a10> {
    pub css: *mut sift_abi::PgCustomScanState,
    pub sp_in: &'a0 CScopeSpec,
    pub scan_spec: &'a1 CSiftAggSpec,
    pub rel: *mut HostRel,
    pub sc: *mut sift_abi::HostScope,
    pub km: *mut c_void,
    pub limit_expr: *mut c_void,
    pub offset_expr: *mut c_void,
    pub w: &'a2 ScopeMonthWindowC,
    pub keys: &'a3 [i64],
    pub vals_out: &'a4 mut *mut *mut Datum,
    pub nulls_out: &'a5 mut *mut *mut bool,
    pub nrows_out: &'a6 mut i32,
    pub cap_out: &'a7 mut i32,
    pub heap_fetches: &'a8 mut u64,
    pub fallback: &'a9 mut *const c_char,
    pub err: &'a10 mut SiftErrBuf,
}
pub unsafe fn topk_run(
    TopkRunArgs {
        css,
        sp_in,
        scan_spec,
        rel,
        sc,
        km,
        limit_expr,
        offset_expr,
        w,
        keys,
        vals_out,
        nulls_out,
        nrows_out,
        cap_out,
        heap_fetches,
        fallback,
        err,
    }: TopkRunArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut sp = *sp_in;
        let sv = scope_view(sc);
        let meta_flags = (*sv.meta).hdr.flags;
        if sp.excl_col == 0 && (meta_flags & SIFT_SMETA_NULL_FILTERED) != 0 {
            *fallback =
                c"the summary leaves out the rows of a column the statement does not exclude"
                    .as_ptr();
            return Ok(false);
        }
        let cm = css_meta(css);
        let (mut limit, mut offset) = (i64::from(sp.limit), i64::from(sp.offset));
        if !limit_expr.is_null() {
            let (d, isnull) = eval_expr(limit_expr.cast(), cm.ec, err)?;
            limit = d as i64;
            if isnull || limit < 1 || limit > SCOPE_TOPK_MAX {
                *fallback = c"the LIMIT is NULL or out of the range a ring keeps".as_ptr();
                return Ok(false);
            }
        }
        if !offset_expr.is_null() {
            let (d, isnull) = eval_expr(offset_expr.cast(), cm.ec, err)?;
            offset = if isnull { 0 } else { d as i64 };
        }
        if offset < 0 || limit < 1 || offset > SCOPE_TOPK_MAX - limit {
            *fallback = c"the LIMIT + OFFSET is out of the range a ring keeps".as_ptr();
            return Ok(false);
        }
        sp.limit = (limit + offset) as i32;
        sp.offset = offset as i32;
        let (cols, first, indkey) = rel_schema_first(rel, sp.is_table, err)?;
        let is_patched = |lf: i32| -> bool {
            !sv.patched_leaves.is_null() && *sv.patched_leaves.add(lf as usize)
        };
        let mut patched = sp.tie_col > 0 && is_patched(*first.add(sp.tie_col as usize));
        let nk = scan_spec.nkeys.max(0) as usize;
        let nd = sp.ntopk_dims.max(0) as usize;
        let mut leaves: Vec<i32> = Vec::with_capacity(nk + nd + 3);
        for j in 0..nk {
            let attno = (*scan_spec.key.add(j)).attno;
            if attno > 0 {
                let lf = *first.add(attno as usize);
                patched |= is_patched(lf);
                leaves.push(lf);
            }
        }
        let mut dims: Vec<TopkFetchDim> = Vec::with_capacity(nd);
        let mut inner_heap_fk = false;
        for d in 0..nd {
            let td = &*sp.topk_dims.cast::<CScopeTopkDim>().add(d);
            let mut lp = 0usize;
            if td.pk_index != 0 {
                if td.fk_col > 0 {
                    let lf = *first.add(td.fk_col as usize);
                    patched |= is_patched(lf);
                    lp = leaves.len();
                    leaves.push(lf);
                } else if !td.left {
                    inner_heap_fk = true;
                }
            }
            dims.push(TopkFetchDim {
                leaf_pos: lp,
                vals: Vec::new(),
                nulls: Vec::new(),
            });
        }
        if sp.fetch_index != 0 {
            let nf = if sp.tie_col > 0 { 3 } else { 2 };
            for j in 0..nf {
                let col = match j {
                    0 => sp.fetch_col,
                    1 => sp.ring_col,
                    _ => sp.tie_col,
                };
                let lf = *first.add(col as usize);
                patched |= is_patched(lf);
                leaves.push(lf);
            }
        }
        if patched {
            *fallback = c"stored top rows need updated column values".as_ptr();
            return Ok(false);
        }
        let tie_leaf = if sp.tie_col > 0 {
            *first.add(sp.tie_col as usize)
        } else {
            0
        };
        let Some((cells, row_keys)) = topn_multi(TopnMultiArgs {
            sc,
            sp: &sp,
            w,
            keys,
            tie_leaf,
            leaves: &leaves,
            why: fallback,
            err,
        })?
        else {
            return Ok(false);
        };
        let (n, nleaves) = (row_keys.len(), leaves.len());
        let vals = pg_alloc(n.max(1) * size_of::<*mut Datum>(), false, err)?.cast::<*mut Datum>();
        let nulls = pg_alloc(n.max(1) * size_of::<*mut bool>(), false, err)?.cast::<*mut bool>();
        for k in 0..n {
            let rv = pg_alloc(nk.max(1) * size_of::<Datum>(), false, err)?.cast::<Datum>();
            let rn = pg_alloc(nk.max(1) * size_of::<bool>(), false, err)?.cast::<bool>();
            *vals.add(k) = rv;
            *nulls.add(k) = rn;
            let mut lf = 0usize;
            for (j, kc) in sift_pg_base::guard::opt_slice(scan_spec.key, nk)
                .iter()
                .enumerate()
            {
                *rn.add(j) = kc.attno != SCOPE_COL_KEY;
                *rv.add(j) = if kc.attno == SCOPE_COL_KEY {
                    scope_key_datum(sp.key_type, km.cast(), row_keys[k], err)?
                } else {
                    0
                };
                if kc.attno <= 0 {
                    continue;
                }
                let c = &cells[k * nleaves + lf];
                if c.isnull && c.tag != 0 {
                    *fallback = c"a column of a row holds a value its leaf keeps aside".as_ptr();
                    return Ok(false);
                }
                *rn.add(j) = c.isnull;
                *rv.add(j) = if c.isnull {
                    0
                } else {
                    let scale = (*cols.add(leaves[lf] as usize)).scale as i32;
                    cell_datum(scale, kc.typid, c, err)?
                };
                lf += 1;
            }
        }
        *vals_out = vals;
        *nulls_out = nulls;
        *nrows_out = n as i32;
        *cap_out = n as i32;
        let out_start = (sp.offset as usize).min(n);
        if sp.fetch_index != 0 {
            let start = if inner_heap_fk { 0 } else { out_start };
            for d in 0..nd {
                let td = &*sp.topk_dims.cast::<CScopeTopkDim>().add(d);
                if td.pk_index != 0 && td.fk_col == 0 {
                    dims[d].vals.resize(n, 0);
                    dims[d].nulls.resize(n, false);
                }
            }
            if start < n {
                let key_at = nleaves - if sp.tie_col > 0 { 3 } else { 2 };
                let (mut bctx, ktype, mut ok) =
                    btree_open(sp.fetch_index, sp.is_table, cm.snap, rel, err)?;
                let mut ret_st = SiftStatus::Ok;
                for k in start..n {
                    if !ok {
                        break;
                    }
                    let c = &cells[k * nleaves + key_at];
                    if c.isnull {
                        ok = false;
                        break;
                    }
                    let kscale = (*cols.add(leaves[key_at] as usize)).scale as i32;
                    let kdat = match cell_datum(kscale, ktype, c, err) {
                        Ok(v) => v,
                        Err(s) => {
                            ret_st = s;
                            break;
                        }
                    };
                    let (slot, hit) = match btree_probe(&mut bctx, kdat, err) {
                        Ok(v) => v,
                        Err(s) => {
                            ret_st = s;
                            break;
                        }
                    };
                    *heap_fetches += 1;
                    let mut check_col = |col: i32, at: usize| -> Result<bool, SiftStatus> {
                        let cc = &cells[k * nleaves + at];
                        if cc.isnull {
                            return Ok(false);
                        }
                        let att = if sp.is_table {
                            col
                        } else {
                            i32::from(*indkey.add((col - 1) as usize))
                        };
                        let (_, _, atype, _, _) = slot_col(slot.cast(), att, err)?;
                        let sc_val = (*cols.add(leaves[at] as usize)).scale as i32;
                        let cd = cell_datum(sc_val, atype, cc, err)?;
                        btree_eq_col(cd, slot, att, err)
                    };
                    ok = hit;
                    if ok {
                        match check_col(sp.fetch_col, key_at)
                            .and_then(|b| {
                                if b {
                                    check_col(sp.ring_col, key_at + 1)
                                } else {
                                    Ok(false)
                                }
                            })
                            .and_then(|b| {
                                if b && sp.tie_col > 0 {
                                    check_col(sp.tie_col, key_at + 2)
                                } else {
                                    Ok(b)
                                }
                            }) {
                            Ok(b) => ok = b,
                            Err(s) => {
                                ret_st = s;
                                break;
                            }
                        }
                    }
                    if ok {
                        if k >= out_start {
                            for j in 0..nk {
                                if (*scan_spec.key.add(j)).attno == SCOPE_COL_HEAP {
                                    let att = tlist_varattno(cm.tlist.cast(), j as i32);
                                    match copy_slot_col(slot.cast(), att, err) {
                                        Ok((copied, isnull)) => {
                                            *(*nulls.add(k)).add(j) = isnull;
                                            *(*vals.add(k)).add(j) = copied;
                                        }
                                        Err(s) => {
                                            ret_st = s;
                                            break;
                                        }
                                    }
                                }
                            }
                            if ret_st != SiftStatus::Ok {
                                break;
                            }
                        }
                        for d in 0..nd {
                            let td = &*sp.topk_dims.cast::<CScopeTopkDim>().add(d);
                            if !dims[d].vals.is_empty() && (k >= out_start || !td.left) {
                                match copy_slot_col(slot.cast(), i32::from(td.fk_att), err) {
                                    Ok((copied, isnull)) => {
                                        dims[d].nulls[k] = isnull;
                                        dims[d].vals[k] = copied;
                                    }
                                    Err(s) => {
                                        ret_st = s;
                                        break;
                                    }
                                }
                            }
                        }
                        if ret_st != SiftStatus::Ok {
                            break;
                        }
                    }
                }
                btree_close(&mut bctx);
                ret_st.into_result()?;
                if !ok {
                    *fallback = c"a row of the ring is not the row its unique key fetches".as_ptr();
                    return Ok(false);
                }
            }
        }
        for d in 0..nd {
            let td = &*sp.topk_dims.cast::<CScopeTopkDim>().add(d);
            let r0 = if td.left { out_start } else { 0 };
            if td.pk_index == 0 || r0 >= n {
                continue;
            }
            let (mut bctx, ktype, ok_open) =
                btree_open(td.pk_index, false, cm.snap, ptr::null_mut(), err)?;
            if !ok_open {
                *fallback = c"the dimension unique key has no equality operator".as_ptr();
                return Ok(false);
            }
            let mut ret_st = SiftStatus::Ok;
            let nq = list_len(td.quals.cast());
            let mut qstates = Vec::with_capacity(nq.max(0) as usize);
            for qi in 0..nq {
                let qe = list_nth(td.quals.cast(), qi);
                match init_expr(ptr::null_mut(), qe.cast(), err) {
                    Ok((es, _)) => qstates.push(es),
                    Err(s) => {
                        ret_st = s;
                        break;
                    }
                }
            }
            let mut outs: Vec<(usize, *mut c_void, i16, bool)> = Vec::new();
            if ret_st == SiftStatus::Ok {
                for (j, kc) in sift_pg_base::guard::opt_slice(scan_spec.key, nk)
                    .iter()
                    .enumerate()
                {
                    let Some((kind, eidx)) = scope_col_decode(kc.attno) else {
                        continue;
                    };
                    if kind != SCOPE_COL_TOPK_DIM {
                        continue;
                    }
                    let pair = list_nth(sp.topk_dim_exprs.cast(), eidx as i32);
                    let d_idx = list_first_int(sp.topk_dim_exprs.cast_const().cast(), eidx as i32);
                    if d_idx != d as i32 {
                        continue;
                    }
                    let expr = list_nth(pair.cast(), 1);
                    match init_expr(ptr::null_mut(), expr.cast(), err).and_then(|(es, _)| {
                        type_ops(kc.typid, err).map(|(_, _, l, bv, _)| (es, l, bv))
                    }) {
                        Ok((es, l, bv)) => outs.push((j, es, l, bv)),
                        Err(s) => {
                            ret_st = s;
                            break;
                        }
                    }
                }
            }
            let mut ok = true;
            for r in r0..n {
                if ret_st != SiftStatus::Ok || !ok {
                    break;
                }
                let (fk_d, fk_null) = if td.fk_col > 0 {
                    let c = &cells[r * nleaves + dims[d].leaf_pos];
                    if c.isnull && c.tag != 0 {
                        *fallback =
                            c"a column of a row holds a value its leaf keeps aside".as_ptr();
                        ok = false;
                        break;
                    }
                    if c.isnull {
                        (0, true)
                    } else {
                        let sc_val = (*cols.add(leaves[dims[d].leaf_pos] as usize)).scale as i32;
                        match cell_datum(sc_val, td.fk_type, c, err) {
                            Ok(v) => (v, false),
                            Err(s) => {
                                ret_st = s;
                                break;
                            }
                        }
                    }
                } else if !dims[d].vals.is_empty() {
                    (dims[d].vals[r], dims[d].nulls[r])
                } else {
                    (0, true)
                };
                let mut matched = false;
                if !fk_null {
                    if let Some(kdat) = convert_int_fk(td.fk_type, fk_d, ktype) {
                        let (_, hit) = match btree_probe(&mut bctx, kdat, err) {
                            Ok(v) => v,
                            Err(s) => {
                                ret_st = s;
                                break;
                            }
                        };
                        if hit {
                            let mut pass = true;
                            for &qs in &qstates {
                                match btree_eval(&mut bctx, true, cm.ec.cast(), qs.cast(), err) {
                                    Ok((qd, qn)) => {
                                        if qn || qd == 0 {
                                            pass = false;
                                            break;
                                        }
                                    }
                                    Err(s) => {
                                        ret_st = s;
                                        break;
                                    }
                                }
                            }
                            if ret_st != SiftStatus::Ok {
                                break;
                            }
                            matched = pass;
                        }
                    }
                }
                if !matched && !td.left {
                    *fallback = c"a row of the ring has no matching dimension row".as_ptr();
                    ok = false;
                    break;
                }
                if r < out_start {
                    continue;
                }
                for &(j, es, len, byval) in &outs {
                    let (od, on) =
                        match btree_eval(&mut bctx, matched, cm.ec.cast(), es.cast(), err) {
                            Ok(v) => v,
                            Err(s) => {
                                ret_st = s;
                                break;
                            }
                        };
                    let copied = if on {
                        0
                    } else {
                        match datum_copy(od, byval, len, err) {
                            Ok((v, _)) => v,
                            Err(s) => {
                                ret_st = s;
                                break;
                            }
                        }
                    };
                    *(*nulls.add(r)).add(j) = on;
                    *(*vals.add(r)).add(j) = copied;
                }
            }
            btree_close(&mut bctx);
            ret_st.into_result()?;
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
