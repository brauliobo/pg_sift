use super::abi::{
    CScopeTopkDim, SCOPE_COL_HEAP, SCOPE_COL_KEY, SCOPE_TOPK_MAX, SIFT_SMETA_NULL_FILTERED,
};
use super::topk::{cell_datum, convert_int_fk, rel_schema_first, topn_multi};
use crate::f2::scope::common::{Datum, ScopeViewBorrowed};
use crate::scope::exec::run::core::scope_key_datum;
use crate::scope::exec::run::pg::{
    btree_close, btree_eq_col, btree_eval, btree_open, btree_probe, css_meta, datum_copy,
    eval_expr, init_expr, list_first_int, list_nth, pg_alloc, slot_col, tlist_varattno, type_ops,
};
use crate::shared::{CScopeSpec, ExecCSiftAggSpec as CSiftAggSpec};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_agg::scope::merge_lookup::scope_col_decode;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

const SCOPE_COL_TOPK_DIM: i32 = 2;

struct TopkFetchDim {
    leaf_pos: usize,
    vals: Vec<Datum>,
    nulls: Vec<bool>,
}

struct BtreeGuard(*mut u8);
impl Drop for BtreeGuard {
    fn drop(&mut self) {
        unsafe { btree_close(&mut self.0) };
    }
}

unsafe fn copy_slot_col(
    slot: *mut sift_abi::HostSlot,
    att: i32,
) -> Result<(Datum, bool), SiftError> {
    unsafe {
        let (v, isnull, _, len, byval) = slot_col(slot, att)?;
        if isnull {
            Ok((0, true))
        } else {
            Ok((datum_copy(v, byval, len)?.0, false))
        }
    }
}

pub unsafe fn topk_run(
    css: *mut sift_abi::PgCustomScanState,
    sp_in: &CScopeSpec,
    scan_spec: &CSiftAggSpec,
    rel: *mut HostRel,
    sc: *mut sift_abi::HostScope,
    km: *mut c_void,
    limit_expr: *mut c_void,
    offset_expr: *mut c_void,
    w: &ScopeMonthWindowC,
    keys: &[i64],
    vals_out: &mut *mut *mut Datum,
    nulls_out: &mut *mut *mut bool,
    nrows_out: &mut i32,
    cap_out: &mut i32,
    heap_fetches: &mut u64,
    fallback: &mut *const c_char,
) -> Result<bool, SiftError> {
    unsafe {
        let mut sp = *sp_in;
        let sv = ScopeViewBorrowed::from_scope(sc);
        let meta_flags = sv.meta_flags();
        if sp.excl_col == 0 && (meta_flags & SIFT_SMETA_NULL_FILTERED) != 0 {
            *fallback =
                c"the summary leaves out the rows of a column the statement does not exclude"
                    .as_ptr();
            return Ok(false);
        }
        let cm = css_meta(css);
        let (mut limit, mut offset) = (i64::from(sp.limit), i64::from(sp.offset));
        if !limit_expr.is_null() {
            let (d, isnull) = eval_expr(limit_expr.cast(), cm.ec)?;
            limit = d as i64;
            if isnull || limit < 1 || limit > SCOPE_TOPK_MAX {
                *fallback = c"the LIMIT is NULL or out of the range a ring keeps".as_ptr();
                return Ok(false);
            }
        }
        if !offset_expr.is_null() {
            let (d, isnull) = eval_expr(offset_expr.cast(), cm.ec)?;
            offset = if isnull { 0 } else { d as i64 };
        }
        if offset < 0 || limit < 1 || offset > SCOPE_TOPK_MAX - limit {
            *fallback = c"the LIMIT + OFFSET is out of the range a ring keeps".as_ptr();
            return Ok(false);
        }
        sp.limit = (limit + offset) as i32;
        sp.offset = offset as i32;
        let (cols, first, indkey) = rel_schema_first(rel, sp.is_table)?;
        let patched_leaves = sv.raw().patched_leaves;
        let is_patched = |lf: i32| -> bool {
            let lfu = lf as usize;
            !patched_leaves.is_null() && opt_slice(patched_leaves, lfu + 1)[lfu]
        };
        let first_of = |att: i32| -> i32 {
            let a = att as usize;
            opt_slice(first, a + 1)[a]
        };
        let col_scale = |lf: i32| -> i32 {
            let lfu = lf as usize;
            opt_slice(cols, lfu + 1)[lfu].scale as i32
        };
        let mut patched = sp.tie_col > 0 && is_patched(first_of(sp.tie_col));
        let nk = scan_spec.nkeys.max(0) as usize;
        let nd = sp.ntopk_dims.max(0) as usize;
        let scan_keys = opt_slice(scan_spec.key, nk);
        let topk_dims_p: *const CScopeTopkDim = sp.topk_dims.cast();
        let topk_dims = opt_slice(topk_dims_p, nd);
        let mut leaves: Vec<i32> = Vec::with_capacity(nk + nd + 3);
        for kc in scan_keys {
            if kc.attno > 0 {
                let lf = first_of(kc.attno);
                patched |= is_patched(lf);
                leaves.push(lf);
            }
        }
        let mut dims: Vec<TopkFetchDim> = Vec::with_capacity(nd);
        let mut inner_heap_fk = false;
        for td in topk_dims {
            let mut lp = 0usize;
            if td.pk_index != 0 {
                if td.fk_col > 0 {
                    let lf = first_of(td.fk_col);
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
                let lf = first_of(col);
                patched |= is_patched(lf);
                leaves.push(lf);
            }
        }
        if patched {
            *fallback = c"stored top rows need updated column values".as_ptr();
            return Ok(false);
        }
        let tie_leaf = if sp.tie_col > 0 {
            first_of(sp.tie_col)
        } else {
            0
        };
        let Some((cells, row_keys)) = topn_multi(sc, &sp, w, keys, tie_leaf, &leaves, fallback)?
        else {
            return Ok(false);
        };
        let (n, nleaves) = (row_keys.len(), leaves.len());
        let vals = pg_alloc(n.max(1) * size_of::<*mut Datum>(), false)?.cast::<*mut Datum>();
        let nulls = pg_alloc(n.max(1) * size_of::<*mut bool>(), false)?.cast::<*mut bool>();
        let vals_s = opt_slice_mut(vals, n);
        let nulls_s = opt_slice_mut(nulls, n);
        for k in 0..n {
            let rv = pg_alloc(nk.max(1) * size_of::<Datum>(), false)?.cast::<Datum>();
            let rn = pg_alloc(nk.max(1) * size_of::<bool>(), false)?.cast::<bool>();
            vals_s[k] = rv;
            nulls_s[k] = rn;
            let rv_s = opt_slice_mut(rv, nk);
            let rn_s = opt_slice_mut(rn, nk);
            let mut lf = 0usize;
            for (j, kc) in scan_keys.iter().enumerate() {
                rn_s[j] = kc.attno != SCOPE_COL_KEY;
                rv_s[j] = if kc.attno == SCOPE_COL_KEY {
                    scope_key_datum(sp.key_type, km.cast(), row_keys[k])?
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
                rn_s[j] = c.isnull;
                rv_s[j] = if c.isnull {
                    0
                } else {
                    cell_datum(col_scale(leaves[lf]), kc.typid, c)?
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
            for (d, td) in topk_dims.iter().enumerate() {
                if td.pk_index != 0 && td.fk_col == 0 {
                    dims[d].vals.resize(n, 0);
                    dims[d].nulls.resize(n, false);
                }
            }
            if start < n {
                let key_at = nleaves - if sp.tie_col > 0 { 3 } else { 2 };
                let (bctx_raw, ktype, mut ok) =
                    btree_open(sp.fetch_index, sp.is_table, cm.snap, rel)?;
                let mut bctx = BtreeGuard(bctx_raw);
                for k in start..n {
                    if !ok {
                        break;
                    }
                    let c = &cells[k * nleaves + key_at];
                    if c.isnull {
                        ok = false;
                        break;
                    }
                    let kdat = cell_datum(col_scale(leaves[key_at]), ktype, c)?;
                    let (slot, hit) = btree_probe(&mut bctx.0, kdat)?;
                    *heap_fetches += 1;
                    let check_col = |col: i32, at: usize| -> Result<bool, SiftError> {
                        let cc = &cells[k * nleaves + at];
                        if cc.isnull {
                            return Ok(false);
                        }
                        let att = if sp.is_table {
                            col
                        } else {
                            let idx = (col - 1) as usize;
                            i32::from(opt_slice(indkey, idx + 1)[idx])
                        };
                        let (_, _, atype, _, _) = slot_col(slot.cast(), att)?;
                        let cd = cell_datum(col_scale(leaves[at]), atype, cc)?;
                        btree_eq_col(cd, slot, att)
                    };
                    ok = hit
                        && check_col(sp.fetch_col, key_at)?
                        && check_col(sp.ring_col, key_at + 1)?
                        && (sp.tie_col <= 0 || check_col(sp.tie_col, key_at + 2)?);
                    if ok {
                        if k >= out_start {
                            let rv_s = opt_slice_mut(vals_s[k], nk);
                            let rn_s = opt_slice_mut(nulls_s[k], nk);
                            for (j, kc) in scan_keys.iter().enumerate() {
                                if kc.attno == SCOPE_COL_HEAP {
                                    let att = tlist_varattno(cm.tlist.cast(), j as i32);
                                    let (copied, isnull) = copy_slot_col(slot.cast(), att)?;
                                    rn_s[j] = isnull;
                                    rv_s[j] = copied;
                                }
                            }
                        }
                        for (d, td) in topk_dims.iter().enumerate() {
                            if !dims[d].vals.is_empty() && (k >= out_start || !td.left) {
                                let (copied, isnull) =
                                    copy_slot_col(slot.cast(), i32::from(td.fk_att))?;
                                dims[d].nulls[k] = isnull;
                                dims[d].vals[k] = copied;
                            }
                        }
                    }
                }
                if !ok {
                    *fallback = c"a row of the ring is not the row its unique key fetches".as_ptr();
                    return Ok(false);
                }
            }
        }
        for (d, td) in topk_dims.iter().enumerate() {
            let r0 = if td.left { out_start } else { 0 };
            if td.pk_index == 0 || r0 >= n {
                continue;
            }
            let (bctx_raw, ktype, ok_open) =
                btree_open(td.pk_index, false, cm.snap, ptr::null_mut())?;
            if !ok_open {
                *fallback = c"the dimension unique key has no equality operator".as_ptr();
                return Ok(false);
            }
            let mut bctx = BtreeGuard(bctx_raw);
            let quals_it = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(td.quals.cast());
            let mut qstates = Vec::with_capacity(quals_it.len());
            for qe in quals_it {
                qstates.push(init_expr(ptr::null_mut(), qe.cast())?.0);
            }
            let mut outs: Vec<(usize, *mut c_void, i16, bool)> = Vec::new();
            for (j, kc) in scan_keys.iter().enumerate() {
                let Some((SCOPE_COL_TOPK_DIM, eidx)) = scope_col_decode(kc.attno) else {
                    continue;
                };
                let pair = list_nth(sp.topk_dim_exprs.cast(), eidx as i32);
                let d_idx = list_first_int(sp.topk_dim_exprs.cast_const().cast(), eidx as i32);
                if d_idx != d as i32 {
                    continue;
                }
                let expr = list_nth(pair.cast(), 1);
                let (es, _) = init_expr(ptr::null_mut(), expr.cast())?;
                let (_, _, l, bv, _) = type_ops(kc.typid)?;
                outs.push((j, es, l, bv));
            }
            for r in r0..n {
                let (fk_d, fk_null) = if td.fk_col > 0 {
                    let c = &cells[r * nleaves + dims[d].leaf_pos];
                    if c.isnull && c.tag != 0 {
                        *fallback =
                            c"a column of a row holds a value its leaf keeps aside".as_ptr();
                        return Ok(false);
                    }
                    if c.isnull {
                        (0, true)
                    } else {
                        (
                            cell_datum(col_scale(leaves[dims[d].leaf_pos]), td.fk_type, c)?,
                            false,
                        )
                    }
                } else if !dims[d].vals.is_empty() {
                    (dims[d].vals[r], dims[d].nulls[r])
                } else {
                    (0, true)
                };
                let mut matched = false;
                if !fk_null {
                    if let Some(kdat) = convert_int_fk(td.fk_type, fk_d, ktype) {
                        let (_, hit) = btree_probe(&mut bctx.0, kdat)?;
                        if hit {
                            let mut pass = true;
                            for &qs in &qstates {
                                let (qd, qn) =
                                    btree_eval(&mut bctx.0, true, cm.ec.cast(), qs.cast())?;
                                if qn || qd == 0 {
                                    pass = false;
                                    break;
                                }
                            }
                            matched = pass;
                        }
                    }
                }
                if !matched && !td.left {
                    *fallback = c"a row of the ring has no matching dimension row".as_ptr();
                    return Ok(false);
                }
                if r < out_start {
                    continue;
                }
                let rv_s = opt_slice_mut(vals_s[r], nk);
                let rn_s = opt_slice_mut(nulls_s[r], nk);
                for &(j, es, len, byval) in &outs {
                    let (od, on) = btree_eval(&mut bctx.0, matched, cm.ec.cast(), es.cast())?;
                    let copied = if on { 0 } else { datum_copy(od, byval, len)?.0 };
                    rn_s[j] = on;
                    rv_s[j] = copied;
                }
            }
        }
        Ok(true)
    }
}
