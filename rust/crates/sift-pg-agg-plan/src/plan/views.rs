//! Borrowed boundary views over C-ABI plan and runtime structs.
//!
//! Each view validates nullable pointer+length pairs once via [`opt_slice`] /
//! `as_ref()` so internal planner and executor helpers operate on safe slices
//! and `Option<&T>` rather than raw pointer arithmetic.

use crate::plan::scope::dim_compose::dimension_groups::CScopeTopkDim;
use core::ffi::c_int;

use sift_abi::ffi::CSiftColDef;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggPipe, CSiftAggSpec};
use sift_pg_agg_abi::exec_unnest_leaf::{CSiftAggLeaves, CSiftColSchema};
use sift_pg_agg_abi::exec_unnest_plan::CSiftUnEmit;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, SIFT_STAR_COLS};
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_base::guard::opt_slice;

use crate::plan::abi::scope::{
    CScopeDimFilter, CScopeDimGroup, CScopeDimJoin, CScopeDimRel, CScopeLookupGroup, CScopeLookupJoin, CScopeLookupRel,
    CScopePlan, CScopeSpec,
};
use crate::plan::abi::star::SIFT_STAR_MAX_PAY;
use sift_pg_base::abi::consts_shared::SSC_STR;
use sift_planner::agg2::star_closed_period_range;

/// Borrowed view over a `CScopeSpec` with safe slice accessors.
#[derive(Copy, Clone, Debug)]
pub struct ScopeSpecView<'a> {
    spec: &'a CScopeSpec,
}

impl<'a> ScopeSpecView<'a> {
    #[inline]
    pub const fn new(spec: &'a CScopeSpec) -> Self {
        Self { spec }
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CScopeSpec {
        self.spec
    }

    #[inline]
    pub fn dim_filters(&self) -> &'a [CScopeDimFilter] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_filters` holds `ndim_filters` items when non-null.
        unsafe { opt_slice(self.spec.dim_filters, self.spec.ndim_filters.max(0) as usize) }
    }

    #[inline]
    pub fn dim_groups(&self) -> &'a [CScopeDimGroup] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_groups` holds `ngroup_dims` items when non-null.
        unsafe { opt_slice(self.spec.dim_groups, self.spec.ngroup_dims.max(0) as usize) }
    }

    #[inline]
    pub fn dim_key_groups(&self) -> &'a [CScopeDimGroup] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_groups` holds at least `ngroup_key_dims` items when non-null.
        unsafe { opt_slice(self.spec.dim_groups, self.spec.ngroup_key_dims.max(0) as usize) }
    }

    #[inline]
    pub fn dim_joins(&self) -> &'a [CScopeDimJoin] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_joins` holds `ndim_joins` items when non-null.
        unsafe { opt_slice(self.spec.dim_joins, self.spec.ndim_joins.max(0) as usize) }
    }

    #[inline]
    pub fn lookups(&self) -> &'a [CScopeLookupJoin] {
        // SAFETY: `CScopeSpec` invariant guarantees `lookups` holds `nlookups` items when non-null.
        unsafe { opt_slice(self.spec.lookups, self.spec.nlookups.max(0) as usize) }
    }

    #[inline]
    pub fn lookup_groups(&self) -> &'a [CScopeLookupGroup] {
        // SAFETY: `CScopeSpec` invariant guarantees `lookup_groups` holds `nlookup_groups` items when non-null.
        unsafe { opt_slice(self.spec.lookup_groups, self.spec.nlookup_groups.max(0) as usize) }
    }

    #[inline]
    pub fn aggs(&self) -> &'a [CSiftAggCall] {
        // SAFETY: `CScopeSpec` invariant guarantees `agg` holds `naggs` items when non-null.
        unsafe { opt_slice(self.spec.agg, self.spec.naggs.max(0) as usize) }
    }

    #[inline]
    pub fn cols(&self) -> &'a [c_int] {
        // SAFETY: `CScopeSpec` invariant guarantees `col` holds `ncols` items when non-null.
        unsafe { opt_slice(self.spec.col, self.spec.ncols.max(0) as usize) }
    }

    #[inline]
    pub fn topk_dims(&self) -> &'a [CScopeTopkDim] {
        // SAFETY: a spec has `ntopk_dims` dimensions.
        unsafe { opt_slice(self.spec.topk_dims, self.spec.ntopk_dims.max(0) as usize) }
    }
}

/// Borrowed view over a `CScopePlan` with safe slice and option accessors.
#[derive(Copy, Clone, Debug)]
pub struct ScopePlanView<'a> {
    plan: &'a CScopePlan,
}

impl<'a> ScopePlanView<'a> {
    #[inline]
    pub const fn new(plan: &'a CScopePlan) -> Self {
        Self { plan }
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CScopePlan {
        self.plan
    }

    #[inline]
    pub const fn spec(&self) -> ScopeSpecView<'a> {
        ScopeSpecView::new(&self.plan.spec)
    }

    #[inline]
    pub fn dim_filters(&self) -> &'a [CScopeDimFilter] {
        self.spec().dim_filters()
    }

    #[inline]
    pub fn dim_groups(&self) -> &'a [CScopeDimGroup] {
        self.spec().dim_groups()
    }

    #[inline]
    pub fn dim_key_groups(&self) -> &'a [CScopeDimGroup] {
        self.spec().dim_key_groups()
    }

    #[inline]
    pub fn dim_joins(&self) -> &'a [CScopeDimJoin] {
        self.spec().dim_joins()
    }

    #[inline]
    pub fn lookups(&self) -> &'a [CScopeLookupJoin] {
        self.spec().lookups()
    }

    #[inline]
    pub fn lookup_groups(&self) -> &'a [CScopeLookupGroup] {
        self.spec().lookup_groups()
    }

    #[inline]
    pub fn aggs(&self) -> &'a [CSiftAggCall] {
        self.spec().aggs()
    }

    #[inline]
    pub fn dim_rels(&self) -> &'a [CScopeDimRel] {
        // SAFETY: `CScopePlan` invariant guarantees `dim_rels` holds `ndim_rels` items when non-null.
        unsafe { opt_slice(self.plan.dim_rels, self.plan.ndim_rels.max(0) as usize) }
    }

    #[inline]
    pub fn lookup_rels(&self) -> &'a [CScopeLookupRel] {
        // SAFETY: `CScopePlan` invariant guarantees `lookup_rels` holds `nlookup_rels` items when non-null.
        unsafe { opt_slice(self.plan.lookup_rels, self.plan.nlookup_rels.max(0) as usize) }
    }

    #[inline]
    pub fn table_opfamily(&self, len: usize) -> &'a [u32] {
        // SAFETY: caller supplies the valid length of `table_opfamily` when non-null.
        unsafe { opt_slice(self.plan.table_opfamily, len) }
    }

    #[inline]
    pub fn table_opfamily_at(&self, col: usize) -> u32 {
        self.table_opfamily(col.saturating_add(1)).get(col).copied().unwrap_or(0)
    }
}

/// Borrowed view over a `CSiftUnEmit` unnest pipeline emitter.
#[derive(Copy, Clone, Debug)]
pub struct UnnestPipeView<'a> {
    em: &'a CSiftUnEmit,
}

impl<'a> UnnestPipeView<'a> {
    #[inline]
    pub const fn new(em: &'a CSiftUnEmit) -> Self {
        Self { em }
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CSiftUnEmit {
        self.em
    }

    #[inline]
    pub fn spec(&self) -> Option<&'a CSiftAggSpec> {
        // SAFETY: `CSiftUnEmit::spec` is null or points to a live `CSiftAggSpec` for `'a`.
        unsafe { self.em.spec.as_ref() }
    }

    #[inline]
    pub fn ext(&self) -> Option<&'a CSiftAggExt> {
        // SAFETY: `CSiftUnEmit::x` and `CSiftAggSpec::ext` are null or valid for `'a`.
        unsafe { self.em.x.as_ref() }.or_else(|| self.spec().and_then(|s| unsafe { s.ext.as_ref() }))
    }

    #[inline]
    pub fn pipe(&self) -> Option<&'a CSiftAggPipe> {
        // SAFETY: `CSiftUnEmit::pipe` is null or points to a live `CSiftAggPipe` for `'a`.
        unsafe { self.em.pipe.cast::<CSiftAggPipe>().as_ref() }
    }

    #[inline]
    pub fn eused(&self) -> &'a [bool] {
        // SAFETY: `eused` holds `nel` entries when non-null.
        unsafe { opt_slice(self.em.eused, self.em.nel.max(0) as usize) }
    }

    #[inline]
    pub fn nslots(&self) -> usize {
        let nd = self.spec().map_or(0, |s| s.nderive);
        let semi = i32::from(self.ext().is_some_and(|x| x.elem.semi));
        let rows = i32::from(!self.em.rows.is_null());
        (self.em.ncols + self.em.nel + nd + self.em.ntests + semi + rows).max(0) as usize
    }

    #[inline]
    pub fn flag_used(&self) -> &'a [bool] {
        // SAFETY: `flag_used` holds `ntests` entries when non-null.
        unsafe { opt_slice(self.em.flag_used, self.em.ntests.max(0) as usize) }
    }

    #[inline]
    pub fn nan_refused(&self) -> &'a [bool] {
        // SAFETY: `nan_refused` holds `ncols` entries when non-null.
        unsafe { opt_slice(self.em.nan_refused, self.em.ncols.max(0) as usize) }
    }

    #[inline]
    pub fn out(&self, nslots: usize) -> &'a [*mut CSiftVec] {
        // SAFETY: `out` holds `nslots` vector pointers when non-null.
        unsafe { opt_slice(self.em.out, nslots) }
    }

    #[inline]
    pub fn out_valid(&self, nslots: usize) -> &'a [*mut u64] {
        // SAFETY: `out_valid` holds `nslots` bitmap pointers when non-null.
        unsafe { opt_slice(self.em.out_valid, nslots) }
    }

    #[inline]
    pub fn out_nan(&self, nslots: usize) -> &'a [*mut u64] {
        // SAFETY: `out_nan` holds `nslots` bitmap pointers when non-null.
        unsafe { opt_slice(self.em.out_nan, nslots) }
    }

    #[inline]
    pub fn out_data(&self, nslots: usize) -> &'a [*mut u8] {
        // SAFETY: `out_data` holds `nslots` buffer pointers when non-null.
        unsafe { opt_slice(self.em.out_data.cast::<*mut u8>(), nslots) }
    }

    #[inline]
    pub fn pidx(&self, len: usize) -> &'a [u32] {
        // SAFETY: `pidx` holds at least `len` entries when non-null.
        unsafe { opt_slice(self.em.pidx, len) }
    }

    #[inline]
    pub fn eidx(&self, len: usize) -> &'a [u32] {
        // SAFETY: `eidx` holds at least `len` entries when non-null.
        unsafe { opt_slice(self.em.eidx, len) }
    }
}

/// Borrowed view over a `CSiftAggLeaves` leaf catalog for unnest planning.
#[derive(Copy, Clone, Debug)]
pub struct UnnestLeavesView<'a> {
    leaves: &'a CSiftAggLeaves,
}

impl<'a> UnnestLeavesView<'a> {
    #[inline]
    pub const fn new(leaves: &'a CSiftAggLeaves) -> Self {
        Self { leaves }
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CSiftAggLeaves {
        self.leaves
    }

    #[inline]
    pub fn schema(&self) -> Option<&'a CSiftColSchema> {
        // SAFETY: `CSiftAggLeaves::schema` is null or points to a live `CSiftColSchema` for `'a`.
        unsafe { self.leaves.schema.as_ref() }
    }

    #[inline]
    pub fn cols(&self) -> &'a [CSiftColDef] {
        self.schema().map_or(&[], CSiftColSchema::cols)
    }

    #[inline]
    pub fn is_json(&self, att: c_int) -> bool {
        if att < 0 {
            return false;
        }
        let idx = att as usize;
        // SAFETY: `json` is indexed by 1-based attribute number up to `idx` when non-null.
        unsafe { opt_slice(self.leaves.json, idx.saturating_add(1)) }.get(idx).copied().unwrap_or(false)
    }
}

/// Borrowed view over a `CSiftStarDim` dimension hash/dense/range table.
#[derive(Copy, Clone, Debug)]
pub struct StarDimView<'a> {
    dim: &'a CSiftStarDim,
}

impl<'a> StarDimView<'a> {
    #[inline]
    pub const fn new(dim: &'a CSiftStarDim) -> Self {
        Self { dim }
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CSiftStarDim {
        self.dim
    }

    #[inline]
    pub const fn nrows(&self) -> usize {
        self.dim.nrows as usize
    }

    #[inline]
    pub const fn nkeys(&self) -> usize {
        if self.dim.shape.nkeys > 0 { self.dim.shape.nkeys as usize } else { 0 }
    }

    #[inline]
    pub const fn npay(&self) -> usize {
        if self.dim.shape.npay > 0 { self.dim.shape.npay as usize } else { 0 }
    }

    #[inline]
    pub fn cols(&self, col: usize) -> &'a [u64] {
        if col >= SIFT_STAR_COLS {
            return &[];
        }
        // SAFETY: `col[col]` holds `nrows` entries when non-null.
        unsafe { opt_slice(self.dim.col[col], self.dim.nrows as usize) }
    }

    #[inline]
    pub fn nulls(&self, col: usize) -> &'a [u8] {
        if col >= SIFT_STAR_COLS {
            return &[];
        }
        // SAFETY: `null[col]` holds `nrows` entries when non-null.
        unsafe { opt_slice(self.dim.null[col], self.dim.nrows as usize) }
    }

    #[inline]
    pub fn lens(&self, col: usize) -> &'a [u32] {
        if col >= SIFT_STAR_COLS {
            return &[];
        }
        // SAFETY: `len[col]` holds `nrows` entries when non-null.
        unsafe { opt_slice(self.dim.len[col], self.dim.nrows as usize) }
    }

    #[inline]
    pub fn arena(&self) -> &'a [u8] {
        // SAFETY: `arena` holds `arena_used` readable bytes when non-null.
        unsafe { opt_slice(self.dim.arena.cast::<u8>(), self.dim.arena_used as usize) }
    }

    #[inline]
    pub fn head(&self) -> &'a [u32] {
        // SAFETY: `head` holds `ht_cap` buckets when non-null.
        unsafe { opt_slice(self.dim.head, self.dim.ht_cap as usize) }
    }

    #[inline]
    pub fn next(&self) -> &'a [u32] {
        // SAFETY: `next` holds `nrows` chain links when non-null.
        unsafe { opt_slice(self.dim.next, self.dim.nrows as usize) }
    }

    #[inline]
    pub fn rng_lo(&self) -> &'a [i64] {
        // SAFETY: `rng_lo` holds `nrng` entries when non-null.
        unsafe { opt_slice(self.dim.rng_lo, self.dim.nrng as usize) }
    }

    #[inline]
    pub fn rng_hi(&self) -> &'a [i64] {
        // SAFETY: `rng_hi` holds `nrng` entries when non-null.
        unsafe { opt_slice(self.dim.rng_hi, self.dim.nrng as usize) }
    }

    #[inline]
    pub fn rng_ord(&self) -> &'a [u32] {
        // SAFETY: `rng_ord` holds `nrng` entries when non-null.
        unsafe { opt_slice(self.dim.rng_ord, self.dim.nrng as usize) }
    }

    #[inline]
    pub fn rng_max(&self) -> &'a [i64] {
        // SAFETY: `rng_max` holds `2 * rng_size` segment-tree nodes when non-null.
        unsafe { opt_slice(self.dim.rng_max, (self.dim.rng_size as usize) * 2) }
    }

    #[inline]
    pub fn exact(&self) -> &'a [i64] {
        // SAFETY: `exact` holds `nexact` keys when non-null.
        unsafe { opt_slice(self.dim.exact, self.dim.nexact as usize) }
    }

    #[inline]
    pub fn dhas(&self) -> &'a [u64] {
        // SAFETY: `dhas` holds `ceil(dcap / 64)` bitmap words when non-null.
        unsafe { opt_slice(self.dim.dhas, (self.dim.dcap as usize).div_ceil(64)) }
    }

    #[inline]
    pub fn dnull(&self, pay: usize) -> &'a [u64] {
        if pay >= SIFT_STAR_MAX_PAY {
            return &[];
        }
        // SAFETY: `dnull[pay]` holds `ceil(dcap / 64)` bitmap words when non-null.
        unsafe { opt_slice(self.dim.dnull[pay], (self.dim.dcap as usize).div_ceil(64)) }
    }

    #[inline]
    pub fn dlen(&self, pay: usize) -> &'a [u32] {
        if pay >= SIFT_STAR_MAX_PAY {
            return &[];
        }
        // SAFETY: `dlen[pay]` holds `dcap` entries when non-null.
        unsafe { opt_slice(self.dim.dlen[pay], self.dim.dcap as usize) }
    }

    #[inline]
    pub fn dpay_bytes(&self, pay: usize) -> &'a [u8] {
        if pay >= SIFT_STAR_MAX_PAY {
            return &[];
        }
        let width = self.dim.shape.pay_width(pay) as usize;
        // SAFETY: `dpay[pay]` holds `dcap * width` bytes when non-null.
        unsafe { opt_slice(self.dim.dpay[pay], (self.dim.dcap as usize) * width) }
    }

    #[inline]
    pub fn dense_has(&self, s: u64) -> bool {
        let w = self.dhas().get((s >> 6) as usize).copied().unwrap_or(0);
        ((w >> (s & 63)) & 1) != 0
    }

    #[inline]
    pub fn dense_row(&self, k: i64) -> u32 {
        let s = (k as u64).wrapping_sub(self.dim.dbase as u64);
        if s < u64::from(self.dim.dcap) && self.dense_has(s) { (s as u32) + 1 } else { 0 }
    }

    #[inline]
    pub fn dense_bits(&self, pay: usize, i: u32) -> u64 {
        let idx = i as usize;
        let bytes = self.dpay_bytes(pay);
        match self.dim.shape.pay_width(pay) {
            1 => bytes.get(idx).map_or(0, |&b| i64::from(b as i8) as u64),
            2 => bytes
                .get(idx * 2..idx * 2 + 2)
                .and_then(|s| s.try_into().ok())
                .map_or(0, |a| i64::from(i16::from_ne_bytes(a)) as u64),
            4 => bytes
                .get(idx * 4..idx * 4 + 4)
                .and_then(|s| s.try_into().ok())
                .map_or(0, |a| i64::from(i32::from_ne_bytes(a)) as u64),
            _ => bytes.get(idx * 8..idx * 8 + 8).and_then(|s| s.try_into().ok()).map_or(0, u64::from_ne_bytes),
        }
    }

    #[inline]
    pub fn pay_null(&self, pay: usize, i: u32) -> bool {
        if self.dim.dense {
            let w = self.dnull(pay).get((i >> 6) as usize).copied().unwrap_or(0);
            ((w >> (i & 63)) & 1) != 0
        } else {
            let col = self.nkeys() + pay;
            self.nulls(col).get(i as usize).copied().unwrap_or(0) != 0
        }
    }

    #[inline]
    pub fn pay_bits(&self, pay: usize, i: u32) -> u64 {
        if self.dim.dense {
            self.dense_bits(pay, i)
        } else {
            let col = self.nkeys() + pay;
            self.cols(col).get(i as usize).copied().unwrap_or(0)
        }
    }

    #[inline]
    pub fn pay_len(&self, pay: usize, i: u32) -> u32 {
        if self.dim.dense {
            self.dlen(pay).get(i as usize).copied().unwrap_or(0)
        } else {
            let col = self.nkeys() + pay;
            self.lens(col).get(i as usize).copied().unwrap_or(0)
        }
    }

    /// The class of the values of payload column `pay`.
    #[inline]
    pub fn pay_class(&self, pay: usize) -> Option<u32> {
        self.dim.shape.pcls.get(pay).copied()
    }

    /// Whether payload column `pay` holds text.
    #[inline]
    pub fn pay_is_text(&self, pay: usize) -> bool {
        self.pay_class(pay) == Some(SSC_STR)
    }

    #[inline]
    pub fn pay_text(&self, pay: usize, i: u32) -> &'a [u8] {
        let (start, len) = (self.pay_bits(pay, i) as usize, self.pay_len(pay, i) as usize);
        self.arena().get(start..start.saturating_add(len)).unwrap_or(&[])
    }

    /// Whether rows `a` and `b` have equal values in every payload column of the mask `pays`.
    pub fn same_payload(&self, pays: u32, a: u32, b: u32) -> bool {
        (0..SIFT_STAR_MAX_PAY).filter(|pay| pays >> pay & 1 != 0).all(|pay| {
            let null = self.pay_null(pay, a);
            null == self.pay_null(pay, b)
                && (null
                    || if self.pay_is_text(pay) {
                        self.pay_text(pay, a) == self.pay_text(pay, b)
                    } else {
                        self.pay_bits(pay, a) == self.pay_bits(pay, b)
                    })
        })
    }

    /// The first and last day of period `r`; `None` when it holds no day.
    pub fn period(&self, r: usize) -> Option<(i64, i64)> {
        let (lo, hi) = (*self.rng_lo().get(r)?, *self.rng_hi().get(r)?);
        star_closed_period_range(lo, hi, self.dim.shape.lo_inc, self.dim.shape.hi_inc)
    }

    #[inline]
    pub fn row_null_key(&self, i: u32) -> bool {
        if self.dim.dense {
            return false;
        }
        let idx = i as usize;
        for k in 0..self.nkeys() {
            if ((self.dim.shape.null_safe >> k) & 1) == 0 && self.nulls(k).get(idx).copied().unwrap_or(0) != 0 {
                return true;
            }
        }
        false
    }

    #[inline]
    pub fn str_bytes(&self, col: usize, row: usize) -> &'a [u8] {
        let off = self.cols(col).get(row).copied().unwrap_or(0) as usize;
        let len = self.lens(col).get(row).copied().unwrap_or(0) as usize;
        if len == 0 {
            return &[];
        }
        self.arena().get(off..off.saturating_add(len)).unwrap_or(&[])
    }
}
