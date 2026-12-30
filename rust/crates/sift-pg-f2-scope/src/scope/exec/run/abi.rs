use crate::f2::cube::abi::{SiftScopeDimDescC, SiftScopeMetaC, SiftScopeMonthTableC};
use crate::f2::scope::common::SIFT_SCOPE_MEAS_CAP;
use crate::f2::scope::common::{Datum, Oid, ScopeSpecInfo};
use crate::f2::scope::exec::core::SiftScopeDimSetC;
use crate::f2::scope::store::list::meas_exec::CSiftScopeListMeasures;
pub use crate::scope::exec::views::{ScopeViewBorrowed, SpecView};
use crate::shared::{CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::{c_char, c_int, c_void};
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
    // SAFETY: Caller guarantees `sp_p` and `sc_p` are valid when non-null.
    let Some(spec) = (unsafe { SpecView::from_ptr(sp_p) }) else {
        *out = ScopeSpecInfo::default();
        return;
    };
    let sv = (!sc_p.is_null()).then(|| {
        // SAFETY: Checked non-null; caller guarantees `sc_p` is valid.
        unsafe { ScopeViewBorrowed::from_scope(sc_p) }
    });
    *out = spec.spec_info(sv.as_ref());
}
#[inline]
pub unsafe fn flat_need(
    q_p: *const crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds,
) -> bool {
    // SAFETY: Caller guarantees `q_p` is valid when non-null.
    let Some(q) = (unsafe { q_p.as_ref() }) else {
        return false;
    };
    q.has_need && q.need.dim_mask == 0 && !q.distinct
}
pub unsafe fn scope_input_layout(
    sp: &CScopeSpec,
    n_ps: i32,
    n_exprs: i32,
) -> sift_vec::scope_plan::spec_codec::ScopeInputLayout {
    let spec = SpecView::new(sp);
    let n_sets = spec
        .dim_filters()
        .iter()
        .filter(|f| f.op == SDFLT_IN_SET)
        .count() as i32;
    let mut n_dn = 0i32;
    let mut n_dfn = 0i32;
    let mut n_lkn = 0i32;
    if !sp.topk && !sp.scan {
        let dim_joins = spec.dim_joins();
        for dg in spec.dim_groups() {
            if let Ok(jk) = usize::try_from(dg.join)
                && dim_joins.get(jk).is_some_and(|dj| dj.left)
            {
                n_dn += 1;
            }
        }
        // SAFETY: `join_filter_refs` is a valid PG list on `CScopeSpec`.
        let njfr = unsafe { crate::scope::exec::run::pg::list_len(sp.join_filter_refs.cast()) };
        for r in 0..njfr {
            // SAFETY: `r < njfr`.
            let (jk, _) = unsafe {
                crate::scope::exec::run::pg::list_int_pair(sp.join_filter_refs.cast(), r)
            };
            if let Ok(jk_u) = usize::try_from(jk)
                && dim_joins
                    .get(jk_u)
                    .is_some_and(|dj| dj.left && dj.nfilters > 0)
            {
                n_dfn += 1;
            }
        }
        let lookups = spec.lookup_joins();
        for lg in spec.lookup_groups() {
            if let Ok(lk) = usize::try_from(lg.lookup)
                && lookups.get(lk).is_some_and(|l| l.left)
            {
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
