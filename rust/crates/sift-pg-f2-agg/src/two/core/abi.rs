use crate::preagg::dist::{CSiftPreaggElemBind, CSiftPreaggFilterDim};
use crate::preagg::elem::CSiftPreaggPredBind;
use crate::preagg::elem::range::MatchRows;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, CSiftPreaggMonthPlan, SIFT_PREAGG_MAX_DIMS};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::acc::Acc;
use sift_abi::{HostMemCtx, PgList};
use sift_f2_agg::bound_agg::BoundAgg;
pub use sift_f2_agg::two_abi_consts::*;
pub use sift_f2_agg::two_abi_types::{CSiftPreaggElemEnum, CTwoKeyValue, CTwoPullProgress, CTwoReqAttr, CTwoUnCol};
pub use sift_f2_agg::two_preagg::comp_exec::NullSubBinOverride;
use sift_pg_agg_exec::CSiftVec;
pub use sift_pg_agg_exec::abi::par::CMemoryContextCallback;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
pub use sift_pg_agg_exec::shared::f2::two::CSiftAggPgIn;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_scope::scope::unnest::run::abi::CUnRun;
pub use sift_pg_f2_scope::shared::CInterval;
pub use sift_pg_f2_scope::shared::TWO_MAX_KEYS;
pub use sift_pg_f2_scope::shared::{
    TWO_MAX_AGGS, TWO_STAR_MAX_DIMS, TWO_STAR_MAX_KEYS, TWO_STAR_MAX_PAY, TWO_XELEM_COLS,
};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::compact::hybrid::ops::CSiftZone;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_f2_storage::storage::preagg::v2_wire::{CPreaggGran, CPreaggPart};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoJExpr {
    pub is_jexpr: bool,
    pub pg_owned: bool,
    pub _pad0: [u8; 2],
    pub idx: c_int,
    pub pg: *mut c_void,
    pub nin: c_int,
    pub in_dim: [c_int; TWO_MAX_COLS],
    pub in_idx: [c_int; TWO_MAX_COLS],
    pub in_typid: [u32; TWO_MAX_COLS],
    pub _pad1: [u8; 4],
}
sift_pg_base::from_zeros!(CTwoJExpr);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoLookupKey {
    pub dim: c_int,
    pub zleaf: c_int,
    pub zones: Option<core::ptr::NonNull<CSiftZone>>,
    pub zones_done: bool,
    pub _pad: [u8; 7],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoPartBind {
    pub next: *mut CTwoPartBind,
    pub cov_miss: c_int,
    pub _pad0: [u8; 4],
    pub score: f64,
    pub usable: bool,
    pub is_list: bool,
    pub elem_only: bool,
    pub has_dist: bool,
    pub reads_lookup: bool,
    pub _pad1: [u8; 3],
    pub derived: *mut SiftDerivedListPart,
    pub stored: *mut CSiftPreaggStored,
    pub record: *const SiftDerivedRecord,
    pub pp: *const CPreaggPart,
    pub cube: c_int,
    pub key_dim: c_int,
    pub cdim: [c_int; TWO_XELEM_COLS],
    pub gran_nn_mask: u64,
    pub nn_check_cube: c_int,
    pub nn_check_dim_mask: u16,
    pub _pad2: [u8; 2],
    pub nn_meas: c_int,
    pub attr_dim: [c_int; TWO_MAX_KEYS],
    pub attr_zleaf: [c_int; TWO_MAX_KEYS],
    pub _pad3: [u8; 4],
    pub attr_zones: [Option<core::ptr::NonNull<CSiftZone>>; TWO_MAX_KEYS],
    pub attr_zones_done: [bool; TWO_MAX_KEYS],
    pub spine_attr_dim: [c_int; TWO_STAR_MAX_KEYS],
    pub spine_attr_zleaf: [c_int; TWO_STAR_MAX_KEYS],
    pub spine_attr_zones: [Option<core::ptr::NonNull<CSiftZone>>; TWO_STAR_MAX_KEYS],
    pub spine_attr_zones_done: [bool; TWO_STAR_MAX_KEYS],
    pub jattr_dim: [c_int; TWO_MAX_KEYS * 2],
    pub jattr_zleaf: [c_int; TWO_MAX_KEYS * 2],
    pub jattr_zones: [*const CSiftZone; TWO_MAX_KEYS * 2],
    pub jattr_zones_done: [bool; TWO_MAX_KEYS * 2],
    pub lookup: [CTwoLookupKey; TWO_STAR_MAX_DIMS],
    pub entity_key: CTwoLookupKey,
    pub mapped_zleaf: c_int,
    pub _pad4: [u8; 4],
    pub mapped_zones: *const CSiftZone,
    pub mapped_zones_done: bool,
    pub enum_used: bool,
    pub _pad5: [u8; 6],
    pub comp_cube: c_int,
    pub comp_filter_dim: c_int,
    pub comp_nn_meas: c_int,
    pub comp_dim_map: [c_int; SIFT_PREAGG_MAX_DIMS],
    pub comp_is_str: bool,
    pub _pad6: [u8; 3],
    pub filter_code: [i64; TWO_MAX_AGGS],
    pub aggs: [BoundAgg; TWO_MAX_AGGS],
    pub dist_zones: [Option<core::ptr::NonNull<SiftZone>>; TWO_MAX_AGGS],
    pub dist_zones_done: [bool; TWO_MAX_AGGS],
    pub pbind: CSiftPreaggPredBind,
    pub eb: CSiftPreaggElemBind,
    pub dict: [CSiftKeyDict; SIFT_PREAGG_MAX_DIMS],
    pub ddict: [CSiftKeyDict; TWO_MAX_DIST],
}
sift_pg_base::from_zeros!(CTwoPartBind);
impl CTwoPartBind {
    #[inline]
    pub(crate) fn cube_desc(&self) -> &CSiftPreaggCubeDesc {
        // SAFETY: `pp` is bound to an open preagg part and `cube` is in bounds.
        unsafe { &(*self.pp).cube[self.cube as usize] }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoCompIndex {
    pub cd: *const CSiftPreaggCubeDesc,
    pub gran: *const CPreaggGran,
    pub mask: u32,
    pub _pad: u32,
    pub slots: *mut i32,
}
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSpineProbeEntry {
    pub hash: u64,
    pub valid: u32,
    pub off: u32,
    pub count: u32,
    pub used: bool,
    pub _pad: [u8; 11],
    pub vals: [CTwoKeyValue; TWO_STAR_MAX_KEYS],
}
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSpineState {
    pub hash: *mut c_void,
    pub probe_slot: *mut sift_abi::HostSlot,
    pub spine_cx: *mut sift_abi::PgExprContext,
    pub spine_expr: [*mut c_void; TWO_MAX_KEYS],
    pub lookup_leaf: [c_int; TWO_STAR_MAX_DIMS],
    pub lookup_expand: u32,
    pub _pad0: u32,
    pub entity_star: *const CSiftStarDim,
    pub entity_raw_leaf: c_int,
    pub attr_raw_leaf: [c_int; TWO_MAX_KEYS],
    pub spine_attr_raw_leaf: [c_int; TWO_STAR_MAX_KEYS],
    pub filter_is_str: [bool; TWO_MAX_AGGS],
    pub _pad1: [u8; 4],
    pub filter_str: [*const c_char; TWO_MAX_AGGS],
    pub filter_len: [u32; TWO_MAX_AGGS],
    pub filter_int: [i64; TWO_MAX_AGGS],
    pub batch_cx: *mut HostMemCtx,
    pub _pad2: [u8; 8],
    pub const_key: [CTwoKeyValue; TWO_MAX_KEYS],
    pub const_valid: u32,
    pub njexpr: c_int,
    pub jexpr: [CTwoJExpr; TWO_MAX_KEYS],
    pub key_jexpr: [c_int; TWO_MAX_KEYS],
    pub spine_jexpr: [c_int; TWO_STAR_MAX_KEYS],
    pub njattr: c_int,
    pub jattr: [CTwoReqAttr; TWO_MAX_KEYS * 2],
    pub spine_depends_expand: bool,
    pub spine_cache_ok: bool,
    pub spine_key_type: [u8; TWO_STAR_MAX_KEYS],
    pub _pad3: [u8; 2],
    pub probe_cache_cx: *mut HostMemCtx,
    pub probe_cache: *mut CTwoSpineProbeEntry,
    pub probe_rows: *mut i64,
    pub probe_rows_n: u32,
    pub probe_rows_cap: u32,
    pub _pad4: [u8; 8],
}
#[repr(C, align(16))]
#[derive(Debug)]
pub struct CTwoPreaggCtx {
    pub served: *mut c_void,
    pub u: *mut CTwoUnRun,
    pub outer_spec: *const CSiftAggSpec,
    pub outer_group: *mut c_void,
    pub plan: *const CSiftTwoCellsPlan,
    pub ext: *const CSiftTwoExtPlan,
    pub inner_spec: *const CSiftAggSpec,
    pub eev: *mut sift_abi::handles::SiftAggElemEval,
    pub eev_cols: u64,
    pub range_dim: c_int,
    pub range_leaf: c_int,
    pub month_leaf: c_int,
    pub _pad0: [u8; 4],
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub use_vq_cells: bool,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub const_month: i64,
    pub has_period_row: bool,
    pub _pad1: [u8; 3],
    pub period_row: u32,
    pub lookup_row: [u32; TWO_STAR_MAX_DIMS],
    pub lookup_dim_mult: [u32; TWO_STAR_MAX_DIMS],
    pub fdims: [CSiftPreaggFilterDim; TWO_STAR_MAX_DIMS],
    pub nfdims: c_int,
    pub _pad2: [u8; 4],
    pub lookup_mult: u64,
    pub rpay: [c_int; TWO_MAX_KEYS],
    pub rvec: [CSiftVec; TWO_MAX_KEYS],
    pub psets: *mut c_void,
    pub match_rows: MatchRows,
    pub ev: [CSiftVec; TWO_XELEM_COLS],
    pub kv_buf: [CSiftVec; TWO_MAX_KEYS],
    pub keyvec: [*mut CSiftVec; TWO_MAX_KEYS],
    pub dv: CSiftVec,
    pub argvec: *mut *mut CSiftVec,
    pub dvals: crate::preagg::dist::verify::DistValues,
    pub dvals_cap: u32,
    pub _pad4: [u8; 4],
    pub acc: *mut Acc,
    pub pcx: *mut HostMemCtx,
    pub part_cx: *mut HostMemCtx,
    pub payload_cx: *mut HostMemCtx,
    pub validation_mem: CSiftMemTracker,
    pub gcx: *mut HostMemCtx,
    pub gran_scratch_cx: *mut HostMemCtx,
    pub star_in: *mut CTwoStarIn,
    pub batch: *mut c_void,
    pub shared: *mut c_void,
    pub part_gen: u64,
    pub bound: bool,
    pub _pad5: [u8; 7],
    pub exceptions: *const c_void,
    pub nexceptions: c_int,
    pub _pad6: [u8; 4],
    pub bound_record: SiftDerivedRecord,
    pub layout: CSiftPreaggBindLayout,
    pub dict_gen: u64,
    pub layout_mapped: bool,
    pub _pad7: [u8; 1],
    pub layout_outputs: [i16; 2],
    pub _pad8: [u8; 2],
    pub pb: CTwoPartBind,
    pub derived_cubes: *mut CTwoPartBind,
    pub stored: *mut PgList,
    pub stored_shared: bool,
    pub _pad9: [u8; 7],
    pub stored_rejected_mask: u64,
    pub permanent_no_cube: bool,
    pub gran_data_rejected: bool,
    pub _pad10: [u8; 6],
    pub progress: CTwoPullProgress,
    pub allow_partial_month: bool,
    pub gran_partial: bool,
    pub gran_no_months: bool,
    pub derived_shared: bool,
    pub _pad11: [u8; 4],
    pub mplan: CSiftPreaggMonthPlan,
    pub stored_granules: bool,
    pub _pad12: [u8; 7],
    pub list_bind: *mut CSiftDerivedListBindCtx,
    pub comp_ix: CTwoCompIndex,
    pub null_sub_zero_mask: *mut u64,
    pub null_sub_overrides: *const NullSubBinOverride,
    pub null_sub_noverrides: u32,
    pub _pad13: [u8; 4],
    pub sp: CTwoSpineState,
}
sift_pg_base::from_zeros!(CTwoPreaggCtx);
impl CTwoPreaggCtx {
    #[inline]
    pub(crate) fn outer_spec(&self) -> &CSiftAggSpec {
        // SAFETY: `outer_spec` is set for the lifetime of the preagg context.
        unsafe { &*self.outer_spec }
    }
    #[inline]
    pub(crate) fn un_run(&self) -> &CTwoUnRun {
        // SAFETY: `u` is set for the lifetime of the preagg context.
        unsafe { &*self.u }
    }
    #[inline]
    pub(crate) fn ext(&self) -> Option<&CSiftTwoExtPlan> {
        // SAFETY: `ext` is null or valid for the lifetime of the preagg context.
        unsafe { self.ext.as_ref() }
    }
    #[inline]
    pub(crate) fn plan(&self) -> &CSiftTwoCellsPlan {
        // SAFETY: `plan` is set for the lifetime of the preagg context.
        unsafe { &*self.plan }
    }
    #[inline]
    pub(crate) fn grans_preagg(&self) -> u64 {
        // SAFETY: `u` and `u.stats` are live for the lifetime of the preagg context.
        unsafe { (*(*self.u).stats).grans_preagg }
    }
    #[inline]
    pub(crate) fn month_plan_months(&self) -> &[i32] {
        // SAFETY: `mplan.months` holds `mplan.nmonths` month codes.
        unsafe { sift_pg_base::guard::opt_slice(self.mplan.months, self.mplan.nmonths.max(0) as usize) }
    }
    #[inline]
    pub(crate) fn pipe(&self) -> &CTwoAggPipe {
        // SAFETY: `u.pipe` is set for the lifetime of the preagg context.
        unsafe { &*(*self.u).pipe }
    }
    #[inline]
    pub(crate) fn entity_star(&self) -> Option<&CSiftStarDim> {
        // SAFETY: `entity_star` is null or valid for the lifetime of the preagg context.
        unsafe { self.sp.entity_star.as_ref() }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedListBindCtx {
    pub u: *const CTwoUnRun,
    pub ext: *const CSiftTwoExtPlan,
    pub cache_cx: *mut HostMemCtx,
    pub qual_cache: *mut PgList,
    pub mvcc_cache: Option<core::ptr::NonNull<sift_abi::PgList>>,
    pub static_quals_ready: bool,
    pub _pad: [u8; 7],
    pub static_quals_canon: *mut sift_abi::PgList,
    pub validations: *mut PgList,
    pub validation_mem: *mut CSiftMemTracker,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoQualCacheEntry {
    pub index_oid: u32,
    pub lookup_relid: u32,
    pub where_str: *mut c_char,
    pub matched: bool,
    pub _pad: [u8; 7],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoLookupValidation {
    pub index: u32,
    pub _pad: u32,
    pub snapshot: *mut sift_abi::HostSnap,
    pub cache: *mut c_void,
}
pub use crate::preagg::core::abi::{CSiftAggPgItem, CSiftPreaggCubeStats, CSiftPreaggStored};
pub use sift_pg_agg_exec::two::cohorts::CSiftTwoSharedArm;
pub use sift_pg_agg_plan::plan::abi::unnest::CSiftTwoBinPred;
pub use sift_pg_agg_plan::plan::abi::unnest::{CSiftTwoAggMap, CSiftTwoCellsPlan};
pub use sift_pg_f2_scope::shared::{
    CSiftTwoCoverage, CSiftTwoDeadLookup, CSiftTwoDeadLookupPlan, CSiftTwoExtPlan, CSiftTwoKeyPlan,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoPsStep {
    pub kind: c_int,
    pub nplans: c_int,
    pub nparams: c_int,
    pub _pad0: c_int,
    pub plans: *mut *mut c_void,
    pub child: *mut c_void,
    pub next_k: i16,
    pub next_p: i16,
    pub paramnos: [c_int; 16],
    pub _pad1: [u8; 4],
    pub pk_val: i64,
}
pub use sift_pg_agg_exec::periodic::CSiftAggBound;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoUnStream {
    pub _pad0: [u8; 140],
    pub etype: [u32; TWO_XELEM_COLS],
    pub _pad1: [u8; 28],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoAggPipe {
    pub _pad0: [u8; 56],
    pub dim: [*const CSiftStarDim; TWO_STAR_MAX_DIMS],
    pub found: [*mut c_void; TWO_STAR_MAX_DIMS],
    pub _pad1: [u8; 64],
    pub nparts: [c_int; TWO_STAR_MAX_DIMS],
    pub _pad2: [u8; 68],
    pub fslot: [[c_int; TWO_STAR_MAX_KEYS]; TWO_STAR_MAX_DIMS],
    pub _pad3: [u8; 1188],
    pub rslot: [c_int; TWO_STAR_MAX_DIMS],
    pub _pad4: [u8; 64],
    pub key_slot: *const c_int,
    pub _pad5: [u8; 376],
}
impl CTwoAggPipe {
    #[inline]
    pub(crate) fn dim(&self, d: usize) -> &CSiftStarDim {
        // SAFETY: active dimension slot `d` points to an open `CSiftStarDim`.
        unsafe { &*self.dim[d] }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoPullSpec {
    pub _pad0: [u8; 48],
    pub npred: c_int,
    pub _pad1: [u8; 4],
    pub pred: *const SiftColPred,
    pub _pad2: [u8; 32],
    pub gran_sink: Option<unsafe extern "C" fn(*mut c_void, &GranuleOffer<'_>) -> bool>,
    pub gran_flush: Option<unsafe extern "C" fn(*mut c_void)>,
    pub gran_arg: *mut c_void,
    pub gran_bail: *mut bool,
    pub router: *const c_void,
    pub skip_gens: *const u64,
    pub nskip_gens: c_int,
    pub _pad3: [u8; 4],
    pub plan: *const c_void,
    pub skip_slabs: bool,
    pub _pad4: [u8; 7],
}
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CTwoUnRun {
    pub _pad0: [u8; 8],
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub host: *mut c_void,
    pub _pad1: [u8; 8],
    pub stats: *mut CSiftAggScanStats,
    pub vet_heap: *mut c_void,
    pub _vet_rest: [u8; 72],
    pub vis: [u8; 152],
    pub _pad2: [u8; 16],
    pub star: *mut c_void,
    pub _pad3: [u8; 80],
    pub pipe: *mut CTwoAggPipe,
    pub _pad4: [u8; 8888],
    pub ncols: c_int,
    pub _pad5: [u8; 4],
    pub cols: *mut CTwoUnCol,
    pub _pad6: [u8; 4],
    pub nel: c_int,
    pub _pad7: [u8; 24],
    pub st: [CTwoUnStream; 4],
    pub _pad8: [u8; 2114],
    pub where_preds: bool,
    pub where_empty: bool,
    pub _pad9: [u8; 2156],
    pub eev: *mut sift_abi::handles::SiftAggElemEval,
    pub _pad10: [u8; 28648],
    pub em_pgslot: *const *const c_int,
    pub _pad11: [u8; 112],
    pub pull: *mut c_void,
    pub _pad12: [u8; 8],
    pub ps: CTwoPullSpec,
    pub pcol: *mut c_int,
    pub _pad13: [u8; 5784],
}
sift_pg_base::from_zeros!(CTwoUnRun);
macro_rules! same_offsets {
    ($($field:ident),+) => {
        $(const _: () = assert!(core::mem::offset_of!(CTwoUnRun, $field) == core::mem::offset_of!(CUnRun, $field));)+
    };
}
const _: () = assert!(size_of::<CTwoUnRun>() == size_of::<CUnRun>());
same_offsets!(spec, x, host, stats, vis, star, pipe, ncols, cols, nel, st, where_preds, where_empty);
same_offsets!(eev, pull, ps, pcol);
/// The sorted distinct values of one `IN` list, kept for the whole read.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoStarIn {
    pub src: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColValue,
    pub nsrc: c_int,
    pub vals: *const i64,
    pub n: u16,
}
const _: () = assert!(size_of::<CTwoStarIn>() == 32);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPlanPrefix {
    pub _pad0: [u8; 4],
    pub ncubes: c_int,
    pub _pad1: [u8; 24],
    pub cube: [CSiftPreaggCubeDesc; TWO_MAX_CUBES],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggIndexSpecPrefix {
    pub granularity: u32,
    pub _pad: u32,
    pub plan: CSiftPreaggPlanPrefix,
}
pub use super::abi_ops::*;
pub use sift_pg_f2_storage::storage::abi::base::CPartDict as CSiftPartDict;
impl CTwoPreaggCtx {
    /// The payloads of the range table that the keys read, by key.
    pub(crate) fn period_pays(&self) -> &[c_int] {
        &self.rpay[..self.outer_spec().keys.count().max(0) as usize]
    }
    /// The range table of the run.
    ///
    /// # Safety
    /// The run is open, and its range table stays as it is for `'a`.
    pub(crate) fn range_table<'a>(&self) -> Option<StarDimView<'a>> {
        self.dimension(usize::try_from(self.range_dim).ok()?)
    }
    pub(crate) fn dimension<'a>(&self, d: usize) -> Option<StarDimView<'a>> {
        // SAFETY: the caller promises an open run, whose pipe has valid or null dimensions.
        unsafe { (&(*(*self.u).pipe).dim)[d].as_ref().map(StarDimView::new) }
    }
}
