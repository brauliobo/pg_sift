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

#[derive(Default)]
pub(crate) struct DimInputs<'a> {
    pub(crate) present: bool,
    codes: &'a [i64],
    missing: &'a [bool],
    joins: &'a [super::abi::CSiftScopeJoinExt],
    groups: &'a [CSiftScopeDimGroupExec],
    derived: &'a [CSiftScopeDerivedDim],
}

impl<'a> DimInputs<'a> {
    /// # Safety
    /// The arrays prepared for this plan must remain live and unchanged during emission.
    pub(crate) unsafe fn new(sp: &CScopeSpec, ext: Option<&'a CSiftScopeDimExt>) -> Self {
        let Some(ex) = ext else { return Self::default() };
        let naggs = sp.naggs.max(0) as usize;
        let ngroups = sp.ngroup_dims.max(0) as usize;
        Self {
            present: true,
            codes: unsafe { opt_slice(ex.fclause_code, naggs) },
            missing: unsafe { opt_slice(ex.fclause_missing, naggs) },
            joins: unsafe { opt_slice(ex.joins, sp.ndim_joins.max(0) as usize) },
            groups: unsafe { opt_slice(ex.groups, ngroups) },
            derived: unsafe { opt_slice(ex.derived, ngroups) },
        }
    }

    pub(crate) fn clause(&self, j: usize) -> (i64, bool) {
        (self.codes.get(j).copied().unwrap_or(0), self.missing.get(j).copied().unwrap_or(false))
    }

    pub(crate) fn group_meta(&self, sp: &CScopeSpec, sc: &ScopeHandle, index: usize) -> DimGroupMeta<'a> {
        let dims = SpecView::new(sp).dimensions();
        let dg = &dims.groups[index];
        let is_dict = sc.meta().dim_desc[dg.dim as usize].kind == 1;
        let left_join = dg.join >= 0 && dims.joins[dg.join as usize].left;
        let (null_val, null_isnull) = self.groups.get(index).map_or((0, true), |g| (g.null_val, g.null_isnull));
        let table = self.joins.get(dg.join as usize).and_then(|join| unsafe { PkTableView::from_join(join) });

        DimGroupMeta { table, dim: dg.dim, join: dg.join, attr: dg.attr, left_join, is_dict, null_val, null_isnull }
    }

    pub(crate) fn derived(&self, index: usize) -> Option<DerivedDim<'a>> {
        Some(DerivedDim { group: self.groups.get(index)?, expr: self.derived.get(index)? })
    }
}

pub(crate) unsafe fn pg_scope_join_filter_match(
    sp: &CScopeSpec,
    dx: &CSiftScopeDimExec,
    inputs: &DimInputs<'_>,
    idx: i32,
    v: i64,
) -> bool {
    if !inputs.present {
        return false;
    }
    let spec = SpecView::new(sp);
    let Some(refs) = (unsafe { spec.lists() }).join_filters else { return false };
    let (jk, slot) = unsafe { list_int_pair(refs, idx) };
    let (j, slot) = (jk as usize, slot as usize);
    let joins = spec.dimensions().joins;
    let keys = unsafe { opt_slice(dx.joins, joins.len()) };
    let (Some(join), Some(ext), Some(plan)) = (keys.get(j), inputs.joins.get(j), joins.get(j)) else {
        return false;
    };
    let n = plan.nfilters.max(0) as usize;
    let members = unsafe { opt_slice(join.keys, join.nkeys.max(0) as usize) };
    if v == i64::MIN || members.binary_search(&v).is_err() {
        return plan.left && unsafe { opt_slice(ext.filter_nulls, n) }.get(slot) == Some(&true);
    }
    let filters = unsafe { opt_slice(ext.filter_keys, n) };
    let lengths = unsafe { opt_slice(ext.filter_nkeys, n) };
    let Some((&ptr, &len)) = filters.get(slot).zip(lengths.get(slot)) else { return false };
    unsafe { opt_slice(ptr, len.max(0) as usize) }.binary_search(&v).is_ok()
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
pub(crate) struct DerivedDim<'a> {
    expr: &'a CSiftScopeDerivedDim,
    pub group: &'a CSiftScopeDimGroupExec,
}

impl<'a> DerivedDim<'a> {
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

pub(crate) unsafe fn eval_derived_dim(
    sc: &ScopeHandle,
    dim: DerivedDim<'_>,
    keys: &[i64],
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    inexact: &mut bool,
) -> Result<(Datum, bool), SiftError> {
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

pub(crate) use crate::scope::exec::run::lookup::*;
pub(crate) use crate::scope::exec::run::read::*;
