use crate::f2::cube::abi::{SiftScopeDimDescC, SiftScopeMetaC, SiftScopeMonthTableC};
use crate::f2::scope::common::SIFT_SCOPE_MEAS_CAP;
use crate::f2::scope::common::{Datum, Oid, ScopeAggDesc, ScopeDimFilterDesc, ScopeSpecInfo};
use crate::f2::scope::exec::core::SiftScopeDimSetC;
use crate::f2::scope::exec::lookup_prep::{LookupGroupSpec, LookupJoinSpec, SCOPE_LOOKUP_MAX_KEYS};
use crate::f2::scope::store::list::meas_exec::CSiftScopeListMeasures;
use crate::shared::{
    CScopeKeyGroup, CScopeSpec, SCOPE_LAYOUT_MEAS, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeShapeC,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_MAX, SAGG_MIN};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
pub use sift_pg_agg_abi::f2_scope_exec_run::CSiftMemTracker;
pub const SCOPE_FCLAUSE_DIST_DIM: i32 = 1024;
pub use crate::f2::scope::common::SCOPE_FCLAUSE_DIST_NOTNULL;
pub const SCOPE_FCLAUSE_DIM_TAG_MASK: i32 = 0xE000;
pub const SCOPE_FCLAUSE_DIM_EQ_INT: i32 = 0x4000;
pub const SCOPE_FCLAUSE_DIM_EQ_STR: i32 = 0x2000;
pub use sift_scope_plan::plan_core::SCOPE_TOPK_MAX;
pub const TOPK_KEY_LIMIT: u32 = sift_pg_agg_plan::plan::consts::SCOPE_TOPK_MAX_KEYS as u32;
pub const SDFLT_EQ_STR: u8 = 1;
pub const SDFLT_IN_SET: u8 = 7;
pub use crate::f2::consts::{
    SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN, SIFT_L2_TOPK_PARTIAL,
    SIFT_SCOPE_DELTA_ROOT_MAX, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_EM_DAY_MASKS,
    SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_NULL_FILTERED,
};
pub use crate::f2::scope::common::{SIFT_GONE_ABORT, SIFT_L2_HAS_TOPK, SIFT_SCOPE_MEMBERS_BATCH};
pub use sift_scope_plan::spec::{SCOPE_COL_KEY, SCOPE_COL_KEYS, SCOPE_COL_MONTH};
pub const SCOPE_COL_HEAP: i32 = -4;
pub const SIFT_SCOPE_DIM_JOIN_MAX_KEYS: usize = 4096;
pub const SIFT_SCOPE_KEY_REL_MAX_KEYS: usize = 65536;
pub const SIFT_SCOPE_DIM_EXT_MAX_KEYS: usize = 4096;
pub use crate::f2::consts::SIFT_SCOPE_TOPK_RINGS_CAP;
pub use crate::f2::scope::common::{
    DIST_FALLBACK_MAX_MEMBERS, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL,
};
/// C-ABI mirror of `SiftScopeJoinKeys` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeJoinKeys {
    pub nkeys: c_int,
    pub keys: *mut i64,
}
/// C-ABI mirror of `SiftScopeFilterExec` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeFilterExec {
    pub str_code: i64,
    pub str_missing: bool,
    pub set: SiftScopeDimSetC,
}
/// C-ABI mirror of `SiftScopeDimExec` (`src/col/f2/agg/ffi.h`).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct CSiftScopeDimExec {
    pub joins: *mut CSiftScopeJoinKeys,
    pub filters: *mut CSiftScopeFilterExec,
}
/// C-ABI mirror of `SiftScopeJoinExt` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
/// C-ABI mirror of `SiftScopeDimGroupExec` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeDimGroupExec {
    pub coll: Oid,
    pub typlen: i16,
    pub typbyval: bool,
    pub eq: *mut sift_abi::handles::FmgrInfo,
    pub hash: *mut sift_abi::handles::FmgrInfo,
    pub null_val: Datum,
    pub null_isnull: bool,
}
/// C-ABI mirror of `SiftScopeDerivedInput` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftScopeDerivedInput {
    pub dim: c_int,
    pub in_type: Oid,
    pub in_typmod: i32,
    pub in_collid: Oid,
}
/// C-ABI mirror of `SiftScopeDerivedDim` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeDerivedDim {
    pub state: *mut sift_abi::handles::ExprState,
    pub slot: *mut sift_abi::HostSlot,
    pub ectx: *mut sift_abi::PgExprContext,
    pub ninputs: c_int,
    pub inputs: *mut CSiftScopeDerivedInput,
}
/// C-ABI mirror of `SiftScopeDimExt` (`src/col/f2/agg/ffi.h`).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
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
sift_pg_base::from_zeros!(CSiftScopeDimExt);
pub use sift_pg_agg_exec::unnest::leaf::CPgInterval;
pub use sift_pg_agg_plan::plan::scope::dim_compose::dimension_groups::CScopeTopkDim;
#[repr(C)]
#[derive(Debug)]
pub struct CScopeStateTail {
    pub spec: *mut CScopeSpec,
    pub scopes: *mut c_void,
    pub merge: *mut c_void,
    pub rel: *mut sift_abi::HostRel,
    pub key: *mut u8,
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
    pub rcx: *mut sift_abi::HostMemCtx,
    pub row_cx: *mut sift_abi::HostMemCtx,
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
    pub scan_spec: *mut crate::shared::ExecCSiftAggSpec,
    pub inexact: bool,
    pub mode: i32,
    pub sc: *mut sift_abi::HostScope,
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
    pub query_cx: *mut c_void,
    pub derived: *mut CSiftScopeDerivedDim,
}
#[derive(Copy, Clone, Debug)]
pub struct ScopeView {
    pub meta: *const SiftScopeMetaC,
    pub entity: *const sift_abi::HostScopeEntity,
    pub parts: *mut crate::scope::store::structs::CScopeParts,
    pub rel: *mut sift_abi::HostRel,
    pub summary: *mut c_void,
    pub heap: *mut sift_abi::HostRel,
    pub snap: *mut sift_abi::HostSnap,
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
pub use crate::f2::scope::common::CSiftScopeListCubeGroup;
/// C-ABI mirror of `SiftScopeListCubeHdr` (`src/col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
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
/// C-ABI mirror of `SiftScopeListCubeKeyEntry` (`src/col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftScopeListCubeKeyEntry {
    pub scope_key: i64,
    pub off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub ncells: u32,
    pub flags: u32,
}
pub use sift_pg_f2_storage::host::{CScopeMemberArrays, CSiftScopeStorage};
/// C-ABI mirror of `SiftF2ScopeCfg` (`src/col/f2/tier/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ScopeCfg {
    pub ord: c_int,
    pub summary: sift_abi::ffi::CRelFileLocator,
    pub owner: *mut sift_abi::HostRel,
    pub spec: *const c_void,
    pub mem: *mut c_void,
    pub member_leaf: c_int,
    pub time_leaf: c_int,
    pub time_unit: i64,
    pub topk: c_int,
    pub dims: *mut sift_abi::PgList,
    pub measure_options: *mut sift_abi::PgList,
    pub buckets: *const c_void,
    pub predicate: *mut sift_abi::PgList,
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
sift_pg_base::from_zeros!(CSiftF2ScopeCfg);
pub unsafe fn read_spec_info(
    sp_p: *const CScopeSpec,
    sc_p: *const sift_abi::HostScope,
    out: &mut ScopeSpecInfo,
) {
    *out = ScopeSpecInfo::default();
    if sp_p.is_null() {
        return;
    }
    let sp = unsafe { &*sp_p };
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
        let sv = unsafe { crate::scope::exec::run::pg::scope_view(sc_p) };
        let m = unsafe { &*sv.meta };
        for d in 0..SIFT_SCOPE_DIMS_CAP {
            out.dim_kinds[d] = u32::from(m.dim_desc[d].kind);
        }
    }
}
pub fn spec_has_member_lookup(sp: &CScopeSpec) -> bool {
    if sp.nlookups <= 0 || sp.lookups.is_null() {
        return false;
    }
    for lk in unsafe { sift_pg_base::guard::opt_slice(sp.lookups, sp.nlookups as usize) } {
        for j in 0..(lk.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS) {
            if lk.keys[j].kind == sift_f2_agg::scope::merge_lookup::SCOPE_LKEY_MEMBER {
                return true;
            }
        }
    }
    false
}
#[inline]
unsafe fn spec_item<'a, T>(
    sp_p: *const CScopeSpec,
    idx: i32,
    field: impl FnOnce(&CScopeSpec) -> (*const T, i32),
) -> Option<(&'a CScopeSpec, &'a T)> {
    let sp = unsafe { sp_p.as_ref()? };
    let idx_u = usize::try_from(idx).ok()?;
    let (ptr, len) = field(sp);
    let item = unsafe { crate::guard::opt_slice(ptr, len.max(0) as usize).get(idx_u)? };
    Some((sp, item))
}
#[inline]
pub unsafe fn read_agg_desc(sp_p: *const CScopeSpec, j: i32, out: &mut ScopeAggDesc) {
    *out = ScopeAggDesc::default();
    let Some((sp, a)) = (unsafe { spec_item(sp_p, j, |sp| (sp.agg, sp.naggs)) }) else {
        return;
    };
    *out = ScopeAggDesc {
        kind: a.kind,
        fclause: a.fclause,
        attno: a.arg.attno,
        restype: a.restype,
        arg_typid: a.arg.typid,
        arg_scale: a.arg.scale,
        is_map: sp.map_each && j < 32 && ((sp.map_agg_mask >> (j as u32)) & 1) != 0,
    };
}
pub unsafe fn read_dim_filter_desc(
    sp_p: *const CScopeSpec,
    sc_p: *const sift_abi::HostScope,
    dx_p: *const CSiftScopeDimExec,
    f: i32,
    out: &mut ScopeDimFilterDesc,
) {
    unsafe {
        const SDFLT_JOIN_KEYS: u8 = 4;
        let (Some((sp, flt)), Some(dx)) = (
            spec_item(sp_p, f, |sp| (sp.dim_filters, sp.ndim_filters)),
            dx_p.as_ref(),
        ) else {
            return;
        };
        if sc_p.is_null() {
            return;
        }
        let sv = crate::scope::exec::run::pg::scope_view(sc_p);
        let (Some(fe), Some(m)) = (
            crate::guard::opt_slice(dx.filters, sp.ndim_filters as usize).get(f as usize),
            sv.meta.as_ref(),
        ) else {
            return;
        };
        let (jkeys, jnkeys) = if flt.op == SDFLT_JOIN_KEYS && !dx.joins.is_null() && flt.ival >= 0 {
            let jk = &*dx.joins.add(flt.ival as usize);
            (jk.keys.cast_const(), jk.nkeys)
        } else {
            (ptr::null(), 0)
        };
        let kind = m
            .dim_desc
            .get(flt.dim as usize)
            .map_or(0, |d| u32::from(d.kind));
        *out = ScopeDimFilterDesc {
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
        };
    }
}
pub unsafe fn read_lookup_join_spec(sp_p: *const CScopeSpec, k: i32, out: &mut LookupJoinSpec) {
    *out = LookupJoinSpec::default();
    let Some((_, lk)) = (unsafe { spec_item(sp_p, k, |sp| (sp.lookups, sp.nlookups)) }) else {
        return;
    };
    *out = LookupJoinSpec {
        nkeys: lk.nkeys,
        nout: lk.nout,
        left: lk.left,
        ..LookupJoinSpec::default()
    };
    for j in 0..(lk.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS) {
        out.key_kind[j] = lk.keys[j].kind;
        out.key_dim[j] = lk.keys[j].dim;
        out.key_coll[j] = lk.keys[j].coll;
    }
}
pub unsafe fn read_lookup_group_spec(sp_p: *const CScopeSpec, s: i32, out: &mut LookupGroupSpec) {
    let Some((_, lg)) = (unsafe { spec_item(sp_p, s, |sp| (sp.lookup_groups, sp.nlookup_groups)) })
    else {
        return;
    };
    *out = LookupGroupSpec {
        lookup: lg.lookup,
        attr: lg.attr,
        is_key: lg.is_key,
        has_map_key: lg.has_map_key,
        typid: lg.r#type,
        coll: lg.coll,
    };
}
pub unsafe fn spec_has_agg_kind(sp_p: *const CScopeSpec, distinct: bool) -> bool {
    unsafe {
        if sp_p.is_null() {
            return false;
        }
        let sp = &*sp_p;
        for a in sift_pg_base::guard::opt_slice(sp.agg, sp.naggs.max(0) as usize) {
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
}
#[inline]
pub unsafe fn spec_is_scalar(sp_p: *const CScopeSpec) -> bool {
    if sp_p.is_null() {
        return false;
    }
    let sp = unsafe { &*sp_p };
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
#[inline]
pub unsafe fn flat_need(
    q_p: *const crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds,
) -> bool {
    if q_p.is_null() {
        return false;
    }
    let q = unsafe { &*q_p };
    q.has_need && q.need.dim_mask == 0 && !q.distinct
}
#[inline]
pub unsafe fn key_rel_group_at(sp: &CScopeSpec, c: usize) -> CScopeKeyGroup {
    unsafe { *sp.key_rel_groups.cast::<CScopeKeyGroup>().add(c) }
}
pub unsafe fn scope_input_layout(
    sp: &CScopeSpec,
    n_ps: i32,
    n_exprs: i32,
) -> sift_vec::scope_plan::spec_codec::ScopeInputLayout {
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
        let njfr = unsafe { crate::scope::exec::run::pg::list_len(sp.join_filter_refs.cast()) };
        for r in 0..njfr {
            let (jk, _) = unsafe {
                crate::scope::exec::run::pg::list_int_pair(sp.join_filter_refs.cast(), r)
            };
            let dj = unsafe { &*sp.dim_joins.add(jk as usize) };
            if dj.left && dj.nfilters > 0 {
                n_dfn += 1;
            }
        }
        for lg in unsafe {
            sift_pg_base::guard::opt_slice(sp.lookup_groups, sp.nlookup_groups.max(0) as usize)
        } {
            if unsafe { (*sp.lookups.add(lg.lookup as usize)).left } {
                n_lkn += if lg.has_map_key { sp.nmap_active } else { 1 };
            }
        }
    }
    let layout_params = sift_vec::scope_plan::spec_codec::InputLayoutParams {
        n_sets,
        n_dim_nulls: n_dn,
        n_dim_flt_nulls: n_dfn,
        n_lookup_nulls: n_lkn,
        n_ps,
        n_exprs,
        scan: sp.scan,
        has_member_cover: sp.has_member_cover,
        offset: sp.offset,
        limit: sp.limit,
        topk: sp.topk,
        nhi: sp.nhi,
        nlo: sp.nlo,
        key_given: sp.key_given,
        nlookups: sp.nlookups,
        has_member_rel: sp.has_member_rel,
        key_rel: sp.key_rel,
        ndim_joins: sp.ndim_joins,
        nperiods: sp.nperiods,
    };
    sift_vec::scope_plan::spec_codec::compute_input_layout(layout_params).unwrap_or_else(|_| {
        sift_vec::scope_plan::spec_codec::ScopeInputLayout {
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
#[inline]
pub const fn to_f2b_span(s: ScopeSpanC) -> crate::f2::scope::store::caches::CSiftScopeSpan {
    crate::f2::scope::store::caches::CSiftScopeSpan {
        all: s.all,
        hi_open: s.hi_open,
        pad: [0; 6],
        lo: s.lo,
        hi: s.hi,
    }
}
