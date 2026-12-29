use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::source_preds::SIFT_PREAGG_MAX_CUBES;
use crate::preagg::time::CSiftPreaggQual;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
pub use sift_abi::agg::SIFT_VEC_LEN;
pub use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_FLAG_DV_SETTLED};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{
    CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
pub use sift_pg_agg_exec::shared::f2::preagg::CSiftAggPgItem;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta;
pub use sift_pg_f2_storage::consts::{
    SIFT_COV_CORRECT, SIFT_DERIVED_GLOBAL_GEN, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_READY,
    SIFT_PREAGG_GLOBAL, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
};
pub use sift_pg_f2_storage::manifest::common::CSiftPartTailView;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
pub use sift_pg_f2_storage::storage::abi::consts::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV,
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_PAYLOAD_SLICE, SIFT_DERIVED_UNSETTLED_DV,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_table::col::api::SiftColSchema;
pub const SIFT_F24_CUBE_FAMILY_META: u64 = 1u64 << 43;
pub const SIFT_F24_SOA_PAG2: u64 = 1u64 << 46;
pub use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_WIRE_SOA;
pub const SIFT_PAG_SOA_BLK_MIN: u32 = 512;
pub use crate::consts::SIFT_AM_PREAGG;
pub use sift_pg_base::abi::consts::{
    AGG_REFUSE_COST, AGG_REFUSE_DETACHED, AGG_REFUSE_NONE, AGG_REFUSE_PREDICATE,
};
pub use sift_pg_f2_storage::consts::{RELKIND_INDEX, RELKIND_RELATION, SIFT_PREAGG_RAW_ROW_ELEMS};
pub const AGG_REFUSE_SERIALIZABLE: u32 = 19;
pub const AGG_REFUSE_DERIVED_SHAPE: u32 = 23;
pub const SIFT_PREAGG_FB_NONE: u32 = 0;
pub const SIFT_PREAGG_FB_PENDING_DELETE: u32 = 1;
pub const SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE: u32 = 2;
pub const SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED: u32 = 3;
pub const SIFT_PREAGG_FB_PART_NOT_STORED: u32 = 4;
pub const SIFT_PREAGG_FB_RECORD_UNCOVERED: u32 = 5;
pub const SIFT_PREAGG_FB_GRANULE_NOT_STORED: u32 = 6;
pub const SIFT_PREAGG_FB_COL_DELTA_MISMATCH: u32 = 7;
pub const SIFT_PREAGG_FB_DV_MISMATCH: u32 = 8;
pub const SIFT_PREAGG_FB_DV_UNSETTLED: u32 = 9;
pub const SIFT_PREAGG_FB_PART_BIND_FAILED: u32 = 10;
pub const SIFT_PREAGG_FB_PREDS_UNANSWERABLE: u32 = 11;
pub const SIFT_PREAGG_FB_EMPTY_CELLS: u32 = 12;
pub const SIFT_PREAGG_FB_LIVE_PREPARE_FAILED: u32 = 13;
pub const SIFT_PREAGG_FB_FOLD_FAILED: u32 = 14;
pub const SIFT_PREAGG_FB_PART_MULTI_GRANULE: u32 = 17;
pub const SIFT_PREAGG_FB_OPEN_FAILED: u32 = 18;
pub const SIFT_PREAGG_FB_QUALS_UNUSABLE: u32 = 19;
pub const SIFT_PREAGG_UNIT_NONE: u32 = 0;
pub use sift_pg_f2_storage::consts::SIFT_PREAGG_UNIT_WHOLE_PART;
pub const SIFT_PREAGG_UNIT_PER_GRANULE: u32 = 2;
pub use sift_pg_base::abi::consts::SIFT_PART_ID_ANY;
pub use sift_pg_f2_storage::consts::{
    SEC_DELVEC, SIFT_COV_DIRECT, SIFT_COV_REFOLD, SIFT_PREAGG_UNIT_SINGLE_GRAN,
    SIFT_VIS_PART_SETTLED_DV,
};
pub use sift_pg_f2_storage::storage::abi::consts::{
    SEC_PREAGG, SEC_PREAGG_ROLLUP, SEC_VARIANT_EXC,
};
pub const SPV_LIVE_DV: u32 = 3;
pub use crate::consts::{
    SIFT_AGG_JOINED_DIM, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT, SIFT_DATEBIN_DAY,
    SIFT_DATEBIN_MONTH,
};
pub use sift_pg_agg_exec::abi::par::SIFT_AGG_BQ_RELID;
pub use sift_pg_base::abi::consts::{
    SIFT_AGG_JB_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JTEXT_VATT,
};
pub(crate) use sift_pg_base::abi::{ACCESS_SHARE_LOCK, NO_LOCK};
pub use sift_pg_f2_storage::consts::SIFT_PAG_DIST_BM_BITS;
pub use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggMissEntry {
    pub slug: *const c_char,
    pub fixable: bool,
    pub _pad0: [u8; 7],
    pub units: i64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggMisses {
    pub relid: u32,
    pub n: c_int,
    pub at: [CPreaggMissEntry; 8],
}
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggReads {
    pub meas: u32,
    pub minmax: u32,
    pub float_sum: u32,
    pub dist: u32,
    pub per_fact: bool,
    pub _pad0: [u8; 31],
}
pub use sift_pg_f2_storage::storage::compact::hybrid::splice::CSiftPreaggSketchSpec;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPaAggBind {
    pub src: u32,
    pub idx: c_int,
    pub leaf: c_int,
    pub dist_kind: u32,
    pub linear: bool,
    pub _pad0: [u8; 7],
    pub lin: [u8; 24],
    pub member: *const c_char,
}
pub use sift_pg_f2_scope::shared::{CSiftDerivedBase, CSiftPreaggStored};
/// C-ABI mirror of `PartBind` (`src/col/f2/agg/ffi.h`, 5288 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartBind {
    pub r#gen: u64,
    pub bound: bool,
    pub derived: bool,
    pub usable: bool,
    pub _pad0: [u8; 5],
    pub pp: *const CSiftPreaggPart,
    pub cube: c_int,
    pub key_dim: [c_int; SIFT_AGG_MAX_KEYS],
    pub key_scale: [c_int; SIFT_AGG_MAX_KEYS],
    pub star_key_dim: [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    pub _pad1: u32,
    pub agg: *mut CPaAggBind,
    pub pred_dim: *mut c_int,
    pub qual_dim: *mut c_int,
    pub fcol_dim: *mut c_int,
    pub quals: *const CSiftPreaggQual,
    pub nquals: c_int,
    pub nqual_leaves: c_int,
    pub first: *const c_int,
    pub dict: [CSiftKeyDict; SIFT_PREAGG_MAX_DIMS],
    pub dist_dict: *mut CSiftKeyDict,
    pub rel: *mut sift_abi::HostRel,
    pub part: *const c_void,
    pub reads: CSiftPreaggReads,
    pub has_dist: bool,
    pub _pad2: [u8; 3],
    pub map_dim: c_int,
    pub scope: [u8; 16],
    pub family_meta: SiftPreaggFamilyMeta,
    pub cond_streams: *const c_void,
    pub ncond_streams: c_int,
    pub _pad3: u32,
    pub cond: *mut CSiftPreaggCondPart,
    pub eval_fclause_mask: u64,
    pub residual_fclause_mask: u64,
    pub agg_cell_mode: *mut u8,
    pub has_cond_stream: bool,
    pub _pad4: [u8; 7],
    pub exc: *const c_void,
    pub nexc: c_int,
    pub _pad5: u32,
    pub cd: *const c_void,
}
sift_pg_base::from_zeros!(CPartBind);
/// C-ABI mirror of `KeyBatch` (`src/col/f2/agg/ffi.h`, 10792 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CKeyBatch {
    pub n: c_int,
    pub _pad0: u32,
    pub vec: [CSiftVec; SIFT_AGG_MAX_KEYS],
    pub vp: [*mut CSiftVec; SIFT_AGG_MAX_KEYS],
    pub data: [*mut u8; SIFT_AGG_MAX_KEYS],
    pub valid: [[u64; sift_vec::VEC_WORDS]; SIFT_AGG_MAX_KEYS],
    pub any_null: [bool; SIFT_AGG_MAX_KEYS],
}
const _: () = {
    assert!(size_of::<CKeyBatch>() == 10792);
    assert!(offset_of!(CKeyBatch, data) == 2312);
};
/// C-ABI mirror of `SiftAggPreagg` (`src/col/f2/agg/ffi.h`, 27152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPreagg {
    pub spec: *const CSiftAggSpec,
    pub star: *const c_void,
    pub group: *mut c_void,
    pub vet: *mut CSiftAggVet,
    pub vis: *mut c_void,
    pub stats: *mut CSiftAggScanStats,
    pub key_leaf: [c_int; SIFT_AGG_MAX_KEYS],
    pub key_type: [u32; SIFT_AGG_MAX_KEYS],
    pub quals: *mut CSiftPreaggQual,
    pub nquals: c_int,
    pub nqual_leaves: c_int,
    pub quals_unusable: bool,
    pub _pad0: [u8; 7],
    pub stored_quals: *mut CSiftPreaggQual,
    pub stored_nquals: c_int,
    pub stored_nqual_leaves: c_int,
    pub stored_quals_unusable: bool,
    pub _pad1: [u8; 7],
    pub fc: *mut c_void,
    pub first: *const c_int,
    pub bin_out: [*mut i64; SIFT_AGG_MAX_KEYS],
    pub agg_leaf: *mut c_int,
    pub pcx: *mut sift_abi::HostMemCtx,
    pub pcx_alt: *mut sift_abi::HostMemCtx,
    pub gcx: *mut sift_abi::HostMemCtx,
    pub pb: CPartBind,
    pub pb_alt: CPartBind,
    pub base: *mut u8,
    pub stored: CSiftPreaggStored,
    pub month_stored: CSiftPreaggStored,
    pub month_stored_tried: bool,
    pub _pad2: [u8; 7],
    pub month_part_gen: u64,
    pub month_part_ok: bool,
    pub _pad3: [u8; 7],
    pub last_corrected_gen: u64,
    pub emb_unusable_gen: u64,
    pub kb: *mut c_void,
    pub dvec: CSiftVec,
    pub ddata: *mut c_void,
    pub scratch: *mut i64,
    pub fold_cells: *mut c_int,
    pub fold_acc: *mut c_void,
    pub fold_cap: u32,
    pub _pad4: u32,
    pub misses: CSiftPreaggMisses,
    pub totals: *mut c_void,
}
pub use sift_pg_f2_storage::host::CSiftPreaggPart;
const _: () = assert!(core::mem::size_of::<CSiftPreaggPart>() == 13512);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPlan {
    pub _pad0: [u8; 4],
    pub ncubes: c_int,
    pub ncols: c_int,
    pub _pad1: [u8; 20],
    pub cube: [CSiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub sketches: [[CSiftPreaggSketchSpec; 16]; SIFT_PREAGG_MAX_CUBES],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftListLookupDecl {
    pub _pad0: [u8; 16],
    pub schema: [*const c_char; 2],
    pub relation: [*const c_char; 2],
    pub _pad1: [u8; 40],
    pub raw: [*const c_char; 2],
    pub _pad2: [u8; 32],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggIndexSpec {
    pub granularity: u32,
    pub _pad0: u32,
    pub plan: CSiftPreaggPlan,
    pub group_leaf: c_int,
    pub _pad1: [u8; 20],
    pub input_leaves: *mut sift_abi::PgBitmapset,
    pub _pad2: [u8; 8],
    pub att_bloom: u64,
    pub _pad3: [u8; 104],
    pub lookup_decl: *const CSiftListLookupDecl,
    pub ncond_streams: c_int,
    pub _pad4: u32,
    pub cond_streams: [u8; 5504],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggCondPart {
    pub _pad0: [u8; 8],
    pub nstreams: u16,
    pub _pad1: [u8; 14],
    pub streams: *const c_void,
    pub _pad2: [u8; 8],
}
pub use sift_pg_agg_exec::scan::vet::CSiftAggVet;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDerivedPreaggCost {
    pub rows: f64,
    pub rank: f64,
    pub cube: c_int,
    pub cube_ordinal: c_int,
    pub coverage: f64,
    pub linked_ratio: f64,
    pub cost_veto: bool,
    pub shape_veto: bool,
    pub _pad0: [u8; 6],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRefusalCandidate {
    pub indexoid: u32,
    pub amoid: u32,
    pub cube_ordinal: c_int,
    pub _pad0: u32,
    pub coverage: f64,
    pub linked_ratio: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMapCubeCoverage {
    pub dim_direct: bool,
    pub cal_aligned: bool,
    pub _pad0: [u8; 2],
    pub refuse: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggCubeStats {
    pub bytes: u64,
    pub est_cells: f64,
    pub cell_size: u32,
    pub ndims: u8,
    pub _pad0: [u8; 3],
}
pub use sift_pg_f2_scope::shared::{CSiftPreaggVisibleParts, CSiftStoreQuals};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLivePart {
    pub desc: *const SiftPartDesc,
    pub record: *const SiftDerivedRecord,
    pub entry: *const c_void,
    pub tail: *const CSiftPartTailView,
    pub pending: *const c_void,
    pub version: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggCovReq {
    pub preds: *const SiftColPred,
    pub npred: c_int,
    pub _pad0: u32,
    pub req_leaves: *const c_int,
    pub req_is_str: *const bool,
    pub req_month_inv: *const bool,
    pub nreq: c_int,
    pub range_leaf: c_int,
    pub range_month_aligned: bool,
    pub _pad1: [u8; 3],
    pub month_leaf: c_int,
    pub cal_stride: i64,
    pub cal_date_source: bool,
    pub _pad2: [u8; 7],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggProjHost {
    pub derived: *mut sift_abi::HostRel,
    pub preagg_inputs: u64,
    pub filter: *const c_void,
    pub live: bool,
    pub _pad0: [u8; 7],
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub heap: *mut sift_abi::HostRel,
    pub snap: *mut sift_abi::HostSnap,
    pub keys: *mut sift_abi::handles::ScanKeyData,
    pub nkeys: c_int,
    pub _pad1: u32,
    pub preds: *const c_void,
    pub npreds: c_int,
    pub _pad2: u32,
}
sift_pg_base::from_zeros!(CSiftAggProjHost);
impl CSiftAggProjHost {
    pub fn for_base(
        heap: *mut sift_abi::HostRel,
        rel: *mut sift_abi::HostRel,
        snap: *mut sift_abi::HostSnap,
        store: *mut sift_pg_table::types::CSiftF2Store,
        preagg_inputs: u64,
        filter: *const c_void,
        live: bool,
    ) -> Self {
        Self {
            derived: core::ptr::null_mut(),
            preagg_inputs,
            filter,
            live,
            _pad0: [0; 7],
            rel,
            store,
            heap,
            snap,
            keys: core::ptr::null_mut(),
            nkeys: 0,
            _pad1: 0,
            preds: core::ptr::null(),
            npreds: 0,
            _pad2: 0,
        }
    }
}
pub use crate::proj::ctx_key::CSiftAggBaseParts;
pub use sift_pg_base::abi::sift_types::SiftPlanPartList as CSiftPlanPartList;
pub use sift_pg_f2_storage::storage::root::cache::CSiftPlanSnapshot;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColMetaPageData {
    pub _pad0: [u8; 16],
    pub compat_flags: u64,
    pub _pad1: [u8; 32],
    pub manifest_version: u64,
    pub _pad2: [u8; 24],
    pub total_rows: u64,
    pub _pad3: [u8; 8],
    pub total_bytes: u64,
    pub _pad4: [u8; 320],
}
sift_pg_base::from_zeros!(CSiftColMetaPageData);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2StoreView {
    pub _pad0: [u8; 136],
    pub schema: *const SiftColSchema,
    pub _pad1: [u8; 48],
    pub att_first: *const c_int,
    pub leaf_attno: *const i16,
    pub kinds: *const u32,
    pub _pad2: [u8; 60],
    pub key_cols: [u16; 8],
    pub nkey: c_int,
    pub _pad3: [u8; 296],
}
pub use crate::preagg::elem_month::CSiftPreaggMonthDaySplit;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggGran {
    pub ncells: u32,
    pub granule: u32,
    pub cells: *mut c_void,
    pub rel: *mut sift_abi::HostRel,
    pub pp: *const c_void,
    pub cx: *mut sift_abi::HostMemCtx,
    pub dist: [usize; 3],
    pub span: *mut c_void,
    pub borrowed: bool,
    pub pruned_all: bool,
    pub _pad0: [u8; 6],
    pub read_key: u64,
    pub soa: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDerivedPredicate {
    pub _pad0: [u8; 8],
    pub context: *mut sift_abi::PgExprContext,
    pub qual: *mut sift_abi::handles::ExprState,
    pub slot: *mut sift_abi::HostSlot,
    pub attrs: *mut sift_abi::PgBitmapset,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CPgEnvState {
    pub inval: u64,
    pub cid: u32,
    pub dbid: u32,
    pub preagg_am: u32,
    pub gran_rows: u32,
    pub point_max_vals: u32,
    pub work_mem_bytes: usize,
    pub enable_scan: bool,
    pub agg_force: bool,
    pub arms_noted: bool,
    pub serializable: bool,
    pub in_recovery: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPgRelInfo {
    pub oid: u32,
    pub am: u32,
    pub indrelid: u32,
    pub relkind: u8,
    pub is_index: bool,
    pub indisvalid: bool,
    pub indisready: bool,
    pub has_pred: bool,
    pub has_list_lookup: bool,
    pub has_unnest: bool,
    pub natts: c_int,
    pub nblocks: u32,
    pub relname: *const c_char,
    pub unnest_opt: *const c_char,
    pub indpred: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPgNodeView {
    pub kind: u8,
    pub flag: bool,
    pub subkind: c_int,
    pub varno: c_int,
    pub varlevelsup: c_int,
    pub opno: u32,
    pub collid: u32,
    pub typid: u32,
    pub args: *const c_void,
    pub inner: *const c_void,
    pub constval: u64,
}
sift_pg_base::from_zeros!(CPgNodeView);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPgPlanRelInfo {
    pub glob: *const c_void,
    pub glob_cx: *mut sift_abi::HostMemCtx,
    pub parent_root: *const c_void,
    pub parse: *const c_void,
    pub rtable_len: c_int,
    pub heap_oid: u32,
    pub rows: f64,
    pub tuples: f64,
    pub all_baserels_eq: bool,
    pub has_pseudoconst_quals: bool,
    pub limit_of: u32,
    pub indexlist: *mut c_void,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggCostInput {
    pub cube_bytes: f64,
    pub est_cells: f64,
    pub uncovered_rows: f64,
    pub boundary_rows: f64,
    pub fallback_work: f64,
    pub cell_size: u32,
    pub ndims: u8,
}
pub use sift_pg_f2_scope::preagg::common::CSiftDerivedLeafInput;
const _: () = {
    assert!(size_of::<CSiftPreaggMisses>() == 200);
    assert!(offset_of!(CSiftPreaggMisses, at) == 8);
    assert!(size_of::<CSiftPreaggReads>() == 48);
    assert!(size_of::<CSiftPreaggSketchSpec>() == 8);
    assert!(size_of::<CPaAggBind>() == 56);
    assert!(size_of::<CSiftDerivedBase>() == 32);
    assert!(size_of::<CSiftPreaggStored>() == 7776);
    assert!(offset_of!(CSiftPreaggStored, att_bloom) == 320);
    assert!(offset_of!(CSiftPreaggStored, granularity) == 376);
    assert!(offset_of!(CSiftPreaggStored, plan_layout) == 408);
    assert!(offset_of!(CSiftPreaggStored, open_cx) == 7720);
    assert!(size_of::<CPartBind>() == 5288);
    assert!(offset_of!(CPartBind, agg) == 800);
    assert!(offset_of!(CPartBind, dict) == 856);
    assert!(offset_of!(CPartBind, reads) == 1648);
    assert!(offset_of!(CPartBind, family_meta) == 1720);
    assert!(offset_of!(CPartBind, cond_streams) == 5208);
    assert!(offset_of!(CPartBind, has_cond_stream) == 5256);
    assert!(offset_of!(CPartBind, cd) == 5280);
    assert!(size_of::<CSiftAggPreagg>() == 27152);
    assert!(offset_of!(CSiftAggPreagg, gcx) == 648);
    assert!(offset_of!(CSiftAggPreagg, pb) == 656);
    assert!(offset_of!(CSiftAggPreagg, pb_alt) == 5944);
    assert!(offset_of!(CSiftAggPreagg, stored) == 11240);
    assert!(offset_of!(CSiftAggPreagg, month_stored) == 19016);
    assert!(offset_of!(CSiftAggPreagg, kb) == 26832);
    assert!(offset_of!(CSiftAggPreagg, misses) == 26944);
    assert!(offset_of!(CSiftAggPreagg, totals) == 27144);
    assert!(size_of::<CSiftPreaggPart>() == 13512);
    assert!(offset_of!(CSiftPreaggPart, ncubes) == 14);
    assert!(offset_of!(CSiftPreaggPart, cube) == 40);
    assert!(offset_of!(CSiftPreaggPart, sketches) == 7336);
    assert!(offset_of!(CSiftPreaggPart, sec_tag) == 13496);
    assert!(offset_of!(CSiftPreaggPart, wire_layout) == 13500);
    assert!(size_of::<CSiftPreaggPlan>() == 13472);
    assert!(offset_of!(CSiftPreaggPlan, ncubes) == 4);
    assert!(offset_of!(CSiftPreaggPlan, ncols) == 8);
    assert!(offset_of!(CSiftPreaggPlan, cube) == 32);
    assert!(offset_of!(CSiftPreaggPlan, sketches) == 7328);
    assert!(size_of::<CSiftPreaggIndexSpec>() == 19152);
    assert!(offset_of!(CSiftPreaggIndexSpec, plan) == 8);
    assert!(offset_of!(CSiftPreaggIndexSpec, group_leaf) == 13480);
    assert!(offset_of!(CSiftPreaggIndexSpec, input_leaves) == 13504);
    assert!(offset_of!(CSiftPreaggIndexSpec, att_bloom) == 13520);
    assert!(offset_of!(CSiftPreaggIndexSpec, lookup_decl) == 13632);
    assert!(offset_of!(CSiftPreaggIndexSpec, ncond_streams) == 13640);
    assert!(size_of::<CSiftPreaggCondPart>() == 40);
    assert!(offset_of!(CSiftPreaggCondPart, nstreams) == 8);
    assert!(offset_of!(CSiftPreaggCondPart, streams) == 24);
    assert!(size_of::<CSiftDerivedPreaggCost>() == 48);
    assert!(size_of::<CSiftRefusalCandidate>() == 32);
    assert!(size_of::<CSiftMapCubeCoverage>() == 8);
    assert!(size_of::<CSiftStoreQuals>() == 56);
    assert!(size_of::<CSiftPreaggVisibleParts>() == 24);
    assert!(size_of::<CLivePart>() == 48);
    assert!(size_of::<CSiftPreaggCovReq>() == 72);
    assert!(size_of::<CSiftAggProjHost>() == 96);
    assert!(offset_of!(CSiftAggProjHost, heap) == 48);
    assert!(size_of::<CSiftAggBaseParts>() == 104);
    assert!(offset_of!(CSiftAggBaseParts, n) == 40);
    assert!(size_of::<CSiftPlanSnapshot>() == 608);
    assert!(offset_of!(CSiftPlanSnapshot, npartitions) == 84);
    assert!(size_of::<CSiftPartTailView>() == 264);
    assert!(offset_of!(CSiftPartTailView, has_col_delta) == 217);
    assert!(size_of::<CSiftColMetaPageData>() == 432);
    assert!(offset_of!(CSiftColMetaPageData, total_rows) == 88);
    assert!(size_of::<CSiftF2StoreView>() == 592);
    assert!(offset_of!(CSiftF2StoreView, schema) == 136);
    assert!(offset_of!(CSiftF2StoreView, att_first) == 192);
    assert!(offset_of!(CSiftF2StoreView, nkey) == 292);
    assert!(size_of::<CSiftPreaggGran>() == 96);
    assert!(offset_of!(CSiftPreaggGran, soa) == 88);
    assert!(size_of::<CSiftPreaggMonthDaySplit>() == 40);
    assert!(size_of::<CSiftAggPgItem>() == 11280);
    assert!(size_of::<CSiftDerivedPredicate>() == 40);
};
