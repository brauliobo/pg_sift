//! Verified C-ABI struct mirrors for `preagg*.c` Rust cutover.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2c_preagg_derived_ffi::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::f2c_preagg_derived_ffi::preagg_meta::SiftPreaggFamilyMeta;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_source_preds::{CSiftPreaggBindLayout, SIFT_PREAGG_MAX_CUBES};
use crate::f2e_f2agg_ffi::preagg_time::CSiftPreaggQual;
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};

pub use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
pub use sift_abi::agg::SIFT_VEC_LEN;
pub use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_FLAG_DV_SETTLED};

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_GRANULE;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_PART;
pub const SIFT_PREAGG_GLOBAL: u32 = 2;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_GLOBAL_GEN;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_GRANULE_LINKS;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_READY;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_GRANULE_PAYLOAD;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_PART_PARTIALS;
pub use crate::f2::storage::abi::consts::SIFT_DERIVED_BASE_DICT_REF;
pub use crate::f2::storage::abi::consts::SIFT_DERIVED_BATCH_CD;
pub use crate::f2::storage::abi::consts::SIFT_DERIVED_BATCH_DV;
pub use crate::f2::storage::abi::consts::SIFT_DERIVED_GLOBAL_MEMBER;
pub use crate::f2::storage::abi::consts::SIFT_DERIVED_PAYLOAD_SLICE;
pub use crate::f2::storage::abi::consts::SIFT_DERIVED_UNSETTLED_DV;

pub const SIFT_F24_CUBE_FAMILY_META: u64 = 1u64 << 43;
pub const SIFT_F24_SOA_PAG2: u64 = 1u64 << 46;

pub use crate::f2::storage::abi::consts::SIFT_PAG_WIRE_SOA;
pub const SIFT_PAG_SOA_BLK_MIN: u32 = 512;
pub const SIFT_PREAGG_RAW_ROW_ELEMS: f64 = 2.5;

pub use crate::f2::agg::consts::SIFT_AM_PREAGG;
pub const RELKIND_RELATION: u8 = b'r';
pub const RELKIND_INDEX: u8 = b'i';

#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_COST;
#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_DETACHED;
#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_NONE;
#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_PREDICATE;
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
pub const SIFT_PREAGG_UNIT_WHOLE_PART: u32 = 1;
pub const SIFT_PREAGG_UNIT_PER_GRANULE: u32 = 2;
pub const SIFT_PREAGG_UNIT_SINGLE_GRAN: u32 = 3;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_COV_DIRECT;
pub const SIFT_COV_CORRECT: u32 = 1;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_COV_REFOLD;

#[allow(unused_imports)]
pub use crate::f2::consts::SEC_DELVEC;
pub use crate::f2::storage::abi::consts::SEC_PREAGG;
pub use crate::f2::storage::abi::consts::SEC_PREAGG_ROLLUP;
pub use crate::f2::storage::abi::consts::SEC_VARIANT_EXC;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PART_ID_ANY;
pub const SIFT_VIS_PART_SETTLED_DV: u32 = 2;
pub const SPV_LIVE_DV: u32 = 3;

pub const SIFT_AGG_BQ_RELID: c_int = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JB_VATT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JINT_VATT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JTEXT_VATT;
pub use crate::f2::agg::consts::SIFT_AGG_JVIRT_SPAN;
pub use crate::f2::agg::consts::SIFT_AGG_JVIRT_VATT;

pub use crate::f2::agg::consts::SIFT_DATEBIN_DAY;
pub use crate::f2::agg::consts::SIFT_DATEBIN_MONTH;

pub use crate::f2::agg::consts::SIFT_AGG_JOINED_DIM;
pub use crate::f2::storage::abi::consts::SIFT_VEC_ALIGN;
pub use crate::f2::storage::abi::consts::SIFT_VEC_PAD;
pub const SIFT_PAG_DIST_BM_BITS: usize = 32768;

pub(crate) use crate::abi::ACCESS_SHARE_LOCK;
pub(crate) use crate::abi::NO_LOCK;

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

#[allow(unused_imports)]
pub use crate::f2::storage::compact::hybrid_splice::CSiftPreaggSketchSpec;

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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedBase {
    pub rel: *mut c_void,
    pub store: *mut c_void,
    pub leaf: *mut i16,
    pub required: *mut c_void,
}

impl Default for CSiftDerivedBase {
    fn default() -> Self {
        Self {
            rel: core::ptr::null_mut(),
            store: core::ptr::null_mut(),
            leaf: core::ptr::null_mut(),
            required: core::ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `SiftPreaggStored` (`src/col/f2/agg/preagg_source.h`, 7776 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggStored {
    pub index: *mut c_void,
    pub heap: *mut c_void,
    pub ledger: SiftDerivedLedger,
    pub cursor: *mut c_void,
    pub att_bloom: u64,
    pub inputs: *const c_void,
    pub live: bool,
    pub _pad0: [u8; 7],
    pub binding: CSiftDerivedBase,
    pub granularity: u32,
    pub has_lookup: bool,
    pub ndims: u8,
    pub _pad1: [u8; 2],
    pub cell_size: u32,
    pub _pad2: u32,
    pub derived_bytes: u64,
    pub nblocks: u32,
    pub _pad3: u32,
    pub plan_layout: CSiftPreaggBindLayout,
    pub guarded: bool,
    pub scanned: bool,
    pub rejected: bool,
    pub ledger_loaded: bool,
    pub ledger_ready: bool,
    pub open_noted: bool,
    pub attached: bool,
    pub _pad4: u8,
    pub open_cx: *mut c_void,
    pub dv_cx: *mut c_void,
    pub dv: *const c_void,
    pub dv_part_gen: u64,
    pub cd_cx: *mut c_void,
    pub cd: *const c_void,
    pub cd_part_gen: u64,
}

/// C-ABI mirror of `PartBind` (`src/col/f2/agg/preagg_internal.h`, 5288 bytes).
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
    pub rel: *mut c_void,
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

/// C-ABI mirror of `SiftAggPreagg` (`src/col/f2/agg/preagg_internal.h`, 27152 bytes).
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
    pub pcx: *mut c_void,
    pub pcx_alt: *mut c_void,
    pub gcx: *mut c_void,
    pub pb: CPartBind,
    pub pb_alt: CPartBind,
    pub base: *mut c_void,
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

/// C-ABI mirror of `SiftPreaggPart` (`src/col/f2/preagg/v2.h`, 13512 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPart {
    pub _pad0: [u8; 14],
    pub ncubes: u16,
    pub _pad1: [u8; 16],
    pub dist_off: u64,
    pub cube: [CSiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub sketches: [[CSiftPreaggSketchSpec; 16]; SIFT_PREAGG_MAX_CUBES],
    pub sec_len: u64,
    pub sec_base: u64,
    pub sec_tag: u16,
    pub _pad3: u16,
    pub wire_layout: u32,
    pub _pad4: [u8; 8],
}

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
    pub input_leaves: *mut c_void,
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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggVet {
    pub heap: *mut c_void,
    pub snap: *mut c_void,
    pub _pad0: [u8; 32],
    pub heard_xmin: u64,
    pub _pad1: [u8; 24],
}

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

/// C-ABI mirror of `SiftStoreQuals` (`src/col/f2/store/scan.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreQuals {
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub _pad0: u32,
    pub preds: *mut SiftColPred,
    pub npreds: c_int,
    pub possible: bool,
    pub recheck: bool,
    pub _pad1: [u8; 2],
    pub cx: *mut c_void,
    pub nrt: c_int,
    pub _pad2: u32,
    pub rt: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggVisibleParts {
    pub clean: *mut *const SiftPartDesc,
    pub cd_bloom: *mut u64,
    pub nclean: c_int,
    pub nparts: c_int,
}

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
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjHost {
    pub derived: *mut c_void,
    pub preagg_inputs: u64,
    pub filter: *const c_void,
    pub live: bool,
    pub _pad0: [u8; 7],
    pub rel: *mut c_void,
    pub store: *mut c_void,
    pub heap: *mut c_void,
    pub snap: *mut c_void,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub _pad1: u32,
    pub preds: *const c_void,
    pub npreds: c_int,
    pub _pad2: u32,
}

impl CSiftAggProjHost {
    pub fn for_base(
        heap: *mut c_void,
        rel: *mut c_void,
        snap: *mut c_void,
        store: *mut c_void,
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

#[allow(unused_imports)]
pub use crate::f2::agg::proj::ctx_key::CSiftAggBaseParts;

#[allow(unused_imports)]
pub use crate::abi::sift_types::SiftPlanPartList as CSiftPlanPartList;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPlanSnapshot {
    pub _pad0: [u8; 16],
    pub manifest_version: u64,
    pub _pad1: [u8; 60],
    pub npartitions: c_int,
    pub partitions: *const u8,
    pub partlists: *const CSiftPlanPartList,
    pub tails: *const CSiftPartTailView,
    pub _pad2: [u8; 496],
}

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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggMonthDaySplit {
    pub has_interior: bool,
    pub _pad0: [u8; 3],
    pub first_month: i32,
    pub last_month: i32,
    pub interior_lo: i32,
    pub interior_hi: i32,
    pub nboundary: c_int,
    pub boundary: [[i32; 2]; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggGran {
    pub ncells: u32,
    pub granule: u32,
    pub cells: *mut c_void,
    pub rel: *mut c_void,
    pub pp: *const c_void,
    pub cx: *mut c_void,
    pub dist: [usize; 3],
    pub span: *mut c_void,
    pub borrowed: bool,
    pub pruned_all: bool,
    pub _pad0: [u8; 6],
    pub read_key: u64,
    pub soa: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgItem {
    pub expr: *mut c_void,
    pub restype: u32,
    pub nin: c_int,
    pub col: [CSiftAggCol; 256],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedPredicate {
    pub _pad0: [u8; 8],
    pub context: *mut c_void,
    pub qual: *mut c_void,
    pub slot: *mut c_void,
    pub attrs: *mut c_void,
}

#[repr(C)]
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
#[derive(Copy, Clone, Debug)]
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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPgPlanRelInfo {
    pub glob: *const c_void,
    pub glob_cx: *mut c_void,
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

#[repr(C)]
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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDerivedLeafInput {
    pub pruned: bool,
    pub has_derived: bool,
    pub live_enabled: bool,
    pub has_prior_cd: bool,
    pub cd_matches: bool,
    pub prior_cd_ready: bool,
    pub has_col_delta: bool,
    pub has_dv_delta: bool,
    pub baseline_valid: bool,
    pub has_rel_edit: bool,
    pub delta_bounded: bool,
}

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
