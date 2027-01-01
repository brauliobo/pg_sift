use super::abi::{SCOPE_COL_HEAP, SCOPE_COL_KEY, SCOPE_TOPK_MAX, SIFT_SMETA_NULL_FILTERED};
use super::topk::{cell_datum, convert_int_fk, rel_schema_first, topn_multi};
use crate::f2::scope::common::Datum;
use crate::scope::exec::run::core::scope_key_datum;
use crate::scope::exec::run::pg::{
    BtreeCursor, btree_eq_col, css_meta, datum_copy, eval_expr, init_expr, list_first_int, list_nth, slot_col,
    state_tail, tlist_varattno, type_ops,
};
use crate::scope::exec::views::SpecView;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, ExecCSiftAggSpec as CSiftAggSpec};
use core::ffi::c_void;
use sift_abi::HostRel;
use sift_f2_agg::scope::merge_lookup::scope_col_decode;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_sys::pg::ExprState;

const SCOPE_COL_TOPK_DIM: i32 = 2;

struct TopkRows<'a> {
    vals: &'a mut [Datum],
    nulls: &'a mut [bool],
    stride: usize,
}

impl TopkRows<'_> {
    fn row_mut(&mut self, row: usize) -> (&mut [Datum], &mut [bool]) {
        let start = row * self.stride;
        let range = start..start + self.stride;
        (&mut self.vals[range.clone()], &mut self.nulls[range])
    }
}

struct TopkFetchDim {
    leaf_pos: usize,
    vals: Vec<Datum>,
    nulls: Vec<bool>,
}

unsafe fn copy_slot_col(slot: &mut sift_abi::HostSlot, att: i32) -> Result<(Datum, bool), SiftError> {
    unsafe {
        let (v, isnull, _, len, byval) = slot_col(slot, att)?;
        if isnull { Ok((0, true)) } else { Ok((datum_copy(v, byval, len)?.0, false)) }
    }
}

pub unsafe fn topk_run(
    css: &mut sift_abi::PgCustomScanState,
    sp_in: &CScopeSpec,
    scan_spec: &CSiftAggSpec,
    rel: &HostRel,
    sc: &ScopeHandle,
    mut km: Option<&mut CSiftKeyMap>,
    limit_expr: Option<&mut ExprState>,
    offset_expr: Option<&mut ExprState>,
    w: &ScopeMonthWindowC,
    keys: &[i64],
    ring: Option<i32>,
    heap_fetches: &mut u64,
    fallback: &mut Option<&'static core::ffi::CStr>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut sp = *sp_in;
        let meta_flags = sc.meta().hdr.flags;
        if sp.excl_col == 0 && (meta_flags & SIFT_SMETA_NULL_FILTERED) != 0 {
            *fallback = Some(c"the summary leaves out the rows of a column the statement does not exclude");
            return Ok(false);
        }
        let cm = css_meta(css);
        let (mut limit, mut offset) = (i64::from(sp.limit), i64::from(sp.offset));
        if let Some(le) = limit_expr {
            let (d, isnull) = eval_expr(le, cm.context()?)?;
            limit = d as i64;
            if isnull || limit < 1 || limit > SCOPE_TOPK_MAX {
                *fallback = Some(c"the LIMIT is NULL or out of the range a ring keeps");
                return Ok(false);
            }
        }
        if let Some(oe) = offset_expr {
            let (d, isnull) = eval_expr(oe, cm.context()?)?;
            offset = if isnull { 0 } else { d as i64 };
        }
        if offset < 0 || limit < 1 || offset > SCOPE_TOPK_MAX - limit {
            *fallback = Some(c"the LIMIT + OFFSET is out of the range a ring keeps");
            return Ok(false);
        }
        sp.limit = (limit + offset) as i32;
        sp.offset = offset as i32;
        let (cols, first, indkey) = rel_schema_first(rel, sp.is_table)?;
        let patched_leaves = sc.patched_leaves();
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
        let nk = scan_spec.keys.len();
        let spec = SpecView::new(&sp);
        let topk_dims = spec.topk_dims();
        let topk_exprs = spec.lists().topk_exprs;
        let nd = topk_dims.len();
        let scan_keys = &scan_spec.keys[..nk];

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
            dims.push(TopkFetchDim { leaf_pos: lp, vals: Vec::new(), nulls: Vec::new() });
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
            *fallback = Some(c"stored top rows need updated column values");
            return Ok(false);
        }
        let tie_leaf = if sp.tie_col > 0 { first_of(sp.tie_col) } else { 0 };
        let Some((cells, row_keys)) = topn_multi(sc, &sp, w, keys, ring, tie_leaf, &leaves, fallback)? else {
            return Ok(false);
        };
        let (n, nleaves) = (row_keys.len(), leaves.len());
        let stride = nk.max(1);
        let count = n.checked_mul(stride).ok_or_else(|| SiftError::invariant("top row size overflow"))?;
        let vals = alloc_typed::<*mut Datum>(n.max(1), true)?;
        let nulls = alloc_typed::<*mut bool>(n.max(1), true)?;
        let mut rows = TopkRows {
            vals: opt_slice_mut(alloc_typed(count.max(1), true)?, count),
            nulls: opt_slice_mut(alloc_typed(count.max(1), true)?, count),
            stride,
        };
        for k in 0..n {
            let (rv_s, rn_s) = rows.row_mut(k);
            let mut lf = 0usize;
            for (j, kc) in scan_keys.iter().enumerate() {
                rn_s[j] = kc.attno != SCOPE_COL_KEY;
                rv_s[j] = if kc.attno == SCOPE_COL_KEY {
                    scope_key_datum(sp.key_type, km.as_deref_mut(), row_keys[k])?
                } else {
                    0
                };
                if kc.attno <= 0 {
                    continue;
                }
                let c = &cells[k * nleaves + lf];
                if c.isnull && c.tag != 0 {
                    *fallback = Some(c"a column of a row holds a value its leaf keeps aside");
                    return Ok(false);
                }
                rn_s[j] = c.isnull;
                rv_s[j] = if c.isnull { 0 } else { cell_datum(col_scale(leaves[lf]), kc.typid, c)? };
                lf += 1;
            }
        }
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
                let Some(mut bctx) = BtreeCursor::open(sp.fetch_index, sp.is_table, cm.snap, Some(rel))? else {
                    *fallback = Some(c"a row of the ring is not the row its unique key fetches");
                    return Ok(false);
                };
                let ktype = bctx.key_type();
                let mut ok = true;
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
                    *heap_fetches += 1;
                    let Some(slot) = bctx.probe(kdat)? else {
                        ok = false;
                        break;
                    };
                    let mut check_col = |col: i32, at: usize| -> Result<bool, SiftError> {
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
                        let (_, _, atype, _, _) = slot_col(slot, att)?;
                        let cd = cell_datum(col_scale(leaves[at]), atype, cc)?;
                        btree_eq_col(cd, slot, att)
                    };
                    ok = check_col(sp.fetch_col, key_at)?
                        && check_col(sp.ring_col, key_at + 1)?
                        && (sp.tie_col <= 0 || check_col(sp.tie_col, key_at + 2)?);
                    if ok {
                        if k >= out_start {
                            let (rv_s, rn_s) = rows.row_mut(k);
                            for (j, kc) in scan_keys.iter().enumerate() {
                                if kc.attno == SCOPE_COL_HEAP {
                                    let tlist =
                                        cm.tlist.ok_or_else(|| SiftError::invariant("missing heap target list"))?;
                                    let att = tlist_varattno(tlist, j as i32);
                                    let (copied, isnull) = copy_slot_col(slot, att)?;
                                    rn_s[j] = isnull;
                                    rv_s[j] = copied;
                                }
                            }
                        }
                        for (d, td) in topk_dims.iter().enumerate() {
                            if !dims[d].vals.is_empty() && (k >= out_start || !td.left) {
                                let (copied, isnull) = copy_slot_col(slot, i32::from(td.fk_att))?;
                                dims[d].nulls[k] = isnull;
                                dims[d].vals[k] = copied;
                            }
                        }
                    }
                }
                if !ok {
                    *fallback = Some(c"a row of the ring is not the row its unique key fetches");
                    return Ok(false);
                }
            }
        }
        for (d, td) in topk_dims.iter().enumerate() {
            let r0 = if td.left { out_start } else { 0 };
            if td.pk_index == 0 || r0 >= n {
                continue;
            }
            let Some(mut bctx) = BtreeCursor::open(td.pk_index, false, cm.snap, None)? else {
                *fallback = Some(c"the dimension unique key has no equality operator");
                return Ok(false);
            };
            let ktype = bctx.key_type();
            let quals_it = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(td.quals.cast());
            let mut qstates = Vec::with_capacity(quals_it.len());
            for qe in quals_it {
                qstates.push(init_expr(None, &*qe.cast())?.0.cast::<ExprState>());
            }
            let mut outs: Vec<(usize, *mut ExprState, i16, bool)> = Vec::new();
            for (j, kc) in scan_keys.iter().enumerate() {
                let Some((SCOPE_COL_TOPK_DIM, eidx)) = scope_col_decode(kc.attno) else {
                    continue;
                };
                let exprs = topk_exprs.ok_or_else(|| SiftError::invariant("missing top-k expressions"))?;
                let pair = list_nth(core::ptr::from_ref(exprs).cast(), eidx as i32);
                let d_idx = list_first_int(exprs, eidx as i32);
                if d_idx != d as i32 {
                    continue;
                }
                let expr = list_nth(pair.cast(), 1);
                let (es, _) = init_expr(None, &*expr.cast())?;
                let (_, l, bv) = type_ops(kc.typid)?;
                outs.push((j, es.cast::<ExprState>(), l, bv));
            }
            for r in r0..n {
                let (fk_d, fk_null) = if td.fk_col > 0 {
                    let c = &cells[r * nleaves + dims[d].leaf_pos];
                    if c.isnull && c.tag != 0 {
                        *fallback = Some(c"a column of a row holds a value its leaf keeps aside");
                        return Ok(false);
                    }
                    if c.isnull {
                        (0, true)
                    } else {
                        (cell_datum(col_scale(leaves[dims[d].leaf_pos]), td.fk_type, c)?, false)
                    }
                } else if !dims[d].vals.is_empty() {
                    (dims[d].vals[r], dims[d].nulls[r])
                } else {
                    (0, true)
                };
                let mut matched = false;
                if !fk_null {
                    if let Some(kdat) = convert_int_fk(td.fk_type, fk_d, ktype) {
                        if bctx.probe(kdat)?.is_some() {
                            let mut pass = true;
                            for &qs in &qstates {
                                let (qd, qn) = bctx.eval(true, cm.context()?, &mut *qs)?;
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
                    *fallback = Some(c"a row of the ring has no matching dimension row");
                    return Ok(false);
                }
                if r < out_start {
                    continue;
                }
                let (rv_s, rn_s) = rows.row_mut(r);
                for &(j, es, len, byval) in &outs {
                    let (od, on) = bctx.eval(matched, cm.context()?, &mut *es)?;
                    let copied = if on { 0 } else { datum_copy(od, byval, len)?.0 };
                    rn_s[j] = on;
                    rv_s[j] = copied;
                }
            }
        }
        // The scan reads these row pointers until the result context is reset.
        for (dst, row) in opt_slice_mut(vals, n).iter_mut().zip(rows.vals.chunks_exact_mut(stride)) {
            *dst = row.as_mut_ptr();
        }
        for (dst, row) in opt_slice_mut(nulls, n).iter_mut().zip(rows.nulls.chunks_exact_mut(stride)) {
            *dst = row.as_mut_ptr();
        }
        let st = state_tail(css);
        st.vals = vals;
        st.nulls = nulls;
        st.nrows = n as i32;
        st.cap_rows = st.nrows;
        Ok(true)
    }
}
