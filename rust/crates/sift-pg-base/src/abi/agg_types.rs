//! Shared aggregation, projection, vexpr, and storage-plan `#[repr(C)]` ABI types lifted into
//! `sift-pg-base` so `sift-pg-agg-exec`, `sift-pg-f2-storage`, and `sift-pg-agg-plan` compile
//! in parallel.
use crate::abi::consts::{
    SIFT_PROJ_LAYOUT_MAX, SIFT_PROJ_MAX_COLS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
    SIFT_STAR_MAX_PAY,
};
use crate::abi::sift_types::CSiftPartSpec;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::agg::{
    MAX_ELEMENT_COLUMNS as SIFT_AGG_XELEM_COLS, MAX_GROUP_KEYS as SIFT_AGG_MAX_KEYS,
    MAX_UNNEST_STREAMS as SIFT_AGG_XSTREAMS, MAX_UNNEST_TESTS as SIFT_AGG_XTESTS,
};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::format::SIFT_KEY_ORDER_MAX;

pub const SIFT_PIN_ACTIVE_WORDS: usize = 130;
pub const SIFT_SEL_SLACK: usize = 8;
pub const ESRCH: c_int = 3;
pub const STWO_KEY_CONST: u8 = 9;
pub const SIFT_AGG_MAX_DERIVE: usize = 64;
pub const SIFT_AGG_MAX_CASE: usize = 4;
pub const SIFT_AGG_ELSE_BYTES: usize = 12;
pub const SIFT_AGG_MAX_DCOLS: usize = 8;
pub const SIFT_AGG_MAX_FCOLS: usize = 128;
pub const SIFT_AGG_MAX_TOPK_ITEMS: usize = 12;
pub const SIFT_AGG_RESID_COLS: usize = 16;
pub const SIFT_AGG_XCMPS: usize = 4;
pub const SIFT_VEXPR_MAX_MASKS: usize = 16;
pub const SIFT_VEXPR_MAX_OPS: usize = 1024;
pub const SIFT_VEXPR_MAX_ARGS: usize = 255;
pub const SIFT_GPU_DICT_CMPS: usize = 4;
pub const SIFT_GPU_ZONE_TESTS: usize = 8;

/// C-ABI mirror of `SiftScanRowMask` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScanRowMask {
    pub rows: unsafe extern "C" fn(*const c_void, u64, u32) -> *const u64,
    pub arg: *const c_void,
}

/// C-ABI mirror of `SiftStoreSchema` (`src/core/store/ops.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreSchemaFull {
    pub _pad0: [u8; 24],
    pub att_first: *const i32,
    pub att_nleaves: *const i32,
    pub att_opfamily: *const u32,
    pub leaf_kinds: *const u32,
    pub leaf_hints: *const u8,
}

/// C-ABI mirror of `SiftVkTopk` (`src/agg/vk/vk.h`, size 20).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkTopk {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u8; 8],
    pub cover: u32,
}

/// C-ABI mirror of `SiftParPartHdr` (`src/core/scan_types.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParPartHdr {
    pub ngranules: u32,
    pub flags: u16,
    pub child_idx: u16,
    pub est_work: u64,
}

/// C-ABI mirror of `SiftParPlan` (`src/core/scan_types.h`, size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParPlan {
    pub refs: *mut c_void,
    pub ref_bytes: usize,
    pub nrefs: u32,
    pub _pad0: u32,
    pub staged_dead: *mut u64,
    pub nstaged: u32,
    pub _pad1: u32,
    pub cdview: *mut c_void,
    pub cdview_bytes: u32,
}

/// C-ABI mirror of `SiftExecDictStats` (`src/col/dict_stats.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftExecDictStats {
    pub code_u32_decodes: u64,
    pub code_i64_temps: u64,
    pub str_view_allocs: u64,
    pub group_batches: u64,
    pub dist_batches: u64,
    pub shared_batches: u64,
}

/// C-ABI mirror of `SiftAggCol` in `src/agg/engine.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggCol {
    pub attno: c_int,
    pub typid: u32,
    pub scale: c_int,
    pub jleaf: c_int,
    pub jmember: c_int,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub src: u32,
    pub dim: c_int,
    pub slot: c_int,
    pub derive: c_int,
    pub collid: u32,
}

/// C-ABI mirror of `SiftAggDerive` in `src/agg/engine.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggDerive {
    pub kind: u32,
    pub src: CSiftAggCol,
    pub aux: i64,
    pub ncond: c_int,
    pub cond: [CSiftAggCol; SIFT_AGG_MAX_CASE],
    pub cval: [i64; SIFT_AGG_MAX_CASE],
    pub else_len: c_int,
    pub else_bytes: [u8; SIFT_AGG_ELSE_BYTES],
    pub utf8: bool,
}

/// C-ABI mirror of `SiftAggTopKItem` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTopKItem {
    pub pos: i32,
    pub sortop: u32,
    pub collid: u32,
    pub nulls_first: bool,
}

/// C-ABI mirror of `SiftUnnestIn` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnnestIn {
    pub lay: *const CSiftArrayLayout,
    pub parent_mask: *const u64,
    pub elem_mask: *const u64,
    pub poison: *const u64,
    pub doc_valid: *const u64,
    pub left: bool,
}

/// C-ABI mirror of `SiftVexprMaskIn`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprMaskIn {
    pub bits: *const u64,
    pub valid: *const u64,
}

/// C-ABI mirror of `SiftProjKey` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftProjKey {
    pub leaf: i16,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
}

/// C-ABI mirror of `SiftProjSpec` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjSpec {
    pub nkeys: c_int,
    pub key: [CSiftProjKey; SIFT_PROJ_MAX_COLS],
    pub all_columns: bool,
    pub ninclude: c_int,
    pub include: [i16; SIFT_PROJ_MAX_COLS],
}

/// C-ABI mirror of `SiftProjColumn` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjColumn {
    pub name: *const c_char,
    pub kind: u32,
    pub scale: u8,
    pub numeric: bool,
    pub boolean: bool,
    pub usable: bool,
}

/// C-ABI mirror of `SiftProjColumns` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjColumns {
    pub n: c_int,
    pub col: *const CSiftProjColumn,
}

/// C-ABI mirror of `SiftProjLayoutCol` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjLayoutCol {
    pub role: u8,
    pub kind: u32,
    pub leaf: i16,
}

/// C-ABI mirror of `SiftProjPartSpec` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjPartSpec {
    pub spec: CSiftPartSpec,
    pub nlay: c_int,
    pub lay: [CSiftProjLayoutCol; SIFT_PROJ_LAYOUT_MAX],
    pub kinds: [u32; SIFT_PROJ_LAYOUT_MAX],
    pub hints: [u8; SIFT_PROJ_LAYOUT_MAX],
    pub scales: [u8; SIFT_PROJ_LAYOUT_MAX],
    pub sort: [u16; SIFT_KEY_ORDER_MAX],
}

/// C-ABI mirror of `SiftAggCall` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCall<Col = CSiftAggCol> {
    pub kind: u32,
    pub arg: Col,
    pub arg2: Col,
    pub nxcols: c_int,
    pub xcol: [Col; SIFT_AGG_MAX_DCOLS - 1],
    pub fclause: c_int,
    pub dist_fuse_key: i16,
    pub restype: u32,
    pub sep: *const c_void,
}

/// C-ABI mirror of `SiftAggBin` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CSiftAggBin {
    pub key: c_int,
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub status: u32,
}

/// C-ABI mirror of `SiftAggRowOut` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRowOut {
    pub from: u32,
    pub at: c_int,
}

/// C-ABI mirror of `SiftAggXSeries` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXSeries {
    pub lo: c_int,
    pub hi: c_int,
    pub step: i64,
    pub r#type: u32,
    pub left: bool,
}

/// C-ABI mirror of `SiftAggXDim` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXDim {
    pub mode: u32,
    pub first_row: bool,
    pub probed: bool,
    pub at_most_one: bool,
    pub nkeys: c_int,
    pub null_safe: u32,
    pub guard_dims: u32,
    pub guard_any_row: u32,
    pub fatt: [c_int; SIFT_STAR_MAX_KEYS],
    pub ftype: [u32; SIFT_STAR_MAX_KEYS],
    pub fsrc: [u32; SIFT_STAR_MAX_KEYS],
    pub fdim: [c_int; SIFT_STAR_MAX_KEYS],
    pub fslot: [c_int; SIFT_STAR_MAX_KEYS],
    pub kx: [c_int; SIFT_STAR_MAX_KEYS],
    pub kres: [c_int; SIFT_STAR_MAX_KEYS],
    pub ktype: [u32; SIFT_STAR_MAX_KEYS],
    pub kcol: [i16; SIFT_STAR_MAX_KEYS],
    pub kvarno: [u32; SIFT_STAR_MAX_KEYS],
    pub npay: c_int,
    pub pcol: [i16; SIFT_STAR_MAX_PAY],
    pub ptype: [u32; SIFT_STAR_MAX_PAY],
    pub span: f64,
    pub plan_rows: f64,
    pub sparse: bool,
    pub pvarno: [u32; SIFT_STAR_MAX_PAY],
    pub pres: [c_int; SIFT_STAR_MAX_PAY],
    pub prow_ref: u32,
    pub scope_summary_oid: u32,
    pub scope_ord: c_int,
    pub scope_keys: *mut c_void,
}

/// C-ABI mirror of `SiftAggXElem` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXElem {
    pub r#fn: u32,
    pub attno: c_int,
    pub r#type: u32,
    pub group_leaf: c_int,
    pub image: u32,
    pub key: *mut c_char,
    pub left: bool,
    pub semi: bool,
    pub vread: u32,
    pub ncols: c_int,
    pub col_leaf: [c_int; SIFT_AGG_XELEM_COLS],
    pub col_type: [u32; SIFT_AGG_XELEM_COLS],
    pub col_kind: [bool; SIFT_AGG_XELEM_COLS],
    pub col_valid_type: [u32; SIFT_AGG_XELEM_COLS],
}

impl CSiftAggXElem {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            r#fn: 0,
            attno: 0,
            r#type: 0,
            group_leaf: 0,
            image: 0,
            key: core::ptr::null_mut(),
            left: false,
            semi: false,
            vread: 0,
            ncols: 0,
            col_leaf: [0; SIFT_AGG_XELEM_COLS],
            col_type: [0; SIFT_AGG_XELEM_COLS],
            col_kind: [false; SIFT_AGG_XELEM_COLS],
            col_valid_type: [0; SIFT_AGG_XELEM_COLS],
        }
    }
}

/// C-ABI mirror of `SiftAggXCmp` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXCmp {
    pub op: c_int,
    pub elem: c_int,
    pub outer: c_int,
    pub outer_type: u32,
    pub group: c_int,
}

/// C-ABI mirror of `SiftAggXTest` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXTest {
    pub need: c_int,
    pub nullable: bool,
    pub joined: bool,
    pub stream: c_int,
    pub doc_leaf: c_int,
    pub dim: c_int,
    pub ndims: c_int,
    pub stage: c_int,
    pub ncmps: c_int,
    pub cmp: [CSiftAggXCmp; SIFT_AGG_XCMPS],
}

impl CSiftAggXTest {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            need: 0,
            nullable: false,
            joined: false,
            stream: 0,
            doc_leaf: -1,
            dim: -1,
            ndims: 0,
            stage: -1,
            ncmps: 0,
            cmp: [CSiftAggXCmp {
                op: 0,
                elem: 0,
                outer: 0,
                outer_type: 0,
                group: 0,
            }; SIFT_AGG_XCMPS],
        }
    }
}

/// C-ABI mirror of `SiftAggExt` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggExt {
    pub ndims: c_int,
    pub dim: [CSiftAggXDim; SIFT_STAR_MAX_DIMS],
    pub series: CSiftAggXSeries,
    pub kexpr: *mut c_void,
    pub jexpr: *mut c_void,
    pub resid: *mut c_void,
    pub on: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub nrcol: c_int,
    pub rcol: [CSiftAggCol; SIFT_AGG_RESID_COLS],
    pub unnest: bool,
    pub row_tests: bool,
    pub elem: CSiftAggXElem,
    pub nstreams: c_int,
    pub streams: [CSiftAggXElem; SIFT_AGG_XSTREAMS - 1],
    pub r#where: *mut c_void,
    pub elem_where: *mut c_void,
    pub ntests: c_int,
    pub test: [CSiftAggXTest; SIFT_AGG_XTESTS],
    pub test_quals: *mut c_void,
    pub elem_names: *mut c_void,
    pub elem_array: *mut c_void,
    pub stream_names: *mut c_void,
    pub stream_arrays: *mut c_void,
    pub heap_where: *mut c_void,
    pub late_probe: *mut c_void,
    pub late_joined: bool,
    pub quals_first: bool,
    pub cut_equi_only: bool,
    pub jexpr_row: bool,
    pub key_raises: bool,
    pub late_where: *mut c_void,
    pub empty_reads: u32,
    pub nmain: c_int,
    pub td_after: c_int,
    pub td_empty_none: u32,
    pub td_empty_any_row: u32,
    pub dim_empty_none: u32,
    pub dim_null_skips_fact: u32,
    pub probe_empty: u32,
    pub first_quals: *mut c_void,
    pub test_inits: *mut c_void,
}

/// C-ABI mirror of `SiftAggSpec` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSpec<Key = *mut CSiftAggCol, Col = CSiftAggCol> {
    pub cpu_rows: *const c_void,
    pub scope_weights: *const c_void,
    pub relid: u32,
    pub is_table: bool,
    pub nparts: c_int,
    pub part_index: *mut u32,
    pub part_ncols: c_int,
    pub part_attno: *mut i16,
    pub part_is_table: *mut bool,
    pub prune: *mut c_void,
    pub prune_rels: *mut c_void,
    pub prune_array: *mut c_void,
    pub prune_opt: *mut c_void,
    pub parts_removed: c_int,
    pub parts_none: bool,
    pub part_finish: bool,
    pub nkeys: c_int,
    pub key: Key,
    pub naggs: c_int,
    pub agg: *mut CSiftAggCall<Col>,
    pub nsets: c_int,
    pub set_mask: *mut u32,
    pub nfuncs: c_int,
    pub func: *mut c_void,
    pub fact_quals: *mut c_void,
    pub indexqual: *mut c_void,
    pub nfilters: c_int,
    pub filter: *mut c_void,
    pub nfcols: c_int,
    pub fcol: [CSiftAggCol; SIFT_AGG_MAX_FCOLS],
    pub nbins: c_int,
    pub bin: [CSiftAggBin; SIFT_AGG_MAX_KEYS],
    pub exact_numeric_paths: *mut c_void,
    pub jmembers: *mut c_void,
    pub jsonqual: *mut c_void,
    pub vqual: *mut c_void,
    pub vqual_prune_n: c_int,
    pub vqual_ordered: bool,
    pub ext: *mut CSiftAggExt,
    pub text_indexoid: u32,
    pub text_queries: *mut c_void,
    pub par_strategy: c_int,
    pub par_workers: c_int,
    pub nderive: c_int,
    pub derive: [CSiftAggDerive; SIFT_AGG_MAX_DERIVE],
    pub affine: bool,
    pub aff_type: u32,
    pub aff_lo: i64,
    pub aff_hi: i64,
    pub topn_desc: *mut c_void,
    pub agg_desc: *mut c_void,
    pub serial_because: *const c_char,
    pub derived_preagg: u32,
    pub derived_preagg_cube1: c_int,
    pub derived_list_preagg: u32,
    pub derived_list_uncovered_share: f64,
    pub derived_dead_left_dim1: i8,
    pub derived_list_veto: *mut c_void,
    pub derived_quals_implied: bool,
    pub gen_written: *mut c_void,
    pub key_share: f64,
    pub key_runs: f64,
    pub prune_share_ppm: c_int,
    pub nout: c_int,
    pub out: *mut CSiftAggRowOut,
    pub rows: bool,
    pub groups_est: u32,
    pub topk: u32,
    pub topk_count: *mut c_void,
    pub skip: *mut c_void,
    pub skip_rows: u64,
    pub ntopk: c_int,
    pub topk_item: [CSiftAggTopKItem; SIFT_AGG_MAX_TOPK_ITEMS],
    pub topk_ties: bool,
    pub rows_unbounded: bool,
    pub having: bool,
    pub nord: c_int,
    pub ord: [CSiftAggTopKItem; SIFT_AGG_MAX_TOPK_ITEMS],
    pub ord_expr: *mut c_void,
    pub pgexpr: *mut c_void,
    pub constant_groups: bool,
    pub genref: *mut c_void,
    pub tid_range: bool,
    pub may_raise: bool,
    pub date_range_raises: bool,
    pub fuse_paths_flags: u8,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub lock_k: u32,
    pub marker: *mut c_void,
    pub route: *mut c_void,
    pub exec: *mut c_void,
}

/// C-ABI mirror of `SiftVexprNode` (`src/agg/vec.h`, size 2120, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprNode {
    pub kind: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub aux: i32,
    pub i64_val: i64,
    pub f64_val: f64,
    pub flag: bool,
    pub flags: u16,
    pub collid: u32,
    pub zone: *mut c_void,
    pub set: *const c_void,
    pub ext: *const c_void,
    pub value: usize,
    pub nargs: u16,
    pub args: [*const CSiftVexprNode; SIFT_VEXPR_MAX_ARGS],
}

/// Immediate union of `SiftVecOp` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftVecOpImm {
    pub imm_i64: i64,
    pub imm_f64: f64,
    pub set: *const c_void,
    pub ext: *const c_void,
    pub value: usize,
}

impl core::fmt::Debug for CSiftVecOpImm {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // SAFETY: `imm_i64` is a plain integer view of the 8-byte union payload for debug printing.
        let v = unsafe { self.imm_i64 };
        write!(f, "CSiftVecOpImm({v})")
    }
}

/// C-ABI mirror of `SiftVecOp` (`src/agg/vec.h`, size 40, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVecOp {
    pub op: u8,
    pub r#type: u8,
    pub type_to: u8,
    pub dst: u8,
    pub a: u8,
    pub b: u8,
    pub c: u8,
    pub act: u8,
    pub flags: u16,
    pub scale: i16,
    pub aux: i32,
    pub collid: u32,
    pub zone: *mut c_void,
    pub imm: CSiftVecOpImm,
}

/// C-ABI mirror of `SiftVexprProg` (`src/agg/vec.h`, size 40976).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprProg {
    pub ops: [CSiftVecOp; SIFT_VEXPR_MAX_OPS],
    pub n_ops: u16,
    pub n_regs: u8,
    pub n_masks: u8,
    pub out_is_bool: bool,
    pub wide: bool,
    pub out: u8,
    pub out_type: u32,
    pub out_scale: i16,
}

/// C-ABI mirror of `SiftGpuDictCmp` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictCmp {
    pub slot: c_int,
    pub ne: bool,
    pub str_ptr: *const c_char,
    pub len: u32,
    pub code: *mut CSiftVexprNode,
}

/// C-ABI mirror of `SiftGpuDictQual` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictQual {
    pub n: c_int,
    pub cmp: [CSiftGpuDictCmp; SIFT_GPU_DICT_CMPS],
    pub r#where: *const CSiftVexprNode,
}

/// C-ABI mirror of `SiftScopeMembers` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeMemberArrays {
    pub n: u32,
    pub member: *mut usize,
    pub nkeys: *mut u32,
}

/// C-ABI mirror of `SiftMaintDiag` (`src/core/maint/sched_step.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintDiag {
    pub mode: u32,
    pub configured_max: c_int,
    pub effective_max: c_int,
    pub other_bgworkers: c_int,
    pub legacy_workers: c_int,
    pub async_on: bool,
    pub _pad: [u8; 3],
}

/// C-ABI mirror of `SiftAdaptiveFilter` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAdaptiveFilter {
    pub n: c_int,
    pub io_cold: bool,
    pub order: *mut c_int,
    pub cur: *mut c_int,
    pub seg_start: *mut c_int,
    pub seg_end: *mut c_int,
    pub explore_cursor: c_int,
    pub explore_slot: c_int,
    pub granules_seen: u32,
    pub n_reorders: u32,
    pub window: u32,
    pub st: *mut SiftConjunctState,
}

/// C-ABI mirror of `SiftConjunctInit` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftConjunctInit {
    pub col: c_int,
    pub barrier_group: u8,
    pub pass_prior: f64,
    pub cpu_ns_row: f64,
    pub io_bytes_row: f64,
}

/// C-ABI mirror of `SiftConjunctState` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftConjunctState {
    pub col: c_int,
    pub barrier_group: u8,
    pub seen: bool,
    pub seen_cpu: bool,
    pub pass: f64,
    pub cpu: f64,
    pub io: f64,
    pub total_rows_in: u64,
    pub total_rows_out: u64,
    pub total_skipped: u64,
}

crate::from_zeros!(
    CSiftAggCol,
    CSiftVexprMaskIn,
    CSiftAggDerive,
    CSiftProjSpec,
    CSiftVexprNode,
    CSiftVexprProg
);
// SAFETY: all fields accept all-zero bytes.
unsafe impl<Col: crate::zero::FromZeros> crate::zero::FromZeros for CSiftAggCall<Col> {}
// SAFETY: all fields accept all-zero bytes.
unsafe impl<Key: crate::zero::FromZeros, Col: crate::zero::FromZeros> crate::zero::FromZeros
    for CSiftAggSpec<Key, Col>
{
}
