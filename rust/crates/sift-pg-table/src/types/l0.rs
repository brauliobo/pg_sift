use core::ffi::{c_char, c_int, c_void};
/// C-ABI mirror of `SiftChainStamp` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CChainStamp {
    pub lsn: u64,
    pub count: u64,
    pub pages: u32,
    pub _pad: u32,
    pub max_xid: u64,
}
sift_pg_base::from_zeros!(CChainStamp);
impl CChainStamp {
    /// Adds a page of a slab; its directory has no rows.
    pub const fn add_page(&mut self, lsn: u64, rows: u16, max_xid: u64) {
        self.lsn = self.lsn.wrapping_add(lsn);
        self.pages = self.pages.saturating_add(1);
        self.count = self.count.saturating_add(rows as u64);
        if max_xid > self.max_xid {
            self.max_xid = max_xid;
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CChainStamp>() == 32);
pub use sift_pg_col::host::types::CDv;
const _: () = assert!(core::mem::size_of::<crate::types::CDv>() == 48);
pub use sift_pg_col::host::types::CDvGran;
const _: () = assert!(core::mem::size_of::<crate::types::CDvGran>() == 40);
pub use sift_f2_manifest::wire::SiftL0Bounds as CL0Bounds;
/// C-ABI mirror of `SiftStageBy` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageBy {
    pub xid: u32,
    pub cid: u32,
    pub sub: u32,
    pub provisional: bool,
    pub unchanged: bool,
    pub _pad: [u8; 2],
    pub row_bounds: *const crate::types::CL0Bounds,
}
sift_pg_base::from_zeros!(CStageBy);
impl Default for crate::types::CStageBy {
    fn default() -> Self {
        Self {
            xid: 0,
            cid: 0,
            sub: 0,
            provisional: false,
            unchanged: false,
            _pad: [0; 2],
            row_bounds: core::ptr::null(),
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CStageBy>() == 24);
/// C-ABI mirror of `SiftStageDel` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageDel {
    pub _head: [u8; 40],
    pub tid: u64,
    pub succ_tid: u64,
    pub xmax: u32,
    pub cmax: u32,
    pub subxid: u32,
    pub _pad0: u8,
    pub is_update: bool,
    pub _pad1: [u8; 2],
}
sift_pg_base::from_zeros!(CStageDel);
const _: () = assert!(core::mem::size_of::<crate::types::CStageDel>() == 72);
/// Tells the table what becomes of the rows that it staged: the relation, the stage, the event and its two numbers.
pub type StageEventFn = unsafe extern "C" fn(*mut sift_abi::HostRel, *mut CTxnStage, c_int, u32, u32);
/// Whether what the table staged has a row with an address in a range.
pub type StageHoldsFn = unsafe extern "C" fn(*const crate::types::CSiftColDeltaStage, u64, u64) -> bool;
/// The partition a key was last found in.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestRoute {
    pub entry: sift_f2_manifest::wire::SiftPartitionEntry,
    pub version: u64,
}
impl CSiftManifestRoute {
    pub fn forget(&mut self) {
        self.entry.part_id = 0;
    }
}
/// What a transaction holds back of a relation; `SiftTxnStage` in C.
#[repr(C)]
#[derive(Debug)]
pub struct CTxnStage {
    pub cx: *mut sift_abi::HostMemCtx,
    pub relid: u32,
    pub locator: sift_abi::ffi::CRelFileLocator,
    pub spec: sift_pg_base::abi::CSiftPartSpec,
    pub routing: CSiftManifestRoute,
    pub updates: *mut c_void,
    /// The `StagedRows`, which live in `cx`.
    pub rows: *mut c_void,
    pub dels: *mut CStageDel,
    pub ndels: c_int,
    pub capdels: c_int,
    pub del_htab: *mut u32,
    pub del_htab_cap: u32,
    pub dels_disordered: bool,
    pub cd_cache: *mut c_void,
    pub host_stage: *mut u8,
    pub host_event: Option<StageEventFn>,
    pub host_holds_in: Option<StageHoldsFn>,
    pub bulk_rows: u32,
    pub bulk_budget: u64,
    pub host_pending: u32,
    pub host_mem: u64,
    pub row_source: c_int,
    pub sub_max: u32,
}
const _: () = {
    assert!(core::mem::size_of::<CTxnStage>() == 520);
    assert!(core::mem::offset_of!(CTxnStage, spec) == 24);
    assert!(core::mem::offset_of!(CTxnStage, routing) == 200);
    assert!(core::mem::offset_of!(CTxnStage, rows) == 408);
    assert!(core::mem::offset_of!(CTxnStage, host_stage) == 456);
};
/// C-ABI mirror of `SiftXlog` from `src/core/span.h` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftXlog {
    pub index: *mut sift_abi::HostRel,
    pub state: *mut c_void,
    pub n: c_int,
    pub buf: [c_int; 4],
    pub page: [*mut c_char; 4],
    pub full: [bool; 4],
}
impl Default for crate::types::CSiftXlog {
    fn default() -> Self {
        Self {
            index: core::ptr::null_mut(),
            state: core::ptr::null_mut(),
            n: 0,
            buf: [sift_abi::pg::INVALID_BUFFER; 4],
            page: [core::ptr::null_mut(); 4],
            full: [false; 4],
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftXlog>() == 80);
pub use sift_pg_col::host::types::SiftColPred;
