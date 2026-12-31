pub(crate) use crate::abi::consts::{SIFT_COL_MAX_COLS, SIFT_DIR_POLICY_MAX, SIFT_PAGEMASK_WORDS, SIFT_PT_WBUFDATA};
pub(crate) use crate::consts::SIFT_COL_IDXPAD;
pub(crate) const SIFT_SB_PAGES: u32 = crate::core::SIFT_SB_PAGES as u32;
use core::ffi::{c_int, c_void};
use sift_abi::ffi::CItemPointerData;
pub(crate) use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
pub(crate) use sift_abi::pg::BLCKSZ;
pub(crate) use sift_col_api::format::SIFT_COL_UNIT_MAX_ROWS;
pub(crate) use sift_f1_store::dml_leaf_consts::*;
pub(crate) use sift_f1_store::enc::SIFT_TBL_MAX_WBUF_PAGES;
use sift_page::PageId;
#[cfg(feature = "testing")]
pub(crate) const SIFT_TBL_WBUF_MIN_KB: c_int = 2048;
pub(crate) use crate::abi::bm::SIFT_COL_FORMAT_VERS;
pub(crate) use crate::abi::consts::SIFT_SEG_SCOPE;
pub(crate) use crate::abi::consts_shared::SIFT_SEG_WBUF_OPEN;
pub(crate) use crate::bm25::consts::SIFT_PT_WBUFHEADER;
pub(crate) use crate::bm25::consts::{SIFT_SEG_DIRTY, SIFT_SEG_WBUF_SEALED};
pub(crate) use crate::consts::LOAD_SBS;
pub(crate) use crate::consts::{SIFT_COL_FORMAT_KINDS, SIFT_SEG_VERS, SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF};
pub(crate) use crate::consts::{SIFT_SRC_CAL, SIFT_SRC_MAX_RDIMS, SIFT_SRC_PAD};
pub use sift_f1_store::dml_leaf_abi_types::{CSiftTblAbortScan, CSiftTblKeyState, CSiftTblMaintain, CSiftTblRec};
/// C-ABI `SiftTblSeg` (`src/table/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblSeg {
    pub gen_id: u64,
    pub hdr: u32,
    pub _pad0: u32,
    pub vbase: u64,
    pub vcap: u32,
    pub npages: u32,
    pub page: [u32; SIFT_TBL_MAX_WBUF_PAGES],
}
impl CSiftTblSeg {
    pub const fn holds(&self, vblock: u64) -> bool {
        self.vbase <= vblock && vblock < self.vbase + self.vcap as u64
    }
    pub(crate) const fn header_id(&self) -> PageId {
        PageId::new(SIFT_PT_WBUFHEADER, self.gen_id)
    }
}
pub(crate) const fn wbuf_page_id(generation: u64) -> PageId {
    PageId::new(SIFT_PT_WBUFDATA, generation)
}
impl Default for CSiftTblSeg {
    fn default() -> Self {
        Self { gen_id: 0, hdr: 0, _pad0: 0, vbase: 0, vcap: 0, npages: 0, page: [0; SIFT_TBL_MAX_WBUF_PAGES] }
    }
}
pub use crate::abi::sift_types::CSiftTblScanState;
pub use crate::dml::scan::reader::CSiftTblScanSeg;
/// C-ABI `SiftTblKeyRuns` (`src/table/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblKeyRuns {
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub n: c_int,
    pub cap: c_int,
    pub run: *mut [u64; 2],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblLayout {
    pub schema: *mut c_void,
    pub natts: c_int,
    pub _pad0: u32,
    pub leaf: *mut c_int,
    pub exc: c_int,
    pub _pad1: u32,
    pub shred: *mut c_void,
    pub first: *mut c_int,
}
#[inline]
pub(crate) fn tid_key(tid: CItemPointerData) -> u64 {
    (u64::from(tid.block()) << 16) | u64::from(tid.ip_posid)
}
#[inline]
pub(crate) fn key_tid(key: u64) -> CItemPointerData {
    CItemPointerData::new((key >> 16) as u32, (key & 0xFFFF) as u16)
}
#[inline]
pub(crate) fn t1_xact_wait_try(
    rel: &sift_abi::HostRel,
    xid: u32,
    err: &mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe { crate::table::f2::pg::sift_table_pg_wait_xact(rel.as_ptr(), core::ptr::null_mut(), xid, 0, err) }
}
pub(crate) const SIFT_TBL_VBLOCKS_SB: u32 = SIFT_SB_PAGES;
pub(crate) const LOAD_MAX_UNITS: usize = (LOAD_SBS as usize) * LOAD_MAX_GROUPS;
pub(crate) const LOAD_SB_ROWS: u64 = (SIFT_TBL_VBLOCKS_SB as u64) * (SIFT_TBL_MAX_OFF as u64);
