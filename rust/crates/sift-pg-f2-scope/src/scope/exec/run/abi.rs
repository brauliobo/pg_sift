use crate::f2::cube::abi::SiftScopeMonthTableC;
pub use crate::f2::scope::common::SCOPE_FCLAUSE_DIST_NOTNULL;
use crate::f2::scope::common::SiftScopeDimSetC;
use crate::f2::scope::common::{Datum, Oid};
pub use crate::scope::exec::views::SpecView;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, SiftScopeCubeAccC};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
pub use sift_f2_scope_store::exec_run_abi_types::{
    CSiftScopeListCubeHdr, CSiftScopeListCubeKeyEntry, SCOPE_COL_HEAP, SCOPE_FCLAUSE_DIM_TAG_MASK,
    SCOPE_FCLAUSE_DIST_DIM, SDFLT_IN_SET, SIFT_SCOPE_DIM_EXT_MAX_KEYS, SIFT_SCOPE_DIM_JOIN_MAX_KEYS,
    SIFT_SCOPE_KEY_REL_MAX_KEYS,
};
use sift_host::SiftError;
pub use sift_pg_agg_abi::f2_scope_exec_run::CSiftMemTracker;
pub const SCOPE_FCLAUSE_DIM_EQ_INT: i32 = 0x4000;
pub const SCOPE_FCLAUSE_DIM_EQ_STR: i32 = 0x2000;
pub use sift_scope_plan::plan_core::SCOPE_TOPK_MAX;
pub const TOPK_KEY_LIMIT: u32 = sift_pg_agg_plan::plan::consts::SCOPE_TOPK_MAX_KEYS as u32;
pub const SDFLT_EQ_STR: u8 = 1;
pub use crate::f2::consts::SIFT_SCOPE_TOPK_RINGS_CAP;
pub use crate::f2::consts::{
    SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN, SIFT_L2_TOPK_PARTIAL, SIFT_SCOPE_DELTA_ROOT_MAX,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_NULL_FILTERED,
};
pub use crate::f2::scope::common::{
    DIST_FALLBACK_MAX_MEMBERS, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL,
};
pub use crate::f2::scope::common::{SIFT_GONE_ABORT, SIFT_L2_HAS_TOPK, SIFT_SCOPE_MEMBERS_BATCH};
pub use sift_scope_plan::spec::{SCOPE_COL_KEY, SCOPE_COL_KEYS, SCOPE_COL_MONTH};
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
    pub eq: *mut sift_pg_sys::pg::FmgrInfo,
    pub hash: *mut sift_pg_sys::pg::FmgrInfo,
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
    pub state: *mut sift_pg_sys::pg::ExprState,
    pub slot: *mut sift_abi::HostSlot,
    pub ectx: *mut sift_abi::PgExprContext,
    pub ninputs: c_int,
    pub inputs: *mut CSiftScopeDerivedInput,
}
impl CSiftScopeDerivedDim {
    pub const NONE: Self = Self {
        state: ptr::null_mut(),
        slot: ptr::null_mut(),
        ectx: ptr::null_mut(),
        ninputs: 0,
        inputs: ptr::null_mut(),
    };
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
    pub lookup: *mut crate::scope::exec::lookup_prep::LookupState,
}
sift_pg_base::from_zeros!(CSiftScopeDimExt);
pub use sift_pg_agg_plan::plan::scope::dim_compose::dimension_groups::CScopeTopkDim;
#[repr(C)]
#[derive(Debug)]
pub struct CScopeStateTail {
    pub spec: *mut CScopeSpec,
    pub scopes: *mut c_void,
    pub merge: *mut crate::scope::exec::merge::ScopeMerge,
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
    pub sc: *const ScopeHandle,
    pub dx: CSiftScopeDimExec,
    pub dim_ext: CSiftScopeDimExt,
    pub lookup: *mut crate::scope::exec::lookup_prep::LookupState,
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
    pub derived: DerivedDimCache,
}

#[repr(C)]
#[derive(Debug)]
pub struct CScopeState {
    pub css: sift_pg_sys::pg::CustomScanState,
    pub tail: CScopeStateTail,
    pub xs: sift_pg_f2_scope_maint::scope::store::unnamed::CSiftScopeExecStats,
}

/// Cached per-group derived-dimension evaluators allocated in the query memory context.
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct DerivedDimCache(pub *mut CSiftScopeDerivedDim);

crate::scope::leaf::pg_safe_impl! {
impl CScopeStateTail {
    /// # Safety
    /// The scan owns the buffers and the source cube is separate from them.
    pub(super) fn push_pending(&mut self, cube: &SiftScopeCubeAccC, key: i64, month: i32) -> Result<(), SiftError> {
        let idx = self.npending as usize;
        if idx >= SIFT_SCOPE_DIM_JOIN_MAX_KEYS {
            self.inexact = true;
            return Ok(());
        }
        if self.npending == self.cap_pending {
            // Buffer capacity survives period resets. Cube payloads are copied after this guard drops.
            let _rows = { sift_pg_base::pg::PgMcxtGuard::switch(self.rcx) };
            const { assert!(SIFT_SCOPE_DIM_JOIN_MAX_KEYS <= i32::MAX as usize / 2) };
            let cap = if idx == 0 { 16 } else { idx * 2 };
            let realloc_arr = |old: *mut u8, bytes: usize| -> Result<*mut u8, SiftError> {
                if old.is_null() {
                    return crate::scope::exec::run::pg::pg_alloc(bytes, false);
                }
                crate::scope::leaf::call_host_init(core::ptr::null_mut(), |out, err| {
                    let p = { crate::c::sift_host_realloc(old, core::ptr::null_mut(), bytes.max(1), err) };
                    if p.is_null() {
                        sift_abi::SiftStatus::ErrHostPropagate
                    } else {
                        *out = p.cast();
                        sift_abi::SiftStatus::Ok
                    }
                })
            };
            let cubes = sift_pg_base::pg::mem::checked_array_bytes::<SiftScopeCubeAccC>(cap)?;
            let keys = sift_pg_base::pg::mem::checked_array_bytes::<i64>(cap)?;
            let months = sift_pg_base::pg::mem::checked_array_bytes::<i32>(cap)?;
            self.pcubes = realloc_arr(self.pcubes.cast(), cubes)?.cast();
            self.pkey = realloc_arr(self.pkey.cast(), keys)?.cast();
            self.pmonth = realloc_arr(self.pmonth.cast(), months)?.cast();
            self.cap_pending = cap as i32;
        }
        // The copy initializes its destination. Only the prefix before idx is readable.
        {
            let cap = self.cap_pending as usize;
            let cubes = sift_pg_base::guard::opt_slice_mut(self.pcubes.cast::<core::mem::MaybeUninit<SiftScopeCubeAccC>>(), cap);
            cubes[idx].write(crate::f2::cube::cube::sift_scube_copy(cube)?);
            sift_pg_base::guard::opt_slice_mut(self.pkey, cap)[idx] = key;
            sift_pg_base::guard::opt_slice_mut(self.pmonth, cap)[idx] = month;
        }
        self.npending += 1;
        Ok(())
    }
}
}
pub use crate::f2::scope::common::CSiftScopeListCubeGroup;
pub use sift_pg_f2_storage::host::{CScopeMemberArrays, CSiftScopeStorage};
#[inline]
pub fn flat_need(q: &crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds) -> bool {
    q.has_need && q.need.dim_mask == 0 && !q.distinct
}
crate::scope::leaf::pg_safe_fns! {
pub fn scope_input_layout(
    sp: &CScopeSpec,
    n_ps: i32,
    n_exprs: i32,
) -> sift_vec::scope_plan::spec_codec::ScopeInputLayout {
    let spec = SpecView::new(sp);
    let dims = spec.dimensions();
    let n_sets = dims.filters.iter().filter(|f| f.op == SDFLT_IN_SET).count() as i32;
    let mut n_dn = 0i32;
    let mut n_dfn = 0i32;
    let mut n_lkn = 0i32;
    if !sp.topk && !sp.scan {
        let dim_joins = dims.joins;
        for dg in dims.groups {
            if let Ok(jk) = usize::try_from(dg.join)
                && dim_joins.get(jk).is_some_and(|dj| dj.left)
            {
                n_dn += 1;
            }
        }
        // SAFETY: `join_filter_refs` is a valid PG list on `CScopeSpec` when non-null.
        if let Some(jfr) = { spec.lists() }.join_filters {
            let njfr = { crate::scope::exec::run::pg::list_len(Some(jfr)) };
            for r in 0..njfr {
                // SAFETY: `r < njfr`.
                let (jk, _) = { crate::scope::exec::run::pg::list_int_pair(jfr, r) };
                if let Ok(jk_u) = usize::try_from(jk)
                    && dim_joins.get(jk_u).is_some_and(|dj| dj.left && dj.nfilters > 0)
                {
                    n_dfn += 1;
                }
            }
        }
        let lookups = spec.lookup_plan();
        for lg in lookups.groups {
            if let Ok(lk) = usize::try_from(lg.lookup)
                && lookups.joins.get(lk).is_some_and(|l| l.left)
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
}
#[inline]
pub const fn to_f2b_span(s: ScopeSpanC) -> crate::f2::scope::store::caches::CSiftScopeSpan {
    crate::f2::scope::store::caches::CSiftScopeSpan { all: s.all, hi_open: s.hi_open, pad: [0; 6], lo: s.lo, hi: s.hi }
}
