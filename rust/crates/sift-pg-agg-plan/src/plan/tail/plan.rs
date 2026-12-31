use crate::plan::abi::ir::guard_or;
use crate::plan::abi::star::SIFT_STAR_MAX_PAY;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, CSiftAggXDim, SIFT_AGG_MAX_FCOLS, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::McxtOps;
use sift_planner::plan_tail::{
    DimKeyId, plan_date_shift_keys, plan_dim_wide_ref_slot, relkind_notnull_eligible, upsert_bounded_slot,
    upsert_dim_key_slot, upsert_unbinned_col_key,
};
/// Appends the keys a shifted date needs, and says which: the base column, the shift column.
///
/// # Safety
/// The current memory context must live for as long as `spec`.
pub unsafe fn place_date_shift_keys(
    spec: &mut CSiftAggSpec,
    base: &CSiftAggCol,
    has_base: bool,
    shift: Option<&CSiftAggCol>,
    has_shift_var: bool,
) -> Result<Option<(bool, bool)>, SiftError> {
    let (derive, src) = shift.map_or((0, 0), |s| (s.derive, s.src));
    let Some(plan) = plan_date_shift_keys(
        spec.keys.len(),
        SIFT_AGG_MAX_KEYS,
        base.derive,
        base.typid,
        has_base,
        shift.is_some(),
        derive,
        src,
        has_shift_var,
    ) else {
        return Ok(None);
    };
    // SAFETY: the caller keeps the current context for as long as the spec.
    unsafe {
        let planner = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut());
        if plan.append_base {
            spec.keys.push(planner, *base)?;
        }
        if let Some(shift) = shift.filter(|_| plan.append_shift) {
            spec.keys.push(planner, *shift)?;
        }
    }
    Ok(Some((plan.append_base, plan.append_shift)))
}
pub fn upsert_fcol_rs(sp: &mut CSiftAggSpec, c: &CSiftAggCol) -> c_int {
    if sp.nfcols < 0 || (sp.nfcols as usize) > SIFT_AGG_MAX_FCOLS {
        return 0;
    }
    let n = sp.nfcols as usize;
    let existing = sp.fcol[..n].iter().position(|f| col_same(f, c));
    let Some((idx, is_new)) = upsert_bounded_slot(n, SIFT_AGG_MAX_FCOLS, existing) else {
        return 0;
    };
    sp.fcol[idx] = *c;
    if is_new {
        sp.nfcols = (idx + 1) as i32;
    }
    (idx + 1) as i32
}
#[inline]
fn commit_spec_key_slot(
    sp: &mut CSiftAggSpec,
    c: &CSiftAggCol,
    plan: Option<(usize, bool)>,
) -> Result<c_int, SiftError> {
    let Some((idx, is_new)) = plan else {
        return Ok(-1);
    };
    if is_new {
        // SAFETY: the planner's context, current while it plans, outlives the spec.
        unsafe { sp.keys.push(sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()), *c) }?;
    }
    Ok(idx as i32)
}
pub fn rows_upsert_dim_key_rs(sp: &mut CSiftAggSpec, c: &CSiftAggCol) -> Result<c_int, SiftError> {
    if sp.keys.len() > SIFT_AGG_MAX_KEYS {
        return Ok(-1);
    }
    let n = sp.keys.len();
    let mut ids = [DimKeyId { src: 0, dim: 0, slot: 0, attno: 0 }; SIFT_AGG_MAX_KEYS];
    for (i, slot) in ids.iter_mut().enumerate().take(n) {
        *slot = dim_key_id(&sp.keys[i]);
    }
    let plan = upsert_dim_key_slot(&ids[..n], SIFT_AGG_MAX_KEYS, dim_key_id(c));
    commit_spec_key_slot(sp, c, plan)
}
pub fn rows_upsert_col_key_rs(sp: &mut CSiftAggSpec, c: &CSiftAggCol, allow_insert: bool) -> Result<c_int, SiftError> {
    if sp.keys.len() > SIFT_AGG_MAX_KEYS || sp.nbins < 0 || (sp.nbins as usize) > SIFT_AGG_MAX_KEYS {
        return Ok(-1);
    }
    let (n, nb) = (sp.keys.len(), sp.nbins as usize);
    let mut binned = [0i32; SIFT_AGG_MAX_KEYS];
    for (i, dst) in binned.iter_mut().enumerate().take(nb) {
        *dst = sp.bin[i].key;
    }
    let plan = upsert_unbinned_col_key(n, SIFT_AGG_MAX_KEYS, &binned[..nb], allow_insert, |k| col_same(&sp.keys[k], c));
    commit_spec_key_slot(sp, c, plan)
}
pub fn rows_dim_wide_ref_slot_rs(d: &mut CSiftAggXDim, varattno: i16, typlen: i16, is_new_out: &mut bool) -> c_int {
    if d.nkeys < 0 || (d.nkeys as usize) > SIFT_STAR_MAX_KEYS || d.npay < 0 || (d.npay as usize) > SIFT_STAR_MAX_PAY {
        return -1;
    }
    let nk = d.nkeys as usize;
    let np = d.npay as usize;
    let mut kcols = [(0i16, 0u32); SIFT_STAR_MAX_KEYS];
    for (i, dst) in kcols.iter_mut().enumerate().take(nk) {
        *dst = (d.kcol[i], d.kvarno[i]);
    }
    let mut pcols = [(0i16, 0u32); SIFT_STAR_MAX_PAY];
    for (i, dst) in pcols.iter_mut().enumerate().take(np) {
        *dst = (d.pcol[i], d.pvarno[i]);
    }
    let Some((slot, is_new)) =
        plan_dim_wide_ref_slot(varattno, typlen, &kcols[..nk], &pcols[..np], d.prow_ref, SIFT_STAR_MAX_PAY)
    else {
        return -1;
    };
    if is_new {
        d.pcol[slot] = 0;
        d.ptype[slot] = INT8OID;
        d.pvarno[slot] = 0;
        d.pres[slot] = 0;
        d.prow_ref |= 1u32 << slot;
        d.npay = (slot + 1) as i32;
    }
    *is_new_out = is_new;
    slot as i32
}
fn col_same(a: &CSiftAggCol, b: &CSiftAggCol) -> bool {
    a.attno == b.attno
        && a.typid == b.typid
        && a.jleaf == b.jleaf
        && a.jmember == b.jmember
        && a.jtype == b.jtype
        && a.jsonb_cast == b.jsonb_cast
        && a.jint == b.jint
        && a.src == b.src
        && a.dim == b.dim
        && a.slot == b.slot
        && a.derive == b.derive
}
pub fn sift_rs_pt_notnull_relkind_ok(relkind: c_char, catt: i16) -> bool {
    guard_or(false, || relkind_notnull_eligible(relkind as u8, catt))
}
fn dim_key_id(c: &CSiftAggCol) -> DimKeyId {
    DimKeyId { src: c.src, dim: c.dim, slot: c.slot, attno: c.attno }
}
