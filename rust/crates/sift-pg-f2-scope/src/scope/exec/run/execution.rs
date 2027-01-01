use super::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput, CSiftScopeDimGroupExec};
use super::pg::{eval_expr, reset_expression_context, two_slot_op};
use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::dimension_filter::{DimGroupMeta, PkTableView};
use crate::f2::scope::exec::lookup_prep::LookupState;
use crate::scope::exec::run::abi::{CSiftScopeDimExec, CSiftScopeDimExt};
use crate::scope::exec::run::core::{bucket_ok, date_utc_bucket_safe};
use crate::scope::exec::run::dim_fetch::dim_input_datum;
use crate::scope::exec::run::pg::{
    PV_MAP_DIM, PV_MERGE_SORT, datum_copy, eq2_coll, f2s_pg_phase_visit, hash1_coll, list_int_pair,
};
use crate::scope::exec::views::SpecView;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::CScopeSpec;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

#[inline]
pub(crate) fn pg_scope_fclause_info(ex: &CSiftScopeDimExt, j: i32) -> (i64, bool) {
    unsafe {
        let code = if ex.fclause_code.is_null() { 0 } else { *ex.fclause_code.add(j as usize) };
        let missing = !ex.fclause_missing.is_null() && *ex.fclause_missing.add(j as usize);
        (code, missing)
    }
}

pub(crate) unsafe fn pg_scope_join_filter_match(
    sp: &CScopeSpec,
    dx: &CSiftScopeDimExec,
    ext: Option<&CSiftScopeDimExt>,
    idx: i32,
    v: i64,
) -> bool {
    let Some(ext) = ext else {
        return false;
    };
    unsafe {
        let spec = SpecView::new(sp);
        let Some(refs) = spec.lists().join_filters else { return false };
        let (jk, slot) = list_int_pair(refs, idx);
        let (djk, eje) = (&*dx.joins.add(jk as usize), &*ext.joins.add(jk as usize));
        if v == i64::MIN || !sorted_has_i64(opt_slice(djk.keys, djk.nkeys as usize), djk.nkeys, v) {
            return spec.dimensions().joins[jk as usize].left
                && !eje.filter_nulls.is_null()
                && *eje.filter_nulls.add(slot as usize);
        }
        let fk = *eje.filter_keys.add(slot as usize);
        let fnk = *eje.filter_nkeys.add(slot as usize);
        sorted_has_i64(opt_slice(fk, fnk as usize), fnk, v)
    }
}

#[inline]
pub(crate) fn pg_scope_phase_visit_map_dim() {
    f2s_pg_phase_visit(PV_MAP_DIM);
}

#[inline]
pub(crate) fn pg_scope_phase_visit_merge_sort() {
    f2s_pg_phase_visit(PV_MERGE_SORT);
}

#[inline]
pub(crate) fn pg_scope_work_mem_half() -> usize {
    unsafe { crate::c::sift_host_mem_budget_bytes(0, 1, 2) }
}

#[inline]
pub(crate) fn pg_scope_ext_w_cur(ext: Option<&CSiftScopeDimExt>) -> Option<&ScopeMonthWindowC> {
    ext.and_then(|e| unsafe { e.w_cur.as_ref() })
}

#[inline]
pub(crate) fn pg_scope_ext_lookup_ptr(ext: Option<&CSiftScopeDimExt>) -> Option<&LookupState> {
    ext.and_then(|e| unsafe { e.lookup.cast_const().as_ref() })
}

#[inline]
pub(crate) fn pg_scope_bucket_ok(sp: &CScopeSpec, grain: u32, bucket: i32) -> bool {
    unsafe { bucket_ok(sp, grain, bucket) }.unwrap_or(false)
}

#[inline]
pub(crate) fn pg_scope_date_utc_safe(grain: u32, bucket: i32) -> bool {
    unsafe { date_utc_bucket_safe(grain, bucket) }.unwrap_or(false)
}

pub(crate) unsafe fn pg_scope_pk_table_view(ext_p: &CSiftScopeDimExt, j: i32) -> Option<PkTableView<'_>> {
    let index = usize::try_from(j).ok()?;
    if ext_p.joins.is_null() {
        return None;
    }
    unsafe { PkTableView::from_join(&*ext_p.joins.add(index)) }
}

pub(crate) unsafe fn pg_scope_dim_group_meta(
    sp: &CScopeSpec,
    sc_p: &ScopeHandle,
    ext: Option<&CSiftScopeDimExt>,
    s: i32,
) -> DimGroupMeta {
    unsafe {
        let spec = SpecView::new(sp);
        let dims = spec.dimensions();
        let dg = &dims.groups[s as usize];
        let is_dict = sc_p.meta().dim_desc[dg.dim as usize].kind == 1;
        let left_join = dg.join >= 0 && dims.joins[dg.join as usize].left;
        let (null_val, null_isnull) =
            dimension_groups(ext, dims.groups.len()).get(s as usize).map_or((0, true), |g| (g.null_val, g.null_isnull));
        DimGroupMeta { dim: dg.dim, join: dg.join, attr: dg.attr, left_join, is_dict, null_val, null_isnull }
    }
}

pub(crate) unsafe fn pg_scope_dim_group_datum(
    sp_p: &CScopeSpec,
    sc: &ScopeHandle,
    s: i32,
    gkey: i64,
) -> Result<(Datum, bool), SiftError> {
    unsafe {
        let dg = &SpecView::new(sp_p).dimensions().groups[s as usize];
        dim_input_datum(sc, dg.dim, dg.r#type, gkey)
    }
}

pub(crate) unsafe fn dimension_groups(ext: Option<&CSiftScopeDimExt>, n: usize) -> &[CSiftScopeDimGroupExec] {
    ext.map_or(&[], |ex| unsafe { opt_slice(ex.groups, n) })
}

impl CSiftScopeDimGroupExec {
    pub(crate) unsafe fn hash_value(&self, value: Datum) -> Result<u32, SiftError> {
        unsafe { hash1_coll(&mut *self.hash, self.coll, value) }
    }

    pub(crate) unsafe fn equal(&self, a: Datum, b: Datum) -> Result<bool, SiftError> {
        unsafe { eq2_coll(&mut *self.eq, self.coll, a, b) }
    }
}

#[derive(Clone, Copy)]
pub(super) struct DerivedDim<'a> {
    expr: &'a CSiftScopeDerivedDim,
    pub group: &'a CSiftScopeDimGroupExec,
}

impl<'a> DerivedDim<'a> {
    pub(super) unsafe fn at(ext: &'a CSiftScopeDimExt, index: usize) -> Option<Self> {
        let group = unsafe { dimension_groups(Some(ext), index + 1) }.get(index)?;
        let expr = unsafe { opt_slice(ext.derived, index + 1) }.get(index)?;
        Some(Self { expr, group })
    }

    pub(super) fn evaluate(
        self,
        mut input: impl FnMut(&CSiftScopeDerivedInput) -> Result<Option<(Datum, bool)>, SiftError>,
    ) -> Result<(Datum, bool), SiftError> {
        let dd = self.expr;
        let slot = unsafe { dd.slot.as_mut() }.ok_or_else(|| SiftError::invariant("missing dimension slot"))?;
        let inputs = unsafe { opt_slice(dd.inputs, dd.ninputs.max(0) as usize) };
        unsafe { two_slot_op(slot, -1, 0, 0)? };
        for inp in inputs {
            let Some((value, null)) = input(inp)? else { return Ok((0, true)) };
            if !null {
                unsafe { two_slot_op(slot, inp.dim, 0, value as i64)? };
            }
        }
        unsafe { two_slot_op(slot, 0, 1, 0)? };
        let (mut result, null) = unsafe { eval_expr(&mut *dd.state, &*dd.ectx)? };
        if !null && !self.group.typbyval {
            result = unsafe { datum_copy(result, false, self.group.typlen)?.0 };
        }
        unsafe { reset_expression_context(dd.ectx.cast()) };
        Ok((result, null))
    }
}

pub unsafe fn eval_derived_dim(
    sc: &ScopeHandle,
    ext: &CSiftScopeDimExt,
    slot: usize,
    keys: &[i64],
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    inexact: &mut bool,
) -> Result<(Datum, bool), SiftError> {
    let dim = unsafe { DerivedDim::at(ext, slot) }.ok_or_else(|| SiftError::invariant("missing derived dimension"))?;
    let m = sc.meta();
    dim.evaluate(|inp| {
        let d = inp.dim as usize;
        let dv = keys[dim_slot[d] as usize];
        if u32::from(m.dim_desc[d].kind) == 1 && dv == sift_f2_agg::scope::merge_lookup::SIFT_SCOPE_DIM_DICT_UNSEEN {
            *inexact = true;
            return Ok(None);
        }
        unsafe { dim_input_datum(sc, inp.dim, inp.in_type, dv) }.map(Some)
    })
}

#[inline]
pub fn sorted_has_i64(ptr: &[i64], n: i32, key: i64) -> bool {
    if ptr.is_empty() || n <= 0 {
        return false;
    }
    ptr.binary_search(&key).is_ok()
}

pub(crate) use crate::scope::exec::run::lookup::*;
pub(crate) use crate::scope::exec::run::read::*;
