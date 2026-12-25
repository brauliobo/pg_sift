//! Verified `#[repr(C)]` ABI mirrors and direct `CScopeSpec` readers for
//! F2 scope & two_scope execution.

#![allow(missing_debug_implementations)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_MAX, SAGG_MIN};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;

const SIFT_SCOPE_MEAS_CAP: usize = 128;

use crate::agg_plan_ffi::scope_abi::{CScopeKeyGroup, CScopeSpec, SCOPE_LAYOUT_MEAS};
use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2a_cube_ffi::abi::{SiftScopeDimDescC, SiftScopeMetaC, SiftScopeMonthTableC};
use crate::f2b_scope_ffi::list_meas_exec_ffi::CSiftScopeListMeasures;
use crate::f2f_scope_unnest_ffi::scope_core::SiftScopeDimSetC;
use crate::r3_f2su_ffi::scope_lookup_prep::{
    R3LookupGroupSpec, R3LookupJoinSpec, SCOPE_LOOKUP_MAX_KEYS,
};
use crate::r3_f2su_ffi::{Datum, Oid, R3ScopeAggDesc, R3ScopeDimFilterDesc, R3ScopeSpecInfo};

pub const SCOPE_FCLAUSE_DIST_DIM: i32 = 1024;
pub const SCOPE_FCLAUSE_DIST_NOTNULL: i32 = 0x0800;
pub const SCOPE_FCLAUSE_DIM_TAG_MASK: i32 = 0xE000;
pub const SCOPE_FCLAUSE_DIM_EQ_INT: i32 = 0x4000;
pub const SCOPE_FCLAUSE_DIM_EQ_STR: i32 = 0x2000;
pub const SCOPE_TOPK_MAX: i64 = 1000;
pub const SCOPE_TOPK_MAX_KEYS: u32 = 64;
pub const SDFLT_EQ_STR: u8 = 1;
pub const SDFLT_IN_SET: u8 = 7;
pub const SIFT_L2_HAS_TOPK: u32 = 2;
pub const SIFT_L2_TOPK_PARTIAL: u32 = 32;
pub const SIFT_L2_NULL_TIME_KNOWN: u32 = 64;
pub const SIFT_L2_HAS_NULL_TIME: u32 = 128;
pub const SIFT_SMETA_NULL_FILTERED: u32 = 64;
pub const SIFT_SMETA_DUAL_EXCL: u32 = 16384;
pub const SIFT_SMETA_ENTITY_MONTH: u32 = 32768;
pub const SIFT_SMETA_EM_DAY_MASKS: u32 = 33_554_432;
pub const SIFT_SCOPE_MEMBERS_BATCH: usize = 256;
pub const SIFT_SCOPE_DELTA_ROOT_MAX: u64 = 2048;
pub const SIFT_GONE_ABORT: i32 = 3;
pub const SCOPE_COL_KEY: i32 = -1;
pub const SCOPE_COL_MONTH: i32 = -2;
pub const SCOPE_COL_KEYS: i32 = -3;
pub const SCOPE_COL_HEAP: i32 = -4;
pub const SCOPE_COL_MEMBER: i32 = -5;
pub const SIFT_SCOPE_DIM_JOIN_MAX_KEYS: usize = 4096;
pub const SIFT_SCOPE_KEY_REL_MAX_KEYS: usize = 65536;
pub const SIFT_SCOPE_DIM_EXT_MAX_KEYS: usize = 4096;
pub const DIST_FALLBACK_MAX_MEMBERS: u32 = 512;
pub const SIFT_SCOPE_TOPK_RINGS_CAP: usize = 4;
pub const SIFT_SLC_MAX_GROUPS: usize = 4;
pub const SIFT_SLC_MAX_STR: usize = 3;
pub const SIFT_SLC_MAX_VAL: usize = 2;

/// C-ABI mirror of `SiftScopeJoinKeys` (`src/col/f2/agg/scope/int.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeJoinKeys {
    pub nkeys: c_int,
    pub keys: *mut i64,
}

/// C-ABI mirror of `SiftScopeFilterExec` (`src/col/f2/agg/scope/int.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeFilterExec {
    pub str_code: i64,
    pub str_missing: bool,
    pub set: SiftScopeDimSetC,
}

/// C-ABI mirror of `SiftScopeDimExec` (`src/col/f2/agg/scope/int.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeDimExec {
    pub joins: *mut CSiftScopeJoinKeys,
    pub filters: *mut CSiftScopeFilterExec,
}

/// C-ABI mirror of `SiftScopeJoinExt` (`src/col/f2/agg/scope/topn_ext.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeJoinExt {
    pub active_fks: *mut i64,
    pub n_active_fks: c_int,
    pub n_out: c_int,
    pub pk_mask: u32,
    pub pk_keys: *mut i64,
    pub pk_used: *mut u8,
    pub pk_vals: *mut Datum,
    pub pk_nulls: *mut bool,
    pub filter_keys: *mut *mut i64,
    pub filter_nkeys: *mut c_int,
    pub filter_nulls: *mut bool,
}

/// C-ABI mirror of `SiftScopeDimGroupExec` (`src/col/f2/agg/scope/topn_ext.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeDimGroupExec {
    pub coll: Oid,
    pub typlen: i16,
    pub typbyval: bool,
    pub eq: *mut c_void,
    pub hash: *mut c_void,
    pub null_val: Datum,
    pub null_isnull: bool,
}

/// C-ABI mirror of `SiftScopeDerivedInput` (`src/col/f2/agg/scope/topn_ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftScopeDerivedInput {
    pub dim: c_int,
    pub in_type: Oid,
    pub in_typmod: i32,
    pub in_collid: Oid,
}

/// C-ABI mirror of `SiftScopeDerivedDim` (`src/col/f2/agg/scope/topn_ext.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeDerivedDim {
    pub state: *mut c_void,
    pub slot: *mut c_void,
    pub ectx: *mut c_void,
    pub ninputs: c_int,
    pub inputs: *mut CSiftScopeDerivedInput,
}

/// C-ABI mirror of `SiftScopeDimExt` (`src/col/f2/agg/scope/topn_ext.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeDimExt {
    pub use_ext: bool,
    pub joins: *mut CSiftScopeJoinExt,
    pub groups: *mut CSiftScopeDimGroupExec,
    pub derived: *mut CSiftScopeDerivedDim,
    pub fclause_code: *mut i64,
    pub fclause_missing: *mut bool,
    pub cur_kr_vals: *mut Datum,
    pub cur_kr_nulls: *mut bool,
    pub w_cur: *const ScopeMonthWindowC,
    pub lookup: *mut c_void,
}

/// C-ABI mirror of `ScopeTopkDim` (`src/agg/scope/scope.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CScopeTopkDim {
    pub left: bool,
    pub pk_index: Oid,
    pub fk_col: c_int,
    pub fk_att: i16,
    pub fk_type: Oid,
    pub quals: *mut c_void,
}

/// C-ABI mirror of PostgreSQL `Interval` (`src/include/datatype/timestamp.h`).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CPgInterval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

/// C-ABI mirror of `SiftMemTracker` (`src/core/memtrack.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftMemTracker {
    pub name: *const c_char,
    pub root_cx: *mut c_void,
    pub cls: u32,
    pub budget: usize,
    pub soft_limit: usize,
    pub hard_limit: usize,
    pub peak_bytes: usize,
    pub checks: u64,
    pub sample_mask: u32,
    pub sample_cnt: u32,
    pub last_used: usize,
    pub admitted_bytes: usize,
    pub admit_denied: bool,
    pub owns_cx: bool,
    pub parent: *mut c_void,
    pub base: usize,
}

/// Tail of the PG scope custom-scan state starting at the `spec` pointer.
/// Offset from the enclosing `CustomScanState` is resolved dynamically in C via `f2s_pg_state_tail`.
#[repr(C)]
pub struct CScopeStateTail {
    pub spec: *mut CScopeSpec,
    pub scopes: *mut c_void,
    pub merge: *mut c_void,
    pub rel: *mut c_void,
    pub key: *mut c_void,
    pub key_type: Oid,
    pub km: *mut c_void,
    pub lo: *mut *mut c_void,
    pub lo_type: *mut Oid,
    pub hi: *mut *mut c_void,
    pub hi_type: *mut Oid,
    pub limit: *mut c_void,
    pub offset: *mut c_void,
    pub member_cover: *mut c_void,
    pub member_cover_type: Oid,
    pub rcx: *mut c_void,
    pub row_cx: *mut c_void,
    pub ts: *mut c_void,
    pub ts_slot: *mut c_void,
    pub mt: CSiftMemTracker,
    pub mt_init: bool,
    pub started: bool,
    pub from_summary: bool,
    pub emit_key: bool,
    pub vals: *mut *mut Datum,
    pub nulls: *mut *mut bool,
    pub nrows: c_int,
    pub cap_rows: c_int,
    pub at: c_int,
    pub keys_read: u64,
    pub merged_keys: i64,
    pub nkeys: i64,
    pub fallback: *const c_char,
    pub scan_spec: *mut crate::agg1_exec_ffi::abi::CSiftAggSpec,
    pub inexact: bool,
    pub mode: i32,
    pub sc: *mut c_void,
    pub dx: CSiftScopeDimExec,
    pub dim_ext: CSiftScopeDimExt,
    pub lookup: *mut c_void,
    pub time_grain: u32,
    pub period: c_int,
    pub heap_fetches: u64,
    pub cur_kr_vals: *mut Datum,
    pub cur_kr_nulls: *mut bool,
    pub kr_vals: *mut *mut Datum,
    pub kr_nulls: *mut *mut bool,
    pub kr_mt: *mut SiftScopeMonthTableC,
    pub buf_cubes: bool,
    pub pcubes: *mut SiftScopeCubeAccC,
    pub pkey: *mut i64,
    pub pmonth: *mut i32,
    pub npending: c_int,
    pub cap_pending: c_int,
    pub w_cur: *const ScopeMonthWindowC,
    pub dset1_meas: c_int,
    pub member_key_datum: Datum,
    pub member_is_null: bool,
}

/// Snapshot returned by `f2s_pg_scope_view`.
#[derive(Copy, Clone)]
pub struct ScopeView {
    pub meta: *const SiftScopeMetaC,
    pub entity: *const c_void,
    pub parts: *mut c_void,
    pub rel: *mut c_void,
    pub summary: *mut c_void,
    pub heap: *mut c_void,
    pub snap: *mut c_void,
    pub changed: *const i64,
    pub patched_leaves: *const bool,
    pub added: *const c_void,
    pub gone: *const c_void,
    pub bin_cut: *const [f64; 2],
    pub added_rows: *const c_void,
    pub added_member: *const i64,
    pub added_run_first: *const u32,
    pub parts_shape: SiftScopeShapeC,
    pub nchanged: u32,
    pub dset_filter_meas: i32,
    pub member_leaf: i32,
    pub flags: u32,
}

impl ScopeView {
    #[inline]
    pub const fn has_added_cube(&self) -> bool {
        (self.flags & 1) != 0
    }
    #[inline]
    pub const fn has_members_cubes(&self) -> bool {
        (self.flags & 2) != 0
    }
    #[inline]
    pub const fn has_member_cube(&self) -> bool {
        (self.flags & 4) != 0
    }
    #[inline]
    pub const fn any_dirty(&self) -> bool {
        (self.flags & 8) != 0
    }
    #[inline]
    pub const fn need_summary_excl(&self) -> bool {
        (self.flags & 16) != 0
    }
}

/// C-ABI mirror of `SiftScopeListCubeGroup` (`src/col/f2/cube/list_cube.h`).
#[repr(C)]
#[derive(Copy, Clone, Default)]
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

/// C-ABI mirror of `SiftScopeListCubeHdr` (`src/col/f2/cube/list_cube.h`).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftScopeListCubeHdr {
    pub magic: u32,
    pub version: u16,
    pub ngroups: u16,
    pub nkeys: u32,
    pub nstrings: u32,
    pub flags: u32,
    pub pad: u32,
    pub groups_off: u64,
    pub dict_off: u64,
    pub dict_bytes: u64,
    pub key_dir_off: u64,
    pub payload_off: u64,
}

/// C-ABI mirror of `SiftScopeListCubeKeyEntry` (`src/col/f2/cube/list_cube.h`).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftScopeListCubeKeyEntry {
    pub scope_key: i64,
    pub off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub ncells: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftScopeStorage` (`src/col/f2/scope/storage.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeStorage {
    pub base: *mut c_void,
    pub summaries: *mut c_void,
    pub summary_gen: u64,
    pub build: *mut c_void,
    pub publication_cost: u64,
}

/// C-ABI mirror of `SiftScopeMembers` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftScopeMembers {
    pub n: u32,
    pub member: *mut Datum,
    pub nkeys: *mut u32,
}

/// C-ABI mirror of `SiftF2ScopeCfg` (`src/col/f2/scope/int.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftF2ScopeCfg {
    pub ord: c_int,
    pub summary: sift_abi::ffi::CRelFileLocator,
    pub owner: *mut c_void,
    pub spec: *const c_void,
    pub mem: *mut c_void,
    pub member_leaf: c_int,
    pub time_leaf: c_int,
    pub time_unit: i64,
    pub topk: c_int,
    pub dims: *mut c_void,
    pub measure_options: *mut c_void,
    pub buckets: *const c_void,
    pub predicate: *mut c_void,
    pub explicit_dims: bool,
    pub explicit_measures: bool,
    pub explicit_rings: bool,
    pub store_l0: bool,
    pub shape: SiftScopeShapeC,
    pub nrings: c_int,
    pub ring_leaf: [c_int; SIFT_SCOPE_TOPK_RINGS_CAP - 1],
    pub ring_unit: [i64; SIFT_SCOPE_TOPK_RINGS_CAP - 1],
    pub meas_leaf: [c_int; SIFT_SCOPE_MEAS_CAP],
    pub path_meas: SiftMeasMaskC,
    pub map_meas: *const c_void,
    pub list_meas: *const CSiftScopeListMeasures,
    pub list_slot_mask: SiftMeasMaskC,
    pub dset_filter_meas: c_int,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
    pub dim_leaf: [c_int; SIFT_SCOPE_DIMS_CAP],
    pub dim_desc: [SiftScopeDimDescC; SIFT_SCOPE_DIMS_CAP],
    pub report_progress: bool,
    pub run: *const c_void,
}

/// Direct Rust reader replacing `r3_pg_scope_spec_info`.
///
/// # Safety
/// `sp` must be null or a valid `CScopeSpec`; `sc` must be null or a valid `SiftF2Scope`.
pub unsafe fn read_spec_info(sp_p: *const c_void, sc_p: *const c_void, out: &mut R3ScopeSpecInfo) {
    *out = R3ScopeSpecInfo::default();
    if sp_p.is_null() {
        return;
    }
    // SAFETY: `sp_p` is a valid `CScopeSpec`.
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    out.ncols = sp.ncols;
    out.naggs = sp.naggs;
    out.ngroup_dims = sp.ngroup_dims;
    out.ngroup_key_dims = sp.ngroup_key_dims;
    out.ndim_filters = sp.ndim_filters;
    out.nlookups = sp.nlookups;
    out.nlookup_groups = sp.nlookup_groups;
    out.nlookup_key_groups = sp.nlookup_key_groups;
    out.nmap_groups = sp.nmap_groups;
    out.nmap_active = sp.nmap_active;
    out.nbin_bands = sp.nbin_bands;
    out.bin_band_meas = sp.bin_band_meas;
    out.nkey_rel_groups = sp.nkey_rel_groups;
    out.use_rollup = sp.use_rollup;
    out.excl_col = sp.excl_col;
    out.dim_mask = sp.dim_mask;
    out.map_agg_mask = sp.map_agg_mask;
    out.time_type = sp.time_type;
    out.key_type = sp.key_type;
    out.by_key = sp.by_key;
    out.by_member = sp.by_member;
    out.by_month = sp.by_month;
    out.month_utc = sp.month_utc;
    out.month_zoned = sp.month_zoned;
    out.month_shifted = sp.month_shifted;
    out.shift_months = sp.shift_months;
    out.grouped_const = sp.grouped_const;
    out.has_dim_usage = sp.has_dim_usage;
    out.map_each = sp.map_each;
    out.map_distinct_id = sp.map_distinct_id;
    out.keys_bound = sp.key_given || sp.key_rel;
    out.keys_listed = sp.key_array || sp.key_rel;
    out.has_member_lookup = spec_has_member_lookup(sp);
    out.list_cube = sp.list_cube;
    out.topk = sp.topk;
    out.has_member_cover_any = sp.has_member_cover || sp.has_member_rel || sp.has_cover_probe;
    out.nperiods = sp.nperiods;
    out.nlo = sp.nlo;
    out.nhi = sp.nhi;
    out.map_slots[..SCOPE_LAYOUT_MEAS].copy_from_slice(&sp.map_slots);
    if !sc_p.is_null() {
        let sv = unsafe { super::pg_leaf::scope_view(sc_p) };
        // SAFETY: `sv.meta` is a valid `SiftScopeMetaC`.
        let m = unsafe { &*sv.meta };
        for d in 0..SIFT_SCOPE_DIMS_CAP {
            out.dim_kinds[d] = u32::from(m.dim_desc[d].kind);
        }
    }
}

/// Checks whether any lookup join in `sp` has a `SCOPE_LKEY_MEMBER` key.
pub fn spec_has_member_lookup(sp: &CScopeSpec) -> bool {
    if sp.nlookups <= 0 || sp.lookups.is_null() {
        return false;
    }
    for k in 0..(sp.nlookups as usize) {
        // SAFETY: `k < sp.nlookups`.
        let lk = unsafe { &*sp.lookups.add(k) };
        for j in 0..(lk.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS) {
            if lk.keys[j].kind == sift_f2_agg::scope::r3_exec::SCOPE_LKEY_MEMBER {
                return true;
            }
        }
    }
    false
}

/// Direct Rust reader replacing `r3_pg_scope_agg_desc`.
///
/// # Safety
/// `sp_p` must be a valid `CScopeSpec` with `0 <= j < sp.naggs`.
#[inline]
pub unsafe fn read_agg_desc(sp_p: *const c_void, j: i32, out: &mut R3ScopeAggDesc) {
    // SAFETY: `sp_p` and `j` are valid.
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    // SAFETY: `j < sp.naggs`.
    let a = unsafe { &*sp.agg.add(j as usize) };
    *out = R3ScopeAggDesc {
        kind: a.kind,
        fclause: a.fclause,
        attno: a.arg.attno,
        restype: a.restype,
        arg_typid: a.arg.typid,
        arg_scale: a.arg.scale,
        is_map: sp.map_each && j < 32 && ((sp.map_agg_mask >> (j as u32)) & 1) != 0,
    };
}

/// Direct Rust reader replacing `r3_pg_scope_col_at`.
///
/// # Safety
/// `sp_p` must be a valid `CScopeSpec` with `0 <= i < sp.ncols`.
#[inline]
pub unsafe fn read_col_at(sp_p: *const c_void, i: i32) -> i32 {
    // SAFETY: `sp_p` and `i` are valid.
    unsafe { *(*sp_p.cast::<CScopeSpec>()).col.add(i as usize) }
}

/// Direct Rust reader replacing `r3_pg_scope_dim_filter_desc`.
///
/// # Safety
/// `sp_p`, `sc_p`, `dx_p` must be valid pointers with `0 <= f < sp.ndim_filters`.
pub unsafe fn read_dim_filter_desc(
    sp_p: *const c_void,
    sc_p: *const c_void,
    dx_p: *const c_void,
    f: i32,
    out: &mut R3ScopeDimFilterDesc,
) {
    const SDFLT_JOIN_KEYS: u8 = 4;
    // SAFETY: caller guarantees valid pointers.
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let dx = unsafe { &*dx_p.cast::<CSiftScopeDimExec>() };
    let sv = unsafe { super::pg_leaf::scope_view(sc_p) };
    let flt = unsafe { &*sp.dim_filters.add(f as usize) };
    let fe = unsafe { &*dx.filters.add(f as usize) };
    let m = unsafe { &*sv.meta };
    let (jkeys, jnkeys) = if flt.op == SDFLT_JOIN_KEYS {
        // SAFETY: `flt.ival` indexes `dx.joins`.
        let jk = unsafe { &*dx.joins.add(flt.ival as usize) };
        (jk.keys.cast_const(), jk.nkeys)
    } else {
        (ptr::null(), 0)
    };
    *out = R3ScopeDimFilterDesc {
        dim: flt.dim,
        op: flt.op,
        neg: flt.neg != 0,
        ival: flt.ival,
        kind: u32::from(m.dim_desc[flt.dim as usize].kind),
        str_code: fe.str_code,
        str_missing: fe.str_missing,
        join_keys: jkeys,
        join_nkeys: jnkeys,
        set_ptr: ptr::addr_of!(fe.set),
    };
}

/// Direct Rust reader replacing `r3_pg_lookup_join_spec`.
///
/// # Safety
/// `sp_p` must be valid with `0 <= k < sp.nlookups`.
pub unsafe fn read_lookup_join_spec(sp_p: *const c_void, k: i32, out: &mut R3LookupJoinSpec) {
    // SAFETY: `sp_p` and `k` are valid.
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let lk = unsafe { &*sp.lookups.add(k as usize) };
    *out = R3LookupJoinSpec {
        nkeys: lk.nkeys,
        nout: lk.nout,
        left: lk.left,
        ..R3LookupJoinSpec::default()
    };
    for j in 0..(lk.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS) {
        out.key_kind[j] = lk.keys[j].kind;
        out.key_dim[j] = lk.keys[j].dim;
        out.key_coll[j] = lk.keys[j].coll;
    }
}

/// Direct Rust reader replacing `r3_pg_lookup_group_spec`.
///
/// # Safety
/// `sp_p` must be valid with `0 <= s < sp.nlookup_groups`.
pub unsafe fn read_lookup_group_spec(sp_p: *const c_void, s: i32, out: &mut R3LookupGroupSpec) {
    // SAFETY: `sp_p` and `s` are valid.
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let lg = unsafe { &*sp.lookup_groups.add(s as usize) };
    *out = R3LookupGroupSpec {
        lookup: lg.lookup,
        attr: lg.attr,
        is_key: lg.is_key,
        has_map_key: lg.has_map_key,
        typid: lg.r#type,
        coll: lg.coll,
    };
}

/// Direct Rust reader replacing `sift_f2_scope_has_agg_kind`.
///
/// # Safety
/// `sp_p` must be a valid `CScopeSpec`.
pub unsafe fn spec_has_agg_kind(sp_p: *const c_void, distinct: bool) -> bool {
    // SAFETY: `sp_p` is valid.
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    for j in 0..(sp.naggs.max(0) as usize) {
        // SAFETY: `j < sp.naggs`.
        let a = unsafe { &*sp.agg.add(j) };
        let hit = if distinct {
            a.kind == SAGG_COUNT_DISTINCT && a.fclause != SCOPE_FCLAUSE_DIST_DIM
        } else {
            a.kind == SAGG_MIN || a.kind == SAGG_MAX
        };
        if hit {
            return true;
        }
    }
    false
}

/// Direct Rust reader replacing `sift_f2_scope_is_scalar`.
///
/// # Safety
/// `sp_p` must be a valid `CScopeSpec`.
#[inline]
pub unsafe fn spec_is_scalar(sp_p: *const c_void) -> bool {
    // SAFETY: `sp_p` is valid.
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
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

/// Direct Rust reader replacing `sift_f2_scope_flat_need`.
///
/// # Safety
/// `q_p` must be a valid `CSiftScopeQueryNeeds`.
#[inline]
pub unsafe fn flat_need(q_p: *const c_void) -> bool {
    // SAFETY: `q_p` is a valid `CSiftScopeQueryNeeds`.
    let q = unsafe { &*q_p.cast::<crate::f2b_scope_ffi::delta_serve::CSiftScopeQueryNeeds>() };
    q.has_need && q.need.dim_mask == 0 && !q.distinct
}

/// Reads `sp.key_rel_groups[c]`.
///
/// # Safety
/// `sp` and `c` must be valid.
#[inline]
pub unsafe fn key_rel_group_at(sp: &CScopeSpec, c: usize) -> CScopeKeyGroup {
    // SAFETY: caller guarantees `c < sp.nkey_rel_key_groups`.
    unsafe { *sp.key_rel_groups.cast::<CScopeKeyGroup>().add(c) }
}

/// Computes `ScopeInputLayout` identically to `sift_agg_scope_input_layout` (`src/agg/scope/path.c`).
///
/// # Safety
/// `sp` must be a valid `CScopeSpec`.
pub unsafe fn scope_input_layout(
    sp: &CScopeSpec,
    n_ps: i32,
    n_exprs: i32,
) -> sift_vec::scope_plan_ops::spec_codec::ScopeInputLayout {
    let mut n_sets = 0i32;
    let mut n_dn = 0i32;
    let mut n_dfn = 0i32;
    let mut n_lkn = 0i32;
    for f in 0..(sp.ndim_filters.max(0) as usize) {
        if unsafe { (*sp.dim_filters.add(f)).op } == SDFLT_IN_SET {
            n_sets += 1;
        }
    }
    if !sp.topk && !sp.scan {
        for s in 0..(sp.ngroup_dims.max(0) as usize) {
            let jk = unsafe { (*sp.dim_groups.add(s)).join };
            if jk >= 0 && unsafe { (*sp.dim_joins.add(jk as usize)).left } {
                n_dn += 1;
            }
        }
        let njfr = unsafe { super::pg_leaf::list_len(sp.join_filter_refs) };
        for r in 0..njfr {
            let (jk, _) = unsafe { super::pg_leaf::list_int_pair(sp.join_filter_refs, r) };
            let dj = unsafe { &*sp.dim_joins.add(jk as usize) };
            if dj.left && dj.nfilters > 0 {
                n_dfn += 1;
            }
        }
        for s in 0..(sp.nlookup_groups.max(0) as usize) {
            let lg = unsafe { &*sp.lookup_groups.add(s) };
            if unsafe { (*sp.lookups.add(lg.lookup as usize)).left } {
                n_lkn += if lg.has_map_key { sp.nmap_active } else { 1 };
            }
        }
    }
    sift_vec::scope_plan_ops::spec_codec::compute_input_layout(
        sift_vec::scope_plan_ops::spec_codec::InputLayoutParams {
            nperiods: sp.nperiods,
            ndim_joins: sp.ndim_joins,
            key_rel: sp.key_rel,
            has_member_rel: sp.has_member_rel,
            nlookups: sp.nlookups,
            key_given: sp.key_given,
            nlo: sp.nlo,
            nhi: sp.nhi,
            n_sets,
            n_dim_nulls: n_dn,
            n_dim_flt_nulls: n_dfn,
            n_lookup_nulls: n_lkn,
            topk: sp.topk,
            limit: sp.limit,
            offset: sp.offset,
            has_member_cover: sp.has_member_cover,
            scan: sp.scan,
            n_ps,
            n_exprs,
        },
    )
    .unwrap_or_else(|_| {
        // Fallback unreachable when planner built valid layout.
        sift_vec::scope_plan_ops::spec_codec::ScopeInputLayout {
            ps_dim_joins: (1, sp.ndim_joins),
            ps_key_rel: -1,
            ps_member_rel: -1,
            ps_lookups: (1, sp.nlookups),
            expr_key: -1,
            expr_lo: (0, 0),
            expr_hi: (0, 0),
            expr_dim_sets: (0, 0),
            expr_dim_nulls: (0, 0),
            expr_dim_flt_nulls: (0, 0),
            expr_lookup_nulls: (0, 0),
            expr_limit: -1,
            expr_offset: -1,
            expr_member_cover: -1,
            expr_scan_params: (0, 0),
            n_exprs: 0,
        }
    })
}

/// Helper converting `ScopeSpanC` (`sift_f2_agg`) to `CSiftScopeSpan` (`f2b_scope_ffi`).
#[inline]
pub const fn to_f2b_span(s: ScopeSpanC) -> crate::f2b_scope_ffi::scope_caches::CSiftScopeSpan {
    crate::f2b_scope_ffi::scope_caches::CSiftScopeSpan {
        all: s.all,
        hi_open: s.hi_open,
        pad: [0; 6],
        lo: s.lo,
        hi: s.hi,
    }
}

/// Helper converting `ScopeSpanC` (`sift_f2_agg`) to `SiftScopeSpanC` (`f2a_cube_ffi`).
#[inline]
pub const fn to_f2a_span(s: ScopeSpanC) -> crate::f2a_cube_ffi::abi::SiftScopeSpanC {
    crate::f2a_cube_ffi::abi::SiftScopeSpanC {
        all: s.all,
        hi_open: s.hi_open,
        lo: s.lo,
        hi: s.hi,
    }
}
