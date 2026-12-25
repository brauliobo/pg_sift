//! Shared C-ABI struct mirrors and Format 1 constants for `r3_f1_bm_ffi`.
//!
//! Every mirrored C struct's size and critical field offsets are verified by
//! compile-time assertions both here and via `StaticAssertDecl` in C.

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::flip2_f1::SiftColBatchC;

pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::BLCKSZ; // 8152
pub const SIFT_COL_CUT_MAX: usize = 4;
pub const SIFT_CONN_MAX_CONNECTIONS: usize = 8;
pub const SIFT_SCOPE_MAX: usize = 4;
pub const SIFT_SCOPE_JOURNALS: usize = 3;
pub const SIFT_COL_MAX_COLS: usize = 128;

pub const SIFT_SEC_DOCMAP: usize = 0;
pub const SIFT_SEC_POSTINGS: usize = 1;
pub const SIFT_SEC_DICT: usize = 2;
pub const SIFT_SEC_DICTIDX: usize = 3;
pub const SIFT_NSECTIONS: usize = 4;

pub const SIFT_SEG_DIRTY: u16 = 0x0001;
pub const SIFT_SEG_SCOPE: u16 = 0x0008;
pub use sift_abi::format::SIFT_SEG_IMMUTABLE;
pub const SIFT_SEG_BYTID: u16 = 0x0010;
pub const SIFT_SEG_BYKEY: u16 = 0x0020;
pub const SIFT_SEG_CUTREC: u16 = 0x0080;
pub const SIFT_SEG_KEYED: u16 = 0x0800;
pub const SIFT_SEG_LSTATS: u16 = 0x1000;
pub const SIFT_SEG_VERS: u16 = 0x0400;

pub const SIFT_COL_FORMAT_TAGS: u8 = 4;
pub const SIFT_COL_FORMAT_VERS: u8 = 4;
pub const SIFT_COL_FORMAT_WIDE: u8 = 5;
pub const SIFT_COL_FORMAT_KINDS: u8 = 6;
pub const SIFT_COL_FORMAT_MINMAX: u8 = 7;
pub const SIFT_COL_FORMAT_CALENDAR: u8 = 8;
pub const SIFT_COL_FORMAT_ROWS: u8 = 9;
pub const SIFT_COL_FORMAT_SETS: u8 = 10;
pub const SIFT_COL_FORMAT_SUPER: u8 = 12;
pub const SIFT_COL_FORMAT_RUNS: u8 = 13;
pub const SIFT_COL_FORMAT_DICTIDX: u8 = 14;
pub const SIFT_COL_FORMAT_PRESENCE: u8 = 15;
pub const SIFT_COL_FORMAT_POINTTID: u8 = 16;
pub const SIFT_COL_FORMAT_KEYED: u8 = 17;
pub const SIFT_COL_FORMAT_HEADS: u8 = 18;
pub const SIFT_COL_FORMAT_EXCEPT: u8 = 19;
pub const SIFT_COL_FORMAT_HLL: u8 = 20;
pub const SIFT_COL_FORMAT_GORDER: u8 = 21;
pub const SIFT_COL_FORMAT_KTAB: u8 = 22;
pub const SIFT_COL_FORMAT_RUNL: u8 = 23;
pub const SIFT_COL_FORMAT_COUNT: u8 = 24;
pub const SIFT_COL_FORMAT_HASH: u8 = 25;
pub const SIFT_COL_FORMAT_CONTAIN: u8 = 26;
pub const SIFT_COL_FORMAT_TSIG: u8 = 29;
pub const SIFT_COL_FORMAT_FINEORD: u8 = 30;
pub const SIFT_COL_FORMAT_GROUPORD: u8 = 31;
pub const SIFT_COL_FORMAT_TEXTORD: u8 = 32;
pub const SIFT_COL_FORMAT_EXACTSLOT: u8 = 33;
pub const SIFT_COL_FORMAT_TABFIRST: u8 = 34;
pub const SIFT_COL_FORMAT_PACKED: u8 = 35;
pub const SIFT_COL_FORMAT_MEASLEN: u8 = 36;
pub const SIFT_COL_FORMAT_ROOT: u8 = 37;
pub const SIFT_COL_FORMAT_ADDRPACK: u8 = 38;
pub const SIFT_COL_FORMAT_DICTPACK: u8 = 39;
pub const SIFT_COL_FORMAT_ENDORD: u8 = 40;
pub const SIFT_COL_FORMAT_ORDLAYOUT: u8 = 41;
pub const SIFT_COL_FORMAT_TEXTPERM: u8 = 42;
pub const SIFT_COL_FORMAT_V43: u8 = 44;
pub const SIFT_COL_FORMAT_CONN: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_SEEKORD: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_SCOPE: u8 = 45;
pub const SIFT_COL_FORMAT_TWOHOP: u8 = 49;
pub const SIFT_COL_FORMAT_SCOPEKEY: u8 = 50;
pub const SIFT_COL_FORMAT_KEYGROUPS: u8 = 51;

pub const DICTS_MAGIC: u32 = 0x4444_4F43;
pub const ZONES_MAGIC: u32 = 0x5A4C_4F43;
pub const LST_MAGIC: u32 = 0x3154_534C;
pub const PAGG_MAGIC: u32 = 0x504C_4F43;
pub const SETS_MAGIC: u32 = 0x544C_4F43;
pub const HLL_MAGIC: u32 = 0x484C_4F43;
pub const RUNS_MAGIC: u32 = 0x524C_4F43;
pub const VERS_MAGIC: u32 = 0x564C_4F43;
pub const SUPER_MAGIC: u32 = 0x5350_5543;
pub const SUPER_KMAGIC: u32 = 0x4B50_5543;
pub const MIRROR_MAGIC: u32 = 0x3152_524D;
pub const SEG_STAMPS_MAGIC: u32 = 0x5054_5343;
pub const SEG_STAMPS_JOURNALS_MAGIC: u32 = 0x4A54_5343;
pub const SEG_CUT_MAGIC: u32 = 0x5455_4343;

pub const DICT_LOOKUP: u32 = 2;
pub const DICT_BLOCKS: u32 = 3;
pub const DICT_LOOKUP_COUNT: u32 = 4;

pub const VU_VEC: u32 = 0x01;
pub const VU_FROZEN: u32 = 0x02;

pub const SETS_EXACT: u32 = 0x01;
pub const SETS_BLOOM: u32 = 0x02;
pub const SETS_PRES: u32 = 0x04;
pub const RUNS_ORD: u32 = 0x01;
pub const RUNS_IDENT: u32 = 0x02;

pub const SIFT_CPOINT_MAGIC: u32 = 0x4B4C_4F43;
pub const SIFT_CPOINT_VERSION_ROWS: u32 = 2;
pub const SIFT_CPOINT_VERSION: u32 = 3;
pub const SIFT_CPOINT_VERSION_ORD: u32 = 4;
pub const SIFT_CPOINT_MODE_ROWS: u32 = 0;
pub const SIFT_CPOINT_MODE_TIDS: u32 = 1;
pub const SIFT_CPOINT_MODE_ORDER: u32 = 2;
pub const SIFT_CPOINT_MODE_ZROWS: u32 = 3;
pub const SIFT_CPOINT_EXACT: u32 = 0x100;
pub const SIFT_CPOINT_PACKED: u32 = 0x200;
pub const SIFT_CPOINT_TID_LIST: u64 = 0x8000;
pub const SIFT_CPOINT_TID_MAXOFF: u64 = 512;
pub const SIFT_CPOINT_EMPTY: u64 = u64::MAX;
pub const SIFT_CPOINT_LIST: u32 = 1u32 << 31;
pub const SIFT_CPOINT_DENSE: u32 = 0x7FFF_FFFF;
pub const SIFT_CPOINT_DENSE_ROWS: u32 = 4096;
pub const SIFT_CPOINT_DENSE_SHARE: u32 = 64;
pub const SIFT_CPOINT_SEG_ROWS: u64 = 1u64 << 30;
pub const SIFT_CPOINT_BUILD_ROWS: u64 = 1u64 << 25;
pub const SIFT_CPOINT_RECLEN: u64 = 32;
pub const SIFT_CPOINT_PK_PAR: u64 = 32;
pub const SIFT_CPOINT_PK_RBITS: u32 = 16;

pub const SIFT_CSET_EXACT: u8 = 1;
pub const SIFT_CSET_RUNS: u8 = 5;
pub const SIFT_CSET_LIMIT: i64 = 32;
pub const SIFT_CSET_PRES_PCT: i64 = 3;
pub const SIFT_CSET_FILTER_PCT: usize = 5;
pub const SIFT_CRUN_ORD: u8 = 1;

pub const SIFT_SUPER_MIN_FAN: u32 = 2;
pub const SIFT_SUPER_MAX_FAN: usize = 256;
pub const SIFT_SUPER_KEY_ROWS: u32 = 131_072;
pub const SIFT_PAGG_KEYGROUP_PERMILLE: u32 = 100;
pub const SIFT_PAGG_KEYGROUP_MINMAX_GROUPS: u32 = 16;
pub const SIFT_PAGG_SCOPE_DIM_ROWS: u8 = 8;

pub const SIFT_CGORD_ROWS_FINE: u32 = 512;
pub const SIFT_CGORD_HDR: usize = 32;
pub const SIFT_CGORD_L_WHOLE: c_int = 0;

pub use sift_abi::col::SIFT_COLD_DERIVED;
pub use sift_abi::col::SIFT_COLD_FOUND;
pub use sift_abi::col::SIFT_COLD_SCOPE;
pub use sift_abi::col::SIFT_COLK_GROUP;
pub use sift_abi::col::SIFT_COLK_SCALAR;
pub const SIFT_COL_DICT_MAX_BYTES: i64 = 64 * 1024 * 1024;
pub const SIFT_ESET_ROWS: usize = 16_384;
pub const SIFT_BLOB_MIN: usize = 8192;
pub const SIFT_BLOB_MEM: usize = 262_144;
pub const SIFT_MEM_SOFT: c_int = 1;
pub const SIFT_BUDGET_MAINT_MEM: u8 = 2;

pub const SIFT_HLL_HDR: usize = 8;
pub const SIFT_HLL_M: usize = 1 << 14;
pub const SIFT_HLL_MAX_BYTES: usize = SIFT_HLL_HDR + SIFT_HLL_M * 6 / 8;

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

/// C-ABI mirror of `SiftConnStamp` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SiftConnStampC {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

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

/// C-ABI mirror of `SiftSectionRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSectionRefC {
    pub off: u64,
    pub len: u64,
}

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

/// Opaque storage matching `sizeof(SiftMemTracker) == 112`, `align == 8`, with `budget` at offset 24.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMemTrackerC {
    pub _head: [u64; 3],
    pub budget: usize,
    pub _tail: [u64; 10],
}

/// C-ABI mirror of `VersHeader` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct VersHeaderC {
    pub magic: u32,
    pub version: u32,
    pub nsb: u32,
    pub flags: u32,
    pub min_xid: u32,
    pub max_xid: u32,
    pub blob_bytes: u64,
}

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

/// C-ABI mirror of `LstHeader` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LstHeaderC {
    pub magic: u32,
    pub ncols: u32,
    pub nsb: u32,
    pub nsample: u32,
    pub len: u64,
}

/// C-ABI mirror of `LstLeaf` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LstLeafC {
    pub nvals: f64,
    pub nnull: f64,
    pub sum: f64,
    pub span: f64,
    pub nzone: f64,
    pub novf: f64,
    pub min: i64,
    pub max: i64,
    pub sample_off: u64,
    pub flags: u32,
    pub pad: u32,
}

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

/// C-ABI mirror of `SetsHeader` / `RunsHeader` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SetsHeaderC {
    pub magic: u32,
    pub version: u32,
    pub nleaves: u32,
    pub nsb: u32,
}

/// C-ABI mirror of `SetsLeaf` / `RunsLeaf` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SetsLeafC {
    pub leaf: u32,
    pub flags: u32,
    pub dir_off: u64,
    pub bytes: u64,
}

/// C-ABI mirror of `MirrorHeader` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct MirrorHeaderC {
    pub magic: u32,
    pub nranges: u32,
    pub len: u64,
    pub sum: u64,
}

/// C-ABI mirror of `MirrorRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct MirrorRangeC {
    pub off: u64,
    pub len: u32,
    pub at: u32,
}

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

/// Callback type for `sift_colw_on_first_unit`.
pub type SiftColFirstUnitFn = Option<unsafe extern "C" fn(*mut c_void, *const SiftColBatchC)>;

pub const SEG_HDR_EXTENTS_OFF: usize = offset_of!(SiftSegHeaderDataC, _flex_pad);

const _: () = assert!(size_of::<SiftColSBRefC>() == 32);
const _: () = assert!(size_of::<SiftConnStampC>() == 16);
const _: () = assert!(size_of::<SiftColFillC>() == 40);
const _: () = assert!(size_of::<SiftSectionRefC>() == 16);
const _: () = assert!(size_of::<SiftSegHeaderDataC>() == 136);
const _: () = assert!(offset_of!(SiftSegHeaderDataC, nextents) == 128);
const _: () = assert!(SEG_HDR_EXTENTS_OFF == 132);
const _: () = assert!(size_of::<SiftMemTrackerC>() == 112);
const _: () = assert!(offset_of!(SiftMemTrackerC, budget) == 24);
const _: () = assert!(size_of::<VersHeaderC>() == 32);
const _: () = assert!(size_of::<VersUnitC>() == 32);
const _: () = assert!(size_of::<LstHeaderC>() == 24);
const _: () = assert!(size_of::<LstLeafC>() == 80);
const _: () = assert!(size_of::<SuperHeaderC>() == 32);
const _: () = assert!(size_of::<SetsHeaderC>() == 16);
const _: () = assert!(size_of::<SetsLeafC>() == 24);
const _: () = assert!(size_of::<MirrorHeaderC>() == 24);
const _: () = assert!(size_of::<MirrorRangeC>() == 16);
const _: () = assert!(size_of::<ZoneArraysC>() == 88);

// PG host runtime hooks defined in `src/col/f1/seg_write/r3_pg_hooks.c`
// (all throwing PG operations wrapped in `SIFT_HOST_TRY`).
/// Direct Rust forwarder to `r3_core_ffi::memtrack::sift_mem_used`.
///
/// # Safety
/// `t` must be a valid `SiftMemTracker`.
#[inline]
pub unsafe fn sift_mem_used(t: *mut SiftMemTrackerC) -> usize {
    unsafe { crate::r3_core_ffi::memtrack::sift_mem_used(t.cast()) }
}

/// Direct Rust forwarder to `r3_core_ffi::writer::sift_sw_tell`.
///
/// # Safety
/// `sw` must be a valid `SiftStreamWriter`.
#[inline]
pub unsafe fn sift_sw_tell(sw: *const c_void) -> u64 {
    unsafe { crate::r3_core_ffi::writer::sift_sw_tell(sw.cast()) }
}

unsafe extern "C" {
    pub fn sift_r3_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const core::ffi::c_char,
        small: bool,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_host_pg_mcxt_reset"]
    pub fn sift_r3_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    #[link_name = "sift_host_pg_mcxt_delete"]
    pub fn sift_r3_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_own(
        cx: *mut HostMemCtx,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_si_init(
        cx: *mut HostMemCtx,
        si: *mut StringInfoDataC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_mem_init_sub(
        t: *mut SiftMemTrackerC,
        name: *const core::ffi::c_char,
        cx: *mut HostMemCtx,
        budget: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_mem_rebase(t: *mut SiftMemTrackerC, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_mem_pressure(t: *mut SiftMemTrackerC, exact: bool) -> c_int;
    pub fn sift_r3_mem_assert_within(t: *mut SiftMemTrackerC, err: *mut SiftErrBuf) -> SiftStatus;

    pub fn sift_r3_sw_begin(
        wt: *mut c_void,
        seg_gen: u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_sw_write(
        sw: *mut c_void,
        data: *const c_void,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_sw_write_file(
        sw: *mut c_void,
        file: *mut sift_abi::HostBufFile,
        len: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_sw_finish(
        sw: *mut c_void,
        n_out: *mut c_int,
        ext_out: *mut *mut crate::flip7_core_root::extent::SiftExtent,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_live_write(
        wt: *mut c_void,
        seg_gen: u64,
        nsb_span: u32,
        rows: u64,
        first_out: *mut u32,
        npages_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_wt_write_seghdr(
        wt: *mut c_void,
        hdr: *const SiftSegHeaderDataC,
        ext: *const crate::flip7_core_root::extent::SiftExtent,
        n: u32,
        extra: *const c_void,
        extralen: u32,
        blk_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_fill_batch(
        fill: *mut SiftColFillC,
        batch: *mut SiftColBatchC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_fill_stamp(
        fill: *const SiftColFillC,
        idx: c_int,
        out: *mut SiftConnStampC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_fill_scope_journals(
        fill: *const SiftColFillC,
        scope: c_int,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_fill_scope_stamp(
        fill: *const SiftColFillC,
        scope: c_int,
        journal: c_int,
        out: *mut SiftConnStampC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_first_unit_cb(
        fn_ptr: SiftColFirstUnitFn,
        arg: *mut c_void,
        batch: *const SiftColBatchC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub use super::seg::zone_prune::{sift_lst_leaf, sift_lst_nsample, sift_lst_sampled};

pub use crate::r3_col_ffi::pg_prim::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
};
