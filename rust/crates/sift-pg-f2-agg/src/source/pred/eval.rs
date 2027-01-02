use super::*;
use crate::common::pg_f8_cmp;
use crate::map::month_day::pred_is_bound as col_pred_is_bound;
use crate::preagg::core::views::{ColViewRef, PredSetView, PredView};
use crate::source::predicate_sets::{
    CSiftArrQuery, SIFT_LIKE_NO, SIFT_LIKE_YES, iin_set_new_in, sift_f2_arr_match, sift_f2_iin_set_free,
    sift_f2_iin_test, sift_f2_iprefix_test,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred};
pub unsafe fn sift_f2_collation_undecided(p: *const SiftColPred) -> bool {
    unsafe {
        if p.is_null() {
            return false;
        }
        let pr = &*p;
        if pr.collid == 0 {
            return false;
        }
        !run_pg_res(false, || collation_deterministic(pr.collid))
            || (col_pred_is_bound(pr.op) && !sift_f2e_pg_collate_is_c(pr.collid))
    }
}
pub fn sift_f2_leaf_type(d: &SiftColDef) -> u8 {
    let dr = d;
    if dr.store == SIFT_COLS_STR {
        SIFT_COLTAG_STRING
    } else if dr.col_type == SIFT_COLT_BOOL {
        SIFT_COLTAG_BOOLEAN
    } else {
        SIFT_COLTAG_NUMBER
    }
}
fn leaf_kind(d: &SiftColDef) -> LeafKind {
    LeafKind { json_tag: sift_f2_leaf_type(d), numeric: d.col_type == SIFT_COLT_NUMERIC }
}
fn str_verdict_in(ps: Option<PredSetView<'_>>, pr: PredView<'_>, bytes: &[u8]) -> Result<u32, sift_host::SiftError> {
    Ok(unsafe {
        match pr.op {
            SIFT_COL_CMP_IPREFIX | SIFT_COL_CMP_IEQ => {
                let (v0, v1) = (&*pr.vals, &*pr.vals.add(1));
                let pat = sift_pg_base::guard::opt_slice(v0.v.s.cast::<u8>(), v0.len as usize);
                sift_f2_iprefix_test(bytes, pat, pr.op == SIFT_COL_CMP_IEQ, v1.v.i != 0)
            }
            SIFT_COL_CMP_IIN => {
                let (s, len) = (bytes.as_ptr().cast(), bytes.len() as u32);
                if let Some(mut psr) = ps {
                    if psr.iin.is_null() {
                        psr.iin = ptr::from_mut(iin_set_new_in(psr.cx.as_ref(), Some(pr))?);
                    }
                    sift_f2_iin_test(psr.iin.as_ref(), s, len)
                } else {
                    let set = ptr::from_mut(iin_set_new_in(None, Some(pr))?);
                    let v = sift_f2_iin_test(set.as_ref(), s, len);
                    sift_f2_iin_set_free(set);
                    v
                }
            }
            SIFT_COL_CMP_ARR_OVERLAP | SIFT_COL_CMP_ARR_CONTAINS => {
                let aq = (*pr.vals).v.s.cast_mut().cast::<CSiftArrQuery>();
                sift_f2_arr_match(aq, bytes.as_ptr(), bytes.len() as u32, pr.op == SIFT_COL_CMP_ARR_CONTAINS)
            }
            _ => {
                if sift_f2_str_pred_in(ps, Some(pr), bytes)? {
                    SIFT_LIKE_YES
                } else {
                    SIFT_LIKE_NO
                }
            }
        }
    })
}
pub unsafe fn sift_f2_str_verdict(p: *const SiftColPred, s: *const c_char, len: u32) -> u32 {
    unsafe {
        let Some(pr) = p.as_ref() else {
            return SIFT_LIKE_NO;
        };
        let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize);
        sift_pg_base::pg::error::callback_result(str_verdict_in(None, PredView::new(pr), bytes))
    }
}
#[inline]
unsafe fn col_def_net_lane(d: *const SiftColDef) -> bool {
    unsafe {
        let dr = &*d;
        if dr.lane == 0 || (dr.flags & SIFT_COLD_SHAPE) == 0 {
            return false;
        }
        let head = &*d.sub(usize::from(dr.lane));
        head.shape() == SIFT_COL_SHAPE_INET
    }
}
#[inline]
const fn col_def_array_image(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA
        && d.lane == 0
        && (d.flags & (SIFT_COLD_SHAPE | SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY)) == 0
}
#[inline]
const fn f2_card_lane(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA && d.lane == 1 && (d.flags & SIFT_COLD_SHAPE) == 0
}
fn ext_decided(d: &SiftColDef, p: &SiftColPred) -> Result<bool, SiftError> {
    unsafe {
        if p.op == SIFT_COL_CMP_ARR_OVERLAP || p.op == SIFT_COL_CMP_ARR_CONTAINS {
            if !col_def_array_image(d) {
                return Ok(false);
            }
            return Ok(p.collid == 0 || collation_deterministic(p.collid)?);
        }
        if p.op == SIFT_COL_CMP_IIN {
            if d.store != SIFT_COLS_STR || d.lanes > 1 || d.lane != 0 {
                return Ok(false);
            }
            if p.collid != 0 {
                let ok = collation_deterministic(p.collid)? && collation_ascii_lower(p.collid)?;
                if !ok {
                    return Ok(false);
                }
            }
            if p.nvals > 0 && !p.vals.is_null() {
                let vals = sift_pg_base::guard::opt_slice(p.vals, p.nvals as usize);
                for vj in vals {
                    if !vj.isnull && vj.len > 0 {
                        if sift_like_has_high(vj.v.s.cast::<u8>(), vj.len as usize) {
                            return Ok(false);
                        }
                    }
                }
            }
            return Ok(true);
        }
        if d.store != SIFT_COLS_STR || d.lanes > 1 || d.lane != 0 || p.collid == 0 {
            return Ok(false);
        }
        Ok(collation_deterministic(p.collid)?
            && collation_ascii_lower(p.collid)?
            && !sift_like_has_high((*p.vals).v.s.cast::<u8>(), (*p.vals).len as usize))
    }
}
fn icontains_undecided(p: &SiftColPred) -> Result<bool, SiftError> {
    unsafe {
        if p.collid == 0 || !collation_deterministic(p.collid)? {
            return Ok(true);
        }
        if ctype_is_c(p.collid)? {
            return Ok(false);
        }
        Ok(!collation_ascii_lower(p.collid)? || sift_like_has_high((*p.vals).v.s.cast::<u8>(), (*p.vals).len as usize))
    }
}
pub unsafe fn sift_f2_undecided(d: *const SiftColDef, p: *const SiftColPred) -> bool {
    unsafe {
        if d.is_null() || p.is_null() {
            return true;
        }
        if col_def_net_lane(d) {
            return false;
        }
        let (dr, pr) = (&*d, &*p);
        if pr.op >= SIFT_COL_CMP_IPREFIX {
            return run_pg_res(false, || Ok(!ext_decided(dr, pr)?));
        }
        if dr.col_type == SIFT_COLT_OTHER {
            return pr.op != SIFT_COL_CMP_ISNULL && pr.op != SIFT_COL_CMP_NOTNULL;
        }
        if dr.lanes > 1
            || (dr.lane > 0 && !f2_card_lane(dr))
            || (dr.flags & SIFT_COLD_LOSSY) != 0
            || dr.col_type == SIFT_COLT_VARLENA
            || dr.col_type == SIFT_COLT_TIMETZ
            || pr.op == SIFT_COL_CMP_SHAPE
        {
            return true;
        }
        if pr.op == SIFT_COL_CMP_ICONTAINS {
            if run_pg_res(false, || icontains_undecided(pr)) {
                return true;
            }
        }
        if dr.store == SIFT_COLS_STR {
            if sift_f2_collation_undecided(p) {
                return true;
            }
        }
        false
    }
}
fn lane_row(pr: PredView<'_>, cv: ColViewRef<'_>, r: usize) -> u32 {
    unsafe {
        if *cv.isnull.add(r) {
            if !cv.tag.is_null() {
                if *cv.tag.add(r) != 0 {
                    return V_MAYBE;
                }
            }
            return V_NO;
        }
        if pr.op == SIFT_COL_CMP_NOTNULL {
            return V_YES;
        }
        let rv = *cv.i.add(r);
        if pr.op == SIFT_COL_CMP_IN {
            return if sift_f2_in_i64(None, Some(pr.raw()), rv) { V_YES } else { V_NO };
        }
        compare_verdict(pr.op, rv.cmp(&(*pr.vals).v.i))
    }
}
unsafe fn shape_row(p: PredView<'_>, cv: *const CColView, r: usize) -> u32 {
    unsafe {
        let t = (*p.vals).v.s.cast::<CSiftColWTest>();
        let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
        let mut npred: [c_int; 2] = [0; 2];
        let nalt = (crate::host().sift_colw_alts)(t.cast(), alt.as_mut_ptr().cast(), npred.as_mut_ptr());
        for a in 0..nalt.max(0) as usize {
            let np = npred[a].max(0) as usize;
            if sift_pg_base::guard::opt_slice(alt[a], np).iter().all(|pk| {
                let lane_cv = ColViewRef::new(&*cv.offset((pk.col - p.col) as isize));
                lane_row(PredView::new(pk), lane_cv, r) != V_NO
            }) {
                return V_MAYBE;
            }
        }
        if nalt > 0 || (*t).verdict == SIFT_COLW_NONE as u32 { V_NO } else { V_MAYBE }
    }
}
fn str_row(
    pr: PredView<'_>,
    ps: Option<PredSetView<'_>>,
    cv: ColViewRef<'_>,
    r: usize,
) -> Result<u32, sift_host::SiftError> {
    Ok(unsafe {
        let wide = !cv.tag.is_null() && *cv.tag.add(r) == SIFT_COLTAG_WIDE_BLOB;
        let (s, len) = if !cv.dcode.is_null() {
            let code = (*cv.dcode.add(r)) as usize;
            let dict = &*cv.dict;
            let (start, end) = (*dict.off.add(code), *dict.off.add(code + 1));
            (dict.bytes.add(start as usize), end - start)
        } else if wide {
            let raw = *cv.s.add(r);
            let mut vlen = 0u32;
            let data = sift_f2e_pg_varlena_bytes(raw, &mut vlen);
            (data, vlen)
        } else {
            (*cv.s.add(r), *cv.slen.add(r))
        };
        let op = pr.op;
        if op == SIFT_COL_CMP_IN || op == SIFT_COL_CMP_NOTIN {
            let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize);
            return Ok(if sift_f2_str_pred_in(ps, Some(pr), bytes)? { V_YES } else { V_NO });
        }
        str_verdict_in(ps, pr, sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize))?
    })
}
pub unsafe fn sift_f2_pred_row(
    d: *const SiftColDef,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const CColView,
    r: c_int,
) -> Result<u32, sift_host::SiftError> {
    Ok(unsafe {
        if d.is_null() || p.is_null() || cv.is_null() || r < 0 {
            return Ok(V_MAYBE);
        }
        let idx = r as usize;
        let (dr, pr, cvr) = (&*d, &*p, &*cv);
        if pr.op == SIFT_COL_CMP_KEY_EXISTS {
            return Ok(if *cvr.keyp.add(idx) { V_YES } else { V_NO });
        }
        let isnull = *cvr.isnull.add(idx);
        let tag = if cvr.tag.is_null() { 0 } else { *cvr.tag.add(idx) };
        let cell = Cell { isnull, tag };
        if pr.op == SIFT_COL_CMP_JSON_TYPE {
            return Ok(cell.json_type_in(leaf_kind(dr), (*pr.vals).v.i).code());
        }
        let nulls = NullTest { op: pr.op, unheld_passes: pr.exc_pass };
        if let Some(verdict) = nulls.verdict(leaf_kind(dr), cell) {
            return Ok(verdict.code());
        }
        if pr.op == SIFT_COL_CMP_SHAPE {
            return Ok(shape_row(PredView::new(pr), cv, idx));
        }
        if sift_f2_undecided(d, p) {
            return Ok(V_MAYBE);
        }
        if cvr.kind == SIFT_CELL_STR {
            return Ok(str_row(
                PredView::new(pr),
                ps.as_mut().map(|s| PredSetView::new(s)),
                ColViewRef::new(cvr),
                idx,
            )?);
        }
        if pr.op == SIFT_COL_CMP_IN || pr.op == SIFT_COL_CMP_NOTIN {
            let ps_view = ps.as_mut().map(|s| PredSetView::new(s));
            let hit = if cvr.kind == SIFT_CELL_INT {
                pred_in_i64_inner(ps_view, PredView::new(pr), *cvr.i.add(idx))?
            } else {
                sift_f2_in_f8(ps_view, Some(PredView::new(pr)), *cvr.f.add(idx))?
            };
            return Ok(if hit == (pr.op == SIFT_COL_CMP_IN) { V_YES } else { V_NO });
        }
        let ord = if cvr.kind == SIFT_CELL_INT {
            (*cvr.i.add(idx)).cmp(&(*pr.vals).v.i)
        } else {
            pg_f8_cmp(*cvr.f.add(idx), (*pr.vals).v.f).cmp(&0)
        };
        compare_verdict(pr.op, ord)
    })
}
pub unsafe fn sift_f2_pred_int_refuse(
    d: *const SiftColDef,
    p: *const SiftColPred,
    cv: *const CColView,
    n: c_int,
    sel: *mut u64,
) -> bool {
    unsafe {
        if d.is_null() || p.is_null() || cv.is_null() || sel.is_null() {
            return false;
        }
        let (pr, cvr) = (&*p, &*cv);
        let Some(cmp) = Compare::from_op(pr.op) else {
            return false;
        };
        if cvr.kind != SIFT_CELL_INT || !cvr.tag.is_null() || sift_f2_undecided(d, p) {
            return false;
        }
        let rows = opt_slice_mut(sel, (n.max(0) as usize).div_ceil(64));
        retain_ints(rows, cmp, (*pr.vals).v.i, |r| (!*cvr.isnull.add(r)).then(|| *cvr.i.add(r)));
        true
    }
}
pub unsafe fn sift_f2_pred_refuse(
    d: *const SiftColDef,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const CColView,
    n: c_int,
    sel: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if sel.is_null() || sift_f2_pred_int_refuse(d, p, cv, n, sel) {
            return Ok(());
        }
        let rows = opt_slice_mut(sel, (n.max(0) as usize).div_ceil(64));
        let mut result = Ok(());
        retain_rows(rows, |r| {
            if result.is_err() {
                return true;
            }
            match sift_f2_pred_row(d, p, ps, cv, r as c_int) {
                Ok(v) => v != V_NO,
                Err(e) => {
                    result = Err(e);
                    true
                }
            }
        });
        result
    }
}
pub unsafe extern "C" fn sift_f2_net_lane_preds(defs: *const SiftColDef, preds: *mut SiftColPred, n: c_int) -> c_int {
    unsafe {
        if defs.is_null() || preds.is_null() || n <= 0 {
            return n;
        }
        let mut out = n;
        for i in 0..n as usize {
            let pi = &*preds.add(i);
            if pi.op != SIFT_COL_CMP_SHAPE {
                continue;
            }
            let def = &*defs.add(pi.col as usize);
            if def.shape() != SIFT_COL_SHAPE_INET {
                continue;
            }
            let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
            let mut npred: [c_int; 2] = [0; 2];
            let wt = (*pi.vals).v.s.cast::<CSiftColWTest>();
            if (crate::host().sift_colw_alts)(wt.cast(), alt.as_mut_ptr().cast(), npred.as_mut_ptr()) != 1 {
                continue;
            }
            let add = npred[0].max(0) as usize;
            if add > 0 && !alt[0].is_null() {
                sift_pg_base::guard::copy_opt(alt[0], preds.add(out as usize), add);
                out += add as i32;
            }
        }
        out
    }
}
