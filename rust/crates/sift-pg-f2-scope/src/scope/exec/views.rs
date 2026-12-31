//! A borrowed view over the arrays of `CScopeSpec`.

use core::ffi::c_int;
use core::ops::Deref;
use core::ptr;

use sift_abi::PgList;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_MAX, SAGG_MIN};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_agg_plan::plan::abi::scope::{
    CScopeDimFilter, CScopeDimGroup, CScopeDimJoin, CScopeListCubeFilter, CScopeLookupGroup, CScopeLookupJoin,
};

use crate::f2::scope::common::{ScopeAggDesc, ScopeDimFilterDesc, ScopeSpecInfo};
use crate::f2::scope::exec::lookup_prep::{LookupGroupSpec, LookupJoinSpec, SCOPE_LOOKUP_MAX_KEYS};
use crate::scope::exec::run::abi::{CSiftScopeDimExec, SCOPE_FCLAUSE_DIST_DIM};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeKeyGroup, CScopeSpec, SCOPE_LAYOUT_MEAS};

/// Borrowed safe view over a PostgreSQL `CScopeSpec` plan struct.
#[derive(Copy, Clone, Debug)]
pub struct ExecScopeSpecView<'a> {
    raw: &'a CScopeSpec,
}

pub type SpecView<'a> = ExecScopeSpecView<'a>;

/// PostgreSQL uses NIL for an absent list.
pub(crate) struct SpecLists<'a> {
    pub map_measures: Option<&'a PgList>,
    pub map_slots: Option<&'a PgList>,
    pub periods: Option<&'a PgList>,
    pub bands: Option<&'a PgList>,
    pub join_filters: Option<&'a PgList>,
    pub dimensions: Option<&'a PgList>,
    pub topk_exprs: Option<&'a PgList>,
    pub filter_values: Option<&'a PgList>,
}

impl<'a> ExecScopeSpecView<'a> {
    #[inline]
    pub const fn new(raw: &'a CScopeSpec) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn raw(&self) -> &'a CScopeSpec {
        self.raw
    }

    #[inline]
    pub fn cols(&self) -> &'a [c_int] {
        // SAFETY: `SpecView` contract guarantees `col` has `ncols` valid entries.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.col, self.raw.ncols.max(0) as usize) }
    }

    #[inline]
    pub fn aggs(&self) -> &'a [CSiftAggCall] {
        // SAFETY: `SpecView` contract guarantees `agg` has `naggs` valid entries.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.agg, self.raw.naggs.max(0) as usize) }
    }

    #[inline]
    pub fn dim_filters(&self) -> &'a [CScopeDimFilter] {
        // SAFETY: `SpecView` contract guarantees `dim_filters` has `ndim_filters` valid entries.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.dim_filters, self.raw.ndim_filters.max(0) as usize) }
    }

    #[inline]
    pub fn dim_groups(&self) -> &'a [CScopeDimGroup] {
        // SAFETY: `SpecView` contract guarantees `dim_groups` has `ngroup_dims` valid entries.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.dim_groups, self.raw.ngroup_dims.max(0) as usize) }
    }

    #[inline]
    pub fn dim_joins(&self) -> &'a [CScopeDimJoin] {
        // SAFETY: `SpecView` contract guarantees `dim_joins` has `ndim_joins` valid entries.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.dim_joins, self.raw.ndim_joins.max(0) as usize) }
    }

    #[inline]
    pub fn lookup_joins(&self) -> &'a [CScopeLookupJoin] {
        // SAFETY: `SpecView` contract guarantees `lookups` has `nlookups` valid entries.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.lookups, self.raw.nlookups.max(0) as usize) }
    }

    #[inline]
    pub fn lookup_groups(&self) -> &'a [CScopeLookupGroup] {
        // SAFETY: `SpecView` contract guarantees `lookup_groups` has `nlookup_groups` valid entries.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.lookup_groups, self.raw.nlookup_groups.max(0) as usize) }
    }

    #[inline]
    pub fn key_rel_groups(&self) -> &'a [CScopeKeyGroup] {
        // SAFETY: a spec has `nkey_rel_groups` groups.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.key_rel_groups, self.raw.nkey_rel_groups.max(0) as usize) }
    }

    pub fn topk_dims(&self) -> &'a [super::run::abi::CScopeTopkDim] {
        unsafe { sift_pg_base::guard::opt_slice(self.raw.topk_dims, self.raw.ntopk_dims.max(0) as usize) }
    }

    pub(crate) unsafe fn lists(&self) -> SpecLists<'a> {
        let s = self.raw;
        SpecLists {
            map_measures: unsafe { s.map_meas.as_ref() },
            map_slots: unsafe { s.map_slot_vals.as_ref() },
            periods: unsafe { s.period_labels.as_ref() },
            bands: unsafe { s.bin_band_vals.as_ref() },
            join_filters: unsafe { s.join_filter_refs.as_ref() },
            dimensions: unsafe { s.dim_strs.as_ref() },
            topk_exprs: unsafe { s.topk_dim_exprs.as_ref() },
            filter_values: unsafe { s.lc_filter_vals.as_ref() },
        }
    }

    #[inline]
    pub fn lc_filters(&self) -> &'a [CScopeListCubeFilter] {
        let n = usize::from(self.raw.lc_nfilters).min(self.raw.lc_filters.len());
        &self.raw.lc_filters[..n]
    }

    #[inline]
    pub fn lc_group_strs(&self) -> &'a [u8] {
        let n = usize::from(self.raw.lc_ngroup_strs).min(self.raw.lc_group_str.len());
        &self.raw.lc_group_str[..n]
    }

    #[inline]
    pub fn agg_desc(&self, j: usize) -> Option<ScopeAggDesc> {
        let a = self.aggs().get(j)?;
        Some(ScopeAggDesc {
            kind: a.kind,
            fclause: a.fclause,
            attno: a.arg.attno,
            restype: a.restype,
            arg_typid: a.arg.typid,
            arg_scale: a.arg.scale,
            is_map: self.raw.map_each && j < 32 && ((self.raw.map_agg_mask >> (j as u32)) & 1) != 0,
        })
    }

    pub fn agg_descs(&self) -> Vec<ScopeAggDesc> {
        let aggs = self.aggs();
        let mut out = Vec::with_capacity(aggs.len());
        for j in 0..aggs.len() {
            if let Some(ad) = self.agg_desc(j) {
                out.push(ad);
            }
        }
        out
    }

    pub fn lookup_join_spec(&self, k: usize) -> Option<LookupJoinSpec> {
        let lk = self.lookup_joins().get(k)?;
        let mut out = LookupJoinSpec { nkeys: lk.nkeys, nout: lk.nout, left: lk.left, ..LookupJoinSpec::default() };
        for j in 0..(lk.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS) {
            out.key_kind[j] = lk.keys[j].kind;
            out.key_dim[j] = lk.keys[j].dim;
            out.key_coll[j] = lk.keys[j].coll;
        }
        Some(out)
    }

    pub fn lookup_group_spec(&self, s: usize) -> Option<LookupGroupSpec> {
        let lg = self.lookup_groups().get(s)?;
        Some(LookupGroupSpec {
            lookup: lg.lookup,
            attr: lg.attr,
            is_key: lg.is_key,
            has_map_key: lg.has_map_key,
            typid: lg.r#type,
            coll: lg.coll,
        })
    }

    pub fn dim_filter_desc(
        &self,
        sc: &ScopeHandle,
        dx: Option<&CSiftScopeDimExec>,
        f: usize,
    ) -> Option<ScopeDimFilterDesc> {
        const SDFLT_JOIN_KEYS: u8 = 4;
        let flt = self.dim_filters().get(f)?;
        let dx = dx?;
        // SAFETY: `dx.filters` is allocated with `ndim_filters` entries when non-null.
        let fe = unsafe { sift_pg_base::guard::opt_slice(dx.filters, self.raw.ndim_filters.max(0) as usize).get(f) }?;
        let (jkeys, jnkeys) = if flt.op == SDFLT_JOIN_KEYS && !dx.joins.is_null() && flt.ival >= 0 {
            // SAFETY: `flt.ival` is a validated join index into `dx.joins`.
            let jk = unsafe { &*dx.joins.add(flt.ival as usize) };
            (jk.keys.cast_const(), jk.nkeys)
        } else {
            (ptr::null(), 0)
        };
        let kind = sc.meta().dim_desc.get(flt.dim as usize).map_or(0, |d| u32::from(d.kind));
        Some(ScopeDimFilterDesc {
            dim: flt.dim,
            op: flt.op,
            neg: flt.neg != 0,
            ival: flt.ival,
            kind,
            str_code: fe.str_code,
            str_missing: fe.str_missing,
            join_keys: jkeys,
            join_nkeys: jnkeys,
            set_ptr: ptr::addr_of!(fe.set),
        })
    }

    #[inline]
    pub fn is_scalar(&self) -> bool {
        let sp = self.raw;
        !sp.topk
            && !sp.by_key
            && !sp.by_member
            && !sp.by_month
            && !sp.grouped_const
            && sp.nmap_groups == 0
            && sp.ngroup_dims == 0
            && sp.nkey_rel_groups == 0
            && sp.nlookup_key_groups == 0
            && sp.nbin_bands == 0
    }

    pub fn has_agg_kind(&self, distinct: bool) -> bool {
        self.aggs().iter().any(|a| {
            if distinct {
                a.kind == SAGG_COUNT_DISTINCT && a.fclause != SCOPE_FCLAUSE_DIST_DIM
            } else {
                a.kind == SAGG_MIN || a.kind == SAGG_MAX
            }
        })
    }

    pub fn has_member_lookup(&self) -> bool {
        for lk in self.lookup_joins() {
            for j in 0..(lk.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS) {
                if lk.keys[j].kind == sift_f2_agg::scope::merge_lookup::SCOPE_LKEY_MEMBER {
                    return true;
                }
            }
        }
        false
    }

    pub fn spec_info(&self, sc: Option<&ScopeHandle>) -> ScopeSpecInfo {
        let sp = self.raw;
        let mut out = ScopeSpecInfo {
            ncols: sp.ncols,
            naggs: sp.naggs,
            ngroup_dims: sp.ngroup_dims,
            ngroup_key_dims: sp.ngroup_key_dims,
            ndim_filters: sp.ndim_filters,
            nlookups: sp.nlookups,
            nlookup_groups: sp.nlookup_groups,
            nlookup_key_groups: sp.nlookup_key_groups,
            nmap_groups: sp.nmap_groups,
            nmap_active: sp.nmap_active,
            nbin_bands: sp.nbin_bands,
            bin_band_meas: sp.bin_band_meas,
            nkey_rel_groups: sp.nkey_rel_groups,
            use_rollup: sp.use_rollup,
            excl_col: sp.excl_col,
            dim_mask: sp.dim_mask,
            map_agg_mask: sp.map_agg_mask,
            time_type: sp.time_type,
            key_type: sp.key_type,
            by_key: sp.by_key,
            by_member: sp.by_member,
            by_month: sp.by_month,
            month_utc: sp.month_utc,
            month_zoned: sp.month_zoned,
            month_shifted: sp.month_shifted,
            shift_months: sp.shift_months,
            grouped_const: sp.grouped_const,
            has_dim_usage: sp.has_dim_usage,
            map_each: sp.map_each,
            map_distinct_id: sp.map_distinct_id,
            keys_bound: sp.key_given || sp.key_rel,
            keys_listed: sp.key_array || sp.key_rel,
            has_member_lookup: self.has_member_lookup(),
            list_cube: sp.list_cube,
            topk: sp.topk,
            has_member_cover_any: sp.has_member_cover || sp.has_member_rel || sp.has_cover_probe,
            nperiods: sp.nperiods,
            nlo: sp.nlo,
            nhi: sp.nhi,
            ..ScopeSpecInfo::default()
        };
        out.map_slots[..SCOPE_LAYOUT_MEAS].copy_from_slice(&sp.map_slots);
        if let Some(m) = sc.map(ScopeHandle::meta) {
            for d in 0..SIFT_SCOPE_DIMS_CAP {
                out.dim_kinds[d] = u32::from(m.dim_desc[d].kind);
            }
        }
        out
    }
}

impl Deref for ExecScopeSpecView<'_> {
    type Target = CScopeSpec;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.raw
    }
}
