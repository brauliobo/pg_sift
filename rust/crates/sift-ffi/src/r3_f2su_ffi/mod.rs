//! Live C-ABI FFI cutover for algorithmic C files in
//! `src/col/f2/agg/{scope,two_scope,unnest}/**`.
//!
//! All control-flow and data-structure algorithms run in Rust (`sift-f2-agg` +
//! `r3_f2su_ffi`); PostgreSQL host calls go through `SIFT_HOST_TRY`/`SIFT_HOST_CATCH`
//! leaf hooks so zero `siglongjmp` unwinds ever cross a Rust stack frame.

pub mod scope_lookup_dist;
pub mod scope_lookup_exec;
pub mod scope_lookup_prep;
pub mod scope_map_dim;
pub mod scope_map_each;
pub mod scope_merge;
pub mod scope_read;
pub mod scope_run;
pub mod scope_run_ext;
pub mod unnest_arms;
pub mod unnest_dict_map;
pub mod unnest_emit;
pub mod unnest_par;
pub mod unnest_par_gen;
pub mod unnest_run;
pub mod unnest_two_outer;
pub mod unnest_two_par;
pub mod unnest_two_par_fold;
pub mod unnest_two_par_stage;
pub mod unnest_two_plan;
pub mod unnest_two_stream;
pub mod unnest_two_stream_cb;
pub mod unnest_where;

use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::r3_exec::{
    ScopeAggAccState, ScopeLeafMergeView, scope_rec_layout, scope_shape_nbins,
};
pub(crate) use sift_f2_agg::scope::r3_exec::{
    acc_dim_group_exact, acc_leaf_exact, merge_slot_leaf_exact,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;

use crate::f2_storage::cube::{
    SiftCI128A8, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeLeafAggC,
    SiftScopeShapeC,
};

pub type Datum = usize;
pub type Oid = u32;

/// C-ABI mirror of `ScopeAggAcc` (`src/col/f2/agg/scope/acc.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeAggAccC {
    pub cnt: u64,
    pub sum: SiftCI128A8,
    pub sum_f: f64,
    pub min_bits: i64,
    pub max_bits: i64,
    pub last_eid: i32,
}

impl ScopeAggAccC {
    #[inline]
    pub const fn to_state(self) -> ScopeAggAccState {
        ScopeAggAccState {
            cnt: self.cnt,
            sum: ci128_to_i128(self.sum),
            sum_f: self.sum_f,
            min_bits: self.min_bits,
            max_bits: self.max_bits,
            last_eid: self.last_eid,
        }
    }

    #[inline]
    pub const fn from_state(s: ScopeAggAccState) -> Self {
        Self {
            cnt: s.cnt,
            sum: i128_to_ci128(s.sum),
            sum_f: s.sum_f,
            min_bits: s.min_bits,
            max_bits: s.max_bits,
            last_eid: s.last_eid,
        }
    }
}

#[inline]
pub const fn ci128_to_i128(v: SiftCI128A8) -> i128 {
    ((v.hi as u128) << 64 | (v.lo as u128)) as i128
}

#[inline]
pub const fn i128_to_ci128(v: i128) -> SiftCI128A8 {
    let u = v as u128;
    SiftCI128A8 {
        lo: u as u64,
        hi: (u >> 64) as u64,
    }
}

#[inline]
pub const fn leaf_to_merge_view(l: &SiftScopeLeafAggC) -> ScopeLeafMergeView {
    ScopeLeafMergeView {
        sum: ci128_to_i128(l.sum),
        nnull: l.nnull,
        min: l.min,
        max: l.max,
        sum_f: l.sum_f,
        bin_n: l.bin_n,
        zflags: l.zflags,
    }
}

#[inline]
pub const fn apply_merge_view(dst: &mut SiftScopeLeafAggC, v: &ScopeLeafMergeView) {
    dst.sum = i128_to_ci128(v.sum);
    dst.nnull = v.nnull;
    dst.min = v.min;
    dst.max = v.max;
    dst.sum_f = v.sum_f;
    dst.bin_n = v.bin_n;
    dst.zflags = v.zflags;
}

/// Decoded view of one packed dim/rollup record (`sift_rec_view`).
#[derive(Copy, Clone, Debug)]
pub struct ScopeRecView {
    pub keys: *const i64,
    pub cnt: u64,
    pub gm: *const SiftScopeGroupMC,
    pub ge: *const SiftScopeGroupExtC,
    pub gb: *const SiftScopeGroupBinsC,
}

#[inline]
pub fn shape_nbins(s: &SiftScopeShapeC) -> usize {
    scope_shape_nbins(s.dim_bins, s.bin_meas.w[0], s.bin_meas.w[1])
}

#[inline]
pub fn scope_rec_size(s: &SiftScopeShapeC, nk: u32) -> usize {
    scope_rec_layout(
        nk,
        usize::from(s.nmeas),
        s.minmax,
        s.dim_bins,
        shape_nbins(s),
        size_of::<SiftScopeGroupMC>(),
        size_of::<SiftScopeGroupExtC>(),
        size_of::<SiftScopeGroupBinsC>(),
    )
    .total_size
}

/// # Safety
/// `rec` must point to a valid record of `scope_rec_size(s, nk)` bytes.
#[inline]
pub unsafe fn scope_rec_view(s: &SiftScopeShapeC, rec: *const u8, nk: u32) -> ScopeRecView {
    let lay = scope_rec_layout(
        nk,
        usize::from(s.nmeas),
        s.minmax,
        s.dim_bins,
        shape_nbins(s),
        size_of::<SiftScopeGroupMC>(),
        size_of::<SiftScopeGroupExtC>(),
        size_of::<SiftScopeGroupBinsC>(),
    );
    let keys = rec.cast::<i64>();
    // SAFETY: `lay` offsets are bounded by `scope_rec_size(s, nk)`.
    unsafe {
        let cnt = *rec.add(lay.cnt_off).cast::<u64>();
        let gm = rec.add(lay.gm_off).cast::<SiftScopeGroupMC>();
        let ge = lay.ge_off.map_or(core::ptr::null(), |off| {
            rec.add(off).cast::<SiftScopeGroupExtC>()
        });
        let gb = lay.gb_off.map_or(core::ptr::null(), |off| {
            rec.add(off).cast::<SiftScopeGroupBinsC>()
        });
        ScopeRecView {
            keys,
            cnt,
            gm,
            ge,
            gb,
        }
    }
}

/// Compact snapshot of a `ScopeSpec` aggregate entry.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct R3ScopeAggDesc {
    pub kind: u32,
    pub fclause: i32,
    pub attno: i32,
    pub restype: Oid,
    pub arg_typid: Oid,
    pub arg_scale: i32,
    pub is_map: bool,
}

/// Compact snapshot of a `ScopeDimFilter` + prepared `SiftScopeFilterExec`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct R3ScopeDimFilterDesc {
    pub dim: i32,
    pub op: u8,
    pub neg: bool,
    pub ival: i64,
    pub kind: u32,
    pub str_code: i64,
    pub str_missing: bool,
    pub join_keys: *const i64,
    pub join_nkeys: i32,
    pub set_ptr: *const crate::f2f_scope_unnest_ffi::scope_core::SiftScopeDimSetC,
}

/// Snapshot of `ScopeSpec` scalar metadata passed from C to Rust.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct R3ScopeSpecInfo {
    pub ncols: i32,
    pub naggs: i32,
    pub ngroup_dims: i32,
    pub ngroup_key_dims: i32,
    pub ndim_filters: i32,
    pub nlookups: i32,
    pub nlookup_groups: i32,
    pub nlookup_key_groups: i32,
    pub nmap_groups: i32,
    pub nmap_active: i32,
    pub nbin_bands: i32,
    pub bin_band_meas: i32,
    pub nkey_rel_groups: i32,
    pub use_rollup: i32,
    pub excl_col: i32,
    pub dim_mask: u32,
    pub map_agg_mask: u32,
    pub time_type: Oid,
    pub key_type: Oid,
    pub by_key: bool,
    pub by_member: bool,
    pub by_month: bool,
    pub month_utc: bool,
    pub month_zoned: bool,
    pub month_shifted: bool,
    pub shift_months: i32,
    pub grouped_const: bool,
    pub has_dim_usage: bool,
    pub map_each: bool,
    pub map_distinct_id: bool,
    pub keys_bound: bool,
    pub keys_listed: bool,
    pub has_member_lookup: bool,
    pub list_cube: bool,
    pub topk: bool,
    pub has_member_cover_any: bool,
    pub nperiods: i32,
    pub nlo: i32,
    pub nhi: i32,
    pub map_slots: [u8; 128],
    pub dim_kinds: [u32; SIFT_SCOPE_DIMS_CAP],
}

impl Default for R3ScopeSpecInfo {
    fn default() -> Self {
        // SAFETY: `R3ScopeSpecInfo` is a `#[repr(C)]` POD struct of integers and bools where all-zeros is valid.
        unsafe { core::mem::zeroed() }
    }
}

/// Checked interrupt helper returning `Err(SiftStatus)` if PG interrupt threw.
#[inline]
pub(crate) fn check_interrupts(err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `sift_host_interrupt_pending` reads PG's atomic flag without throwing.
    if unsafe { crate::c_host::sift_host_interrupt_pending() } {
        // SAFETY: `sift_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS` in `SIFT_HOST_TRY`.
        let st = unsafe { crate::c_host::sift_host_check_interrupts(err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    Ok(())
}

// C host helpers shared across `scope_*` modules (all PG-throwing calls wrapped in `SIFT_HOST_TRY`).
pub(crate) use crate::r3_f2su_ffi::scope_run::r3_compat::{
    r3_pg_scope_agg_desc, r3_pg_scope_col_at, r3_pg_scope_dim_filter_desc,
    r3_pg_scope_fclause_info, r3_pg_scope_join_filter_match, r3_pg_scope_phase_visit_map_dim,
    r3_pg_scope_phase_visit_merge_sort, r3_pg_scope_spec_info,
};
