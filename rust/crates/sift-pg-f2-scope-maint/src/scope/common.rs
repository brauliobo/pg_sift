use crate::shared::{
    SiftCI128A8, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeLeafAggC, SiftScopeShapeC,
};
use core::mem::size_of;
use sift_abi::handles::SiftScopeStorage;
pub use sift_f2_agg::scope::merge_lookup::merge_slot_leaf_exact;
use sift_f2_agg::scope::merge_lookup::{
    ScopeAggAccState, ScopeLeafMergeView, ScopeRecLayoutArgs, scope_rec_layout, scope_shape_nbins,
};
pub use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
pub use sift_f2_scope_store::scope_common_consts::*;
#[cfg(feature = "testing")]
use sift_pg_base::pg::xact;
use sift_pg_base::zero::FromZeros;
pub type Datum = usize;
pub type Oid = u32;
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
    SiftCI128A8 { lo: u as u64, hi: (u >> 64) as u64 }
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
    let [lo, hi] = s.bin_meas.w;
    scope_shape_nbins(s.dim_bins, lo, hi)
}
#[inline]
pub fn scope_rec_size(s: &SiftScopeShapeC, nk: u32) -> usize {
    scope_rec_layout(ScopeRecLayoutArgs {
        nk,
        nmeas: usize::from(s.nmeas),
        minmax: s.minmax,
        dim_bins: s.dim_bins,
        nbins: shape_nbins(s),
        gm_sz: size_of::<SiftScopeGroupMC>(),
        ge_sz: size_of::<SiftScopeGroupExtC>(),
        gb_sz: size_of::<SiftScopeGroupBinsC>(),
    })
    .total_size
}
#[inline]
pub unsafe fn scope_rec_view(s: &SiftScopeShapeC, rec: *const u8, nk: u32) -> ScopeRecView {
    let lay = scope_rec_layout(ScopeRecLayoutArgs {
        nk,
        nmeas: usize::from(s.nmeas),
        minmax: s.minmax,
        dim_bins: s.dim_bins,
        nbins: shape_nbins(s),
        gm_sz: size_of::<SiftScopeGroupMC>(),
        ge_sz: size_of::<SiftScopeGroupExtC>(),
        gb_sz: size_of::<SiftScopeGroupBinsC>(),
    });
    let keys = rec.cast::<i64>();
    unsafe {
        let cnt = core::ptr::read_unaligned(rec.add(lay.cnt_off).cast::<u64>());
        let gm = rec.add(lay.gm_off).cast::<SiftScopeGroupMC>();
        let ge = lay.ge_off.map_or(core::ptr::null(), |off| rec.add(off).cast::<SiftScopeGroupExtC>());
        let gb = lay.gb_off.map_or(core::ptr::null(), |off| rec.add(off).cast::<SiftScopeGroupBinsC>());
        ScopeRecView { keys, cnt, gm, ge, gb }
    }
}
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeAggDesc {
    pub kind: u32,
    pub fclause: i32,
    pub attno: i32,
    pub restype: Oid,
    pub arg_typid: Oid,
    pub arg_scale: i32,
    pub is_map: bool,
}
#[derive(Copy, Clone, Debug)]
pub struct ScopeDimFilterDesc {
    pub dim: i32,
    pub op: u8,
    pub neg: bool,
    pub ival: i64,
    pub kind: u32,
    pub str_code: i64,
    pub str_missing: bool,
    pub join_keys: *const i64,
    pub join_nkeys: i32,
    pub set_ptr: *const SiftScopeDimSetC,
}
/// C-ABI mirror of `SiftScopeDimSet` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDimSetC {
    pub vals: *mut i64,
    pub n: i32,
    pub has_null: bool,
    pub missing: bool,
    pub empty: bool,
}
/// C-ABI mirror of `SiftScopeListCubeGroup` (`src/col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftScopeListCubeGroup {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub pad: [u8; 3],
    pub str_leaf: [u16; SIFT_SLC_MAX_STR],
    pub val_leaf: [u16; SIFT_SLC_MAX_VAL],
    pub val_is_float: [u8; SIFT_SLC_MAX_VAL],
    pub pad2: [u8; 2],
}
impl From<&CSiftScopeListCubeGroup> for sift_f2_cube::list_cube::SiftScopeListCubeGroup {
    fn from(g: &CSiftScopeListCubeGroup) -> Self {
        Self {
            parent_leaf: g.parent_leaf,
            nstr: g.nstr,
            nval: g.nval,
            complete: g.complete,
            str_leaf: g.str_leaf,
            val_leaf: g.val_leaf,
            val_is_float: g.val_is_float,
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ScopeSpecInfo {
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
sift_pg_base::from_zeros!(ScopeSpecInfo);
impl Default for ScopeSpecInfo {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
#[inline]
pub fn check_interrupts_rs() -> Result<(), sift_host::SiftError> {
    if crate::c::sift_host_interrupt_pending() {
        sift_pg_base::pg::error::check_interrupts()?;
    }
    Ok(())
}
unsafe extern "C" {
    pub fn sift_scope_am_owner(a0: *const SiftScopeStorage) -> *mut sift_abi::HostRel;
}
pub use crate::abi::consts::{DATEVAL_NOBEGIN, DATEVAL_NOEND};
pub use crate::abi::consts::{SIFT_CHUNK_HAS_OVERFLOW, SIFT_CONN_OK};
pub use crate::f2::consts::SIFT_ENT_ROUTE_HAS_PARTS;
pub use crate::f2::consts::{
    SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_TOPK, SIFT_AGG_MAX_KEYS,
    SIFT_CMAP_DIRECT, SIFT_DERIVED_READY, SIFT_DERIVED_STALE,
};
pub use crate::f2::consts::{SIFT_GONE_ABORT, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_TOPK, SIFT_L2_REL_OFF};
pub use crate::f2::consts::{SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1};
pub use crate::host::sift_scope_pairs_multiset;
pub use crate::pg::externs::sift_f2_rel_hash;
#[cfg(feature = "host-pg")]
pub const SIFT_PART_READ_PAGE_SIZE: usize = size_of::<sift_pg_col::host::types::CSiftPartReadPage>();
pub use crate::abi::consts::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
pub use crate::f2::consts::SIFT_SCOPE_DIM_GROUPS;
pub use crate::f2::consts::SIFT_SCOPE_L1_CAP;
pub use crate::f2::consts::SIFT_SCOPE_MAP_KEY_BYTES;
pub use crate::f2::consts::SIFT_SCOPE_NO_MONTH;
pub use crate::f2::consts::{
    SIFT_RING_KIND_ORDINAL, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_LINEAGE, SIFT_SCOPEREF_PREBUILT,
};
pub use crate::f2::consts::{SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_REQUIRED, SIFT_SERVE_DELTA_CUBE};
pub use crate::f2::consts::{
    SIFT_SMETA_DSETS, SIFT_SMETA_MULTI_TOPK, SIFT_SMETA_MULTISET, SIFT_SMETA_NATIVE_V3, SIFT_SMETA_OPEN_LAZY_TOPK,
};
pub use sift_pg_f2_storage::host::SIFT_SCOPE_MEAS_CAP;
#[cfg(feature = "testing")]
pub fn note_memory(name: &'static core::ffi::CStr, budget: usize, held: usize) {
    use crate::host::{sift_mem_end, sift_mem_init_sub, sift_memtrack_note};
    use sift_pg_base::abi::engine::CMemTracker;
    unsafe {
        let mut tracker = CMemTracker::default();
        sift_mem_init_sub(&mut tracker, name.as_ptr(), xact::current_context(), false, budget);
        sift_memtrack_note((&raw mut tracker).cast(), held);
        sift_mem_end(&mut tracker);
    }
}
