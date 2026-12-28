#[cfg(feature = "host-pg")]
use super::SiftColDictC;
#[cfg(feature = "host-pg")]
use super::agg::SIFT_NSECTIONS;
use super::{SIFT_KTAB_MEAS, SiftCDictC, SiftColSchema, SiftColValueC};
use crate::abi::consts::{SIFT_COL_MAX_COLS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
#[cfg(feature = "host-pg")]
use crate::scope::journal::SiftConnStampC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_BOUND_PAYLOAD;
use sift_f1_store::wire::SiftBound;
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColSelC {
    pub n: u32,
    pub nwords: u32,
    pub count: u32,
    pub bits: *mut u64,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(SiftColSelC);
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColUnitC {
    pub src: *mut c_void,
    pub sb: u32,
    pub nrows: u32,
    pub in_wbuf: bool,
    pub nsu: u32,
    pub except: c_int,
    pub priv_ptr: *mut c_void,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(SiftColUnitC);
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColVecC {
    pub store: c_int,
    pub n: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub codes: *const u32,
    pub dict: *const SiftColDictC,
    pub voff: *const u64,
    pub vbytes: *const c_char,
    pub nulls: *const u64,
    pub ovf: *const u64,
    pub offsets: *const u32,
    pub nrows: u32,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(SiftColVecC);
#[repr(C)]
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColWTestC {
    pub verdict: c_int,
    pub pred: SiftColPredC,
    pub nan_passes: bool,
    pub shape_tail: [u8; 15],
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftConnGen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftConnGenC {
    pub lineage: u64,
    pub records: u64,
    pub trim: u32,
    pub _pad: u32,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftConnSpecs` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnSpecsC {
    pub n: c_int,
    pub automatic: bool,
    pub _pad: [u8; 3],
    pub c: [*mut SiftConnSpecC; 8],
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftConnTags` (2104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnTagsC {
    pub att: i16,
    pub all: bool,
    pub saw_untagged: bool,
    pub n: u32,
    pub fill: Option<unsafe extern "C" fn(*mut SiftConnTagsC, *mut c_void)>,
    pub arg: *mut c_void,
    pub page_tags: [u64; SIFT_PJ_TAG_WORDS],
    pub map: [u8; (SIFT_TOMB_TAG_MAX as usize + 8) / 8],
}
/// C-ABI mirror of `SiftColPred` in `src/col/api/source.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColPredC {
    pub col: c_int,
    pub op: c_int,
    pub nvals: c_int,
    pub vals: *const SiftColValueC,
    pub collid: u32,
    pub exc_pass: bool,
}
sift_pg_base::from_zeros!(SiftColPredC);
/// C-ABI mirror of `SiftKeyRange` (`src/core/range.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyRangeC {
    pub keys: SiftRangeC,
    pub shared: bool,
}
sift_pg_base::from_zeros!(SiftKeyRangeC);
/// C-ABI mirror of `SiftCUnitView` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCUnitViewC {
    pub rec: *const u8,
    pub len: u32,
    pub schema: *const SiftColSchema,
    pub nrows: u32,
    pub npages: u32,
    pub pagemask: [u64; SIFT_PAGEMASK_WORDS],
    pub page: [u8; SIFT_SB_PAGES],
    pub keyed: bool,
    pub blocks: *const u32,
    pub koff: *mut u16,
    pub kdone: *mut bool,
    pub koff_bits: *const u8,
    pub koff_left: u64,
    pub kdir: *const u8,
    pub kwidths: u32,
    pub kblk0: u32,
    pub kblk1: u32,
    pub kbody_at: u32,
    pub kbody_end: u32,
    pub kbody_here: bool,
    pub fill: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32)>,
    pub fill_seg: *mut c_void,
    pub fill_u: u32,
    pub rowstart: *const u32,
    pub maxoff: *const u16,
    pub sparse: *const u8,
    pub chunk_off: *const u32,
    pub chunk_len: *const u32,
}
sift_pg_base::from_zeros!(SiftCUnitViewC);
impl Default for SiftCUnitViewC {
    fn default() -> Self {
        Self {
            rec: core::ptr::null(),
            len: 0,
            schema: core::ptr::null(),
            nrows: 0,
            npages: 0,
            pagemask: [0; SIFT_PAGEMASK_WORDS],
            page: [0; SIFT_SB_PAGES],
            keyed: false,
            blocks: core::ptr::null(),
            koff: core::ptr::null_mut(),
            kdone: core::ptr::null_mut(),
            koff_bits: core::ptr::null(),
            koff_left: 0,
            kdir: core::ptr::null(),
            kwidths: 0,
            kblk0: 0,
            kblk1: 0,
            kbody_at: 0,
            kbody_end: 0,
            kbody_here: false,
            fill: None,
            fill_seg: core::ptr::null_mut(),
            fill_u: 0,
            rowstart: core::ptr::null(),
            maxoff: core::ptr::null(),
            sparse: core::ptr::null(),
            chunk_off: core::ptr::null(),
            chunk_len: core::ptr::null(),
        }
    }
}
/// C-ABI mirror of `SiftColPrune` in `src/col/api/source.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColPruneC {
    pub preds: *const SiftColPredC,
    pub npreds: c_int,
    pub any: bool,
    pub nkids: c_int,
    pub kids: *const SiftColPruneC,
    pub range_head: c_int,
    pub range_type: u32,
    pub sip: *const c_void,
    pub set: *const i64,
    pub nset: u32,
    pub key_col: c_int,
    pub sip_stats: *mut c_void,
    pub has_safe_guard: bool,
    pub safe_allow_inf: bool,
    pub safe_type: u32,
    pub safe_col: c_int,
    pub safe_lo: i64,
    pub safe_hi: i64,
}
sift_pg_base::from_zeros!(SiftColPruneC);
impl Default for SiftColPruneC {
    fn default() -> Self {
        Self {
            preds: ptr::null(),
            npreds: 0,
            any: false,
            nkids: 0,
            kids: ptr::null(),
            range_head: 0,
            range_type: 0,
            sip: ptr::null(),
            set: ptr::null(),
            nset: 0,
            key_col: 0,
            sip_stats: ptr::null_mut(),
            has_safe_guard: false,
            safe_allow_inf: false,
            safe_type: 0,
            safe_col: 0,
            safe_lo: 0,
            safe_hi: 0,
        }
    }
}
/// C-ABI mirror of `SiftCPaggSpec` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCPaggSpecC {
    pub lean: bool,
    pub unordered: bool,
    pub off: bool,
    pub fixed: bool,
    pub rfixed: bool,
    pub skipped: *mut c_char,
    pub measlen: bool,
    pub cal_all: bool,
    pub table: bool,
    pub key_table: bool,
    pub minmax: bool,
    pub set: [bool; SIFT_COL_MAX_COLS],
    pub ktn: [u8; SIFT_COL_MAX_COLS],
    pub ktm: [[i16; SIFT_KTAB_MEAS]; SIFT_COL_MAX_COLS],
    pub keyauto: bool,
    pub super_fan: u16,
    pub cal_groups: u32,
    pub dsets: [bool; SIFT_COL_MAX_COLS],
    pub lookup: [bool; SIFT_COL_MAX_COLS],
    pub dict_hash: bool,
    pub lookup_pct: u8,
    pub pres: [bool; SIFT_COL_MAX_COLS],
    pub run: [bool; SIFT_COL_MAX_COLS],
    pub hll: [bool; SIFT_COL_MAX_COLS],
    pub gorder: [bool; SIFT_COL_MAX_COLS],
    pub gorder_coll: [u32; SIFT_COL_MAX_COLS],
    pub glayout: [u8; SIFT_COL_MAX_COLS],
    pub gorderauto: bool,
    pub gorder_group: c_int,
    pub gorder_group_auto: bool,
    pub gorder_only: [bool; SIFT_COL_MAX_COLS],
    pub gorder_listed: bool,
    pub gorder_with: [bool; SIFT_COL_MAX_COLS],
    pub absent: [bool; SIFT_COL_MAX_COLS],
    pub count: [bool; SIFT_COL_MAX_COLS],
    pub point_tid: [bool; SIFT_COL_MAX_COLS],
    pub ndims: c_int,
    pub dim: [SiftCPaggDimC; SIFT_PAGG_MAX_DIMS],
    pub nrollups: c_int,
    pub rollup: [SiftCPaggRollupC; SIFT_PAGG_MAX_ROLLUPS],
    pub max_groups: u32,
    pub permille: u32,
    pub minmax_groups: u32,
    pub dim_rows: u8,
}
sift_pg_base::from_zeros!(SiftCPaggSpecC);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftDirPart` (`src/core/f1/dirchain/dirchain.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirPartC {
    pub lineage: u64,
    pub first: u32,
    pub n: u32,
    pub lo: [u8; 40],
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeFillHeadC {
    pub hook: SiftColFillC,
    pub conn: *mut c_void,
    pub nconn: c_int,
    pub _pad: u32,
    pub state: *mut c_void,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftTomb` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTombC {
    pub key: u64,
    pub xid: u32,
    pub cid: u32,
    pub succ: u64,
    pub kind: u16,
    pub flags: u16,
    pub seq: u32,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(SiftTombC);
pub const MAINT_HALF: f64 = 0.5;
#[cfg(feature = "host-pg")]
pub const SIFT_TOMB_DELETE: c_int = 1;
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftConnSpec` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnSpecC {
    pub fk: *mut c_char,
    pub parent_schema: *mut c_char,
    pub parent_table: *mut c_char,
    pub parent_key: *mut c_char,
}
#[cfg(feature = "host-pg")]
pub const SIFT_TOMB_TAG_MAX: u32 = 16_383;
#[cfg(feature = "host-pg")]
pub const SIFT_PJ_TAG_WORDS: usize = 4;
/// C-ABI mirror of `SiftRange` (`src/core/range.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRangeC {
    pub lo: SiftBoundC,
    pub hi: SiftBoundC,
}
/// C-ABI mirror of `SiftCPaggDim` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPaggDimC {
    pub leaf: i16,
    pub nmeas: u8,
    pub cal: bool,
    pub grain: u8,
    pub no_minmax: bool,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
}
pub const SIFT_PAGG_MAX_DIMS: usize = 16;
/// C-ABI mirror of `SiftCPaggRollup` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPaggRollupC {
    pub list: i16,
    pub ndims: u8,
    pub dim: [i16; SIFT_PAGG_MAX_RDIMS],
    pub nmeas: u8,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
}
pub const SIFT_PAGG_MAX_ROLLUPS: usize = 8;
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColFill` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColFillC {
    pub batch: Option<unsafe extern "C" fn(*mut SiftColFillC, *mut SiftColBatchC)>,
    pub stamp: Option<unsafe extern "C" fn(*const SiftColFillC, c_int) -> SiftConnStampC>,
    pub scope_journals: Option<unsafe extern "C" fn(*const SiftColFillC, c_int) -> c_int>,
    pub scope_stamp:
        Option<unsafe extern "C" fn(*const SiftColFillC, c_int, c_int) -> SiftConnStampC>,
    pub end: Option<unsafe extern "C" fn(*mut SiftColFillC)>,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColSBRef` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColSBRefC {
    pub id: u32,
    pub nrows: u32,
    pub off: u64,
    pub rank_base: u64,
    pub len: u32,
    pub pad: u32,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftSegHeaderData` (136 bytes including trailing flex-align padding;
/// `extents` starts at byte offset 132).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSegHeaderDataC {
    pub seg_gen: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nterms: u64,
    pub avgdl_ref: f32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub live_first: u32,
    pub live_npages: u32,
    pub dictroot_n: u32,
    pub dictroot_off: u64,
    pub sections: [SiftSectionRefC; SIFT_NSECTIONS],
    pub nextents: u32,
    pub _flex_pad: u32,
}
pub const SIFT_CONN_MAX_CONNECTIONS: usize = 8;
pub const SIFT_COL_CUT_MAX: usize = 4;
/// C-ABI mirror of `SiftBound` in `src/core/range.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBoundC {
    pub len: u8,
    pub ncomp: u8,
    pub bytes: [u8; SIFT_BOUND_PAYLOAD],
}
sift_pg_base::from_zeros!(SiftBoundC);
impl From<SiftBound> for SiftBoundC {
    #[inline]
    fn from(b: SiftBound) -> Self {
        Self {
            len: b.len,
            ncomp: b.ncomp,
            bytes: b.bytes,
        }
    }
}
pub const SIFT_PAGG_MAX_MEAS: usize = 8;
pub const SIFT_PAGG_MAX_RDIMS: usize = 6;
/// C-ABI mirror of `SiftColBatch` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColBatchC {
    pub mcxt: *mut HostMemCtx,
    pub schema: *const SiftColSchema,
    pub sb: u32,
    pub nrows: u32,
    pub rowcap: u32,
    pub keys: *mut u64,
    pub keyed: bool,
    pub unsorted: bool,
    pub hasver: bool,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub col: *mut SiftCValsC,
    pub dict: *mut *mut SiftCDictC,
    pub image: *mut SiftColImageC,
    pub dead: *mut u64,
    pub deadrows: u32,
    pub ndead: u32,
}
/// C-ABI mirror of `SiftCSuperLeaf` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCSuperLeafC {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub nvals: u32,
    pub sum_lo: u64,
    pub sum_hi: u64,
    pub sumsq_lo: u64,
    pub sumsq_hi: u64,
    pub flags: u32,
    pub zflags: u32,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `ZoneArrays` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ZoneArraysC {
    pub min: *const i64,
    pub max: *const i64,
    pub sum: *const i64,
    pub nnull: *const u32,
    pub nvals: *const u32,
    pub flags: *const u32,
    pub set: *const [u64; 4],
    pub wmin: *const i64,
    pub wmax: *const i64,
    pub wbad: *const u64,
    pub any_ovf: bool,
    pub any_inl: bool,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SetsLeaf` / `RunsLeaf` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SetsLeafC {
    pub leaf: u32,
    pub flags: u32,
    pub dir_off: u64,
    pub bytes: u64,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `VersUnit` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct VersUnitC {
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
    pub flags: u32,
    pub off: u64,
    pub xlen: u32,
    pub clen: u32,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SuperHeader` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SuperHeaderC {
    pub magic: u32,
    pub fan: u32,
    pub nsu: u32,
    pub nleaf: u32,
    pub cubedir_off: u64,
    pub cube_bytes: u64,
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftSectionRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSectionRefC {
    pub off: u64,
    pub len: u64,
}
/// C-ABI mirror of `SiftColImage` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColImageC {
    pub buf: *mut c_char,
    pub off: usize,
    pub len: usize,
    pub zones: *mut SiftCZoneC,
}
/// C-ABI mirror of `SiftCVals` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCValsC {
    pub n: u32,
    pub cap: u32,
    pub key: *mut i64,
    pub nulls: *mut u64,
    pub ovf: *mut u64,
    pub otag: *mut u8,
    pub eoff: *mut u32,
    pub voff: *mut u32,
    pub vb: *mut c_char,
    pub vcap: usize,
    pub str_bytes: u64,
    pub str_long: bool,
    pub noted: bool,
}
pub const SIFT_COL_DICT_MAX_ENTRY: u32 = 255;
/// C-ABI mirror of `SiftCZone` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCZoneC {
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub nnull: u32,
    pub nvals: u32,
    pub flags: u32,
    pub pad: u32,
    pub set: [u64; 4],
}
sift_pg_base::from_zeros!(SiftCZoneC);
pub const SIFT_CGORD_CAP: usize = 1032;
/// C-ABI `SiftDvDesc` matching `src/core/f1/tomb/tomb.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftDvDesc {
    pub part: u32,
    pub row_lo: u32,
    pub count: u32,
    pub span: u32,
}
/// C-ABI `SiftDvRec` matching `src/core/f1/tomb/tomb.h` (4072 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDvRec {
    pub generation: u64,
    pub xid: u32,
    pub cid: u32,
    pub desc: CSiftDvDesc,
    pub bitmap: bool,
    pub data: [u8; 4039],
}
sift_pg_base::from_zeros!(CSiftDvRec);
/// C-ABI mirror of `SiftCStrSet` in `src/col/f1/ctest.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCStrSetC {
    pub n: c_int,
    pub v: *mut *const SiftColValueC,
}
/// C-ABI mirror of `SiftCTest` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCTestC {
    pub kind: u32,
    pub lo: i64,
    pub hi: i64,
    pub set: *const i64,
    pub nset: u32,
    pub chain: bool,
    pub chain_c: u64,
    pub chain_flip: u64,
    pub chain_bmin: u64,
    pub chain_bmax: u64,
    pub lut: *const u64,
    pub lutbits: u32,
    pub fold: [u64; 4],
    pub fold_valid: bool,
    pub pred: *const SiftColPredC,
    pub strset: *const SiftCStrSetC,
}
sift_pg_base::from_zeros!(SiftCTestC);
/// C-ABI mirror of `OrderCtx` in `src/col/f1/order/bound.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct OrderCtxC {
    pub schema: *const SiftColSchema,
    pub leaf: *const c_int,
    pub nleaf: c_int,
}
/// Row reference compatible with `SiftColRowRef` prefix (`b`, `r`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RowRefC {
    pub b: *const SiftColBatchC,
    pub r: u32,
    pub chunk: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColPreStatsC {
    pub units: f64,
    pub dim: [f64; SIFT_COL_MAX_COLS],
    pub mm: [f64; SIFT_COL_MAX_COLS],
    pub roll: [f64; SIFT_COL_MAX_COLS],
    pub rows: f64,
    pub gunits: f64,
    pub rgroups: f64,
    pub sunits: f64,
    pub sgroups: f64,
}
