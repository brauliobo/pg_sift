pub use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
pub use crate::abi::consts::{SIFT_COL_MAX_COLS, SIFT_SEG_SCOPE};
pub(crate) use crate::bm25::consts::{SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEG_DIRTY};
pub(crate) use crate::bm25::seg_abi::{SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS};
pub(crate) use crate::col::common::SIFT_SCOPE_JOURNALS;
pub use crate::col::scope::journal::SiftConnStampC;
pub use crate::consts::SIFT_COL_FORMAT_KEYED;
pub use crate::consts::SIFT_COL_FORMAT_KINDS;
pub use crate::consts::SIFT_COL_FORMAT_PRESENCE;
pub(crate) use crate::consts::SIFT_CRUN_ORD;
pub(crate) use crate::consts::{DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT};
pub use crate::consts::{MIRROR_MAGIC, SEG_CUT_MAGIC, SEG_STAMPS_JOURNALS_MAGIC, SEG_STAMPS_MAGIC};
pub use crate::consts::{
    SIFT_COL_CUT_MAX, SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_MAX, SIFT_SEG_BYKEY, SIFT_SEG_BYTID,
};
pub use crate::consts::{SIFT_COL_FORMAT_TAGS, SIFT_SEG_KEYED, SIFT_SEG_LSTATS, SIFT_SEG_VERS};
pub(crate) use crate::consts::{
    SIFT_CPOINT_DENSE, SIFT_CPOINT_EMPTY, SIFT_CPOINT_LIST, SIFT_CPOINT_TID_MAXOFF,
};
pub use crate::consts::{SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN};
use crate::core::SiftColBatchC;
pub use crate::core::spool::SIFT_ESET_ROWS;
pub(crate) use crate::table::col::gorder::meta::SIFT_CGORD_L_WHOLE;
pub use crate::table::col::gorder::read::{SIFT_CGORD_HDR, SIFT_CGORD_ROWS_FINE};
pub(crate) use crate::table::col::point::SIFT_CPOINT_PK_RBITS;
pub(crate) use crate::table::col::point::SIFT_CPOINT_TID_LIST;
pub(crate) use crate::table::col::setsum::{SIFT_CSET_EXACT, SIFT_CSET_RUNS};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
pub use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_SCOPE, SIFT_COLK_GROUP, SIFT_COLK_SCALAR};
pub use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_SEG_IMMUTABLE};
pub use sift_abi::pg::BLCKSZ; // 8152
pub use sift_f1_store::bm_abi_consts::*;
pub use sift_pg_col::host::types::{
    SetsLeafC, SiftColFillC, SiftColSBRefC, SiftSectionRefC, SiftSegHeaderDataC, SuperHeaderC,
    VersUnitC, ZoneArraysC,
};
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
/// C-ABI mirror of `SetsHeader` / `RunsHeader` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SetsHeaderC {
    pub magic: u32,
    pub version: u32,
    pub nleaves: u32,
    pub nsb: u32,
}
pub use crate::core::mirror::{MirrorHeaderC, MirrorRangeC};
pub type SiftColFirstUnitFn = Option<unsafe fn(*mut c_void, *const SiftColBatchC)>;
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
#[inline]
pub unsafe fn sift_mem_used(t: *mut SiftMemTrackerC) -> usize {
    unsafe { crate::host::sift_mem_used(t.cast()) }
}
#[inline]
pub unsafe fn sift_sw_tell(sw: *const sift_abi::handles::SiftStreamWriter) -> u64 {
    unsafe { (*sw.cast::<sift_pg_base::abi::engine::CStreamWriter>()).pos }
}
pub use crate::col::pg_prim::sift_cpg_mcxt_current as sift_r3_mcxt_current;
pub use crate::col::pg_prim::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
pub(crate) use crate::leaf::segment_callbacks::{
    sift_r3_fill_scope_journals, sift_r3_fill_scope_stamp, sift_r3_fill_stamp,
    sift_r3_first_unit_cb, sift_r3_live_write, sift_r3_mcxt_create, sift_r3_mem_init_sub,
    sift_r3_mem_pressure, sift_r3_mem_rebase, sift_r3_si_init, sift_r3_sw_begin, sift_r3_sw_finish,
    sift_r3_sw_write, sift_r3_sw_write_file, sift_r3_wt_write_seghdr,
};
pub use crate::pg::externs::sift_host_pg_mcxt_delete as sift_r3_mcxt_delete;
pub use crate::pg::externs::sift_host_pg_mcxt_reset as sift_r3_mcxt_reset;
pub use crate::seg::zone_prune::{sift_lst_leaf, sift_lst_nsample, sift_lst_sampled};
pub const SEG_HDR_EXTENTS_OFF: usize = offset_of!(SiftSegHeaderDataC, _flex_pad);
