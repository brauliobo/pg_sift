//! A borrowed view over the arrays of `CScopeSpec`.

use core::ffi::c_int;
use core::ops::Deref;
use sift_f2_agg::scope::merge_lookup::SDFLT_JOIN_KEYS;
use sift_f2_agg::two_scope::DimSetSpec;
use sift_pg_base::guard::opt_slice;

use sift_abi::PgList;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_MAX, SAGG_MIN};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_agg_plan::plan::abi::scope::{
    CScopeDimFilter, CScopeDimGroup, CScopeDimJoin, CScopeListCubeFilter, CScopeLookupGroup, CScopeLookupJoin,
};
use sift_pg_agg_plan::plan::views::ScopeSpecView;

use crate::f2::scope::common::{ScopeAggDesc, ScopeDimFilterDesc, ScopeSpecInfo};
use crate::f2::scope::exec::lookup_prep::{LookupGroupSpec, LookupJoinSpec, SCOPE_LOOKUP_MAX_KEYS};
use crate::scope::exec::run::abi::{CSiftScopeDimExec, SCOPE_FCLAUSE_DIST_DIM, SDFLT_IN_SET};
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

pub(crate) struct SpecDimensions<'a> {
    pub filters: &'a [CScopeDimFilter],
    pub groups: &'a [CScopeDimGroup],
    pub joins: &'a [CScopeDimJoin],
}

pub(crate) struct SpecLookups<'a> {
    pub joins: &'a [CScopeLookupJoin],
    pub groups: &'a [CScopeLookupGroup],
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
    pub(crate) fn output(&self) -> (&'a [c_int], &'a [CSiftAggCall]) {
        let plan = ScopeSpecView::new(self.raw);
        (plan.cols(), plan.aggs())
    }

    #[inline]
    pub(crate) fn dimensions(&self) -> SpecDimensions<'a> {
        let plan = ScopeSpecView::new(self.raw);
        SpecDimensions { filters: plan.dim_filters(), groups: plan.dim_groups(), joins: plan.dim_joins() }
    }

    #[inline]
    pub(crate) fn lookup_plan(&self) -> SpecLookups<'a> {
        let plan = ScopeSpecView::new(self.raw);
        SpecLookups { joins: plan.lookups(), groups: plan.lookup_groups() }
    }

    #[inline]
    pub fn key_rel_groups(&self) -> &'a [CScopeKeyGroup] {
        // SAFETY: a spec has `nkey_rel_groups` groups.
        unsafe { sift_pg_base::guard::opt_slice(self.raw.key_rel_groups, self.raw.nkey_rel_groups.max(0) as usize) }
    }

    pub fn topk_dims(&self) -> &'a [super::run::abi::CScopeTopkDim] {
        ScopeSpecView::new(self.raw).topk_dims()
    }

    pub(crate) unsafe fn lists(&self) -> SpecLists<'a> {
        let s = self.raw;
        let list = |ptr: *mut PgList| unsafe { ptr.as_ref() };
        SpecLists {
            map_measures: list(s.map_meas),
            map_slots: list(s.map_slot_vals),
            periods: list(s.period_labels),
            bands: list(s.bin_band_vals),
            join_filters: list(s.join_filter_refs),
            dimensions: list(s.dim_strs),
            topk_exprs: list(s.topk_dim_exprs),
            filter_values: list(s.lc_filter_vals),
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
        let a = self.output().1.get(j)?;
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
        let aggs = self.output().1;
        let mut out = Vec::with_capacity(aggs.len());
        for j in 0..aggs.len() {
            if let Some(ad) = self.agg_desc(j) {
                out.push(ad);
            }
        }
        out
    }

    pub fn lookup_join_spec(&self, k: usize) -> Option<LookupJoinSpec> {
        let lk = self.lookup_plan().joins.get(k)?;
        let mut out = LookupJoinSpec { nkeys: lk.nkeys, nout: lk.nout, left: lk.left, ..LookupJoinSpec::default() };
        for j in 0..(lk.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS) {
            out.key_kind[j] = lk.keys[j].kind;
            out.key_dim[j] = lk.keys[j].dim;
            out.key_coll[j] = lk.keys[j].coll;
        }
        Some(out)
    }

    pub fn lookup_group_spec(&self, s: usize) -> Option<LookupGroupSpec> {
        let lg = self.lookup_plan().groups.get(s)?;
        Some(LookupGroupSpec {
            lookup: lg.lookup,
            attr: lg.attr,
            is_key: lg.is_key,
            has_map_key: lg.has_map_key,
            typid: lg.r#type,
            coll: lg.coll,
        })
    }

    pub fn dim_filter_desc<'d>(
        &self,
        sc: &ScopeHandle,
        dx: Option<&'d CSiftScopeDimExec>,
        f: usize,
    ) -> Option<ScopeDimFilterDesc<'d>> {
        let dims = self.dimensions();
        let flt = dims.filters.get(f)?;
        let dx = dx?;
        // SAFETY: dim_prepare_common initializes one entry per plan filter and join.
        let fe = unsafe { opt_slice(dx.filters, dims.filters.len()) }.get(f)?;
        let join_keys = if flt.op == SDFLT_JOIN_KEYS {
            let joins = unsafe { opt_slice(dx.joins, dims.joins.len()) };
            let jk = usize::try_from(flt.ival).ok().and_then(|idx| joins.get(idx));
            // SAFETY: prepare_one_dim_join stores the sorted prefix for the lifetime of dx.
            jk.map_or(&[][..], |jk| unsafe { opt_slice(jk.keys, jk.nkeys.max(0) as usize) })
        } else {
            &[]
        };
        let set = if flt.op == SDFLT_IN_SET {
            let set = &fe.set;
            // SAFETY: prepare_set copies the initialized values into the same scan context.
            let vals = unsafe { opt_slice(set.vals, usize::try_from(set.n).ok()?) };
            Some(DimSetSpec { vals: vals.into(), has_null: set.has_null, missing: set.missing, empty: set.empty })
        } else {
            None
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
            join_keys,
            set,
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
        self.output().1.iter().any(|a| {
            if distinct {
                a.kind == SAGG_COUNT_DISTINCT && a.fclause != SCOPE_FCLAUSE_DIST_DIM
            } else {
                a.kind == SAGG_MIN || a.kind == SAGG_MAX
            }
        })
    }

    pub fn has_member_lookup(&self) -> bool {
        for lk in self.lookup_plan().joins {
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
