use super::consts::SIFT_MAINT_MAX_WORKERS;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::AtomicU64;
/// C-ABI mirror of `SiftGranuleDict` (`src/core/scan_types.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGranuleDict {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub part: bool,
    pub gcx_gen: u64,
}
impl SiftGranuleDict {
    /// # Safety
    /// The code must index two adjacent offsets into the live dictionary bytes.
    #[inline]
    pub unsafe fn value(&self, code: u32) -> &[u8] {
        unsafe {
            let [start, end] = *self.off.add(code as usize).cast::<[u32; 2]>();
            core::slice::from_raw_parts(
                self.bytes.add(start as usize).cast(),
                (end - start) as usize,
            )
        }
    }
}
/// C-ABI mirror of `SiftKeyDict` (`src/agg/gen/gen.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyDict {
    pub d: SiftGranuleDict,
    pub r#gen: u64,
}
/// C-ABI mirror of `SiftChunkRef` (`src/col/granule/granule.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}
/// C-ABI mirror of `SiftPlanPartList` (`src/col/f2/meta.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPlanPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub nparts: c_int,
    pub parts: *mut CSiftPartDesc,
}
/// Full C-ABI mirror of `SiftPartDesc` (`src/core/f2/meta.h`, 312 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDesc {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub dv_time_min: i64,
    pub dv_time_max: i64,
    pub variant_exact_mask: u64,
    pub member_min: i64,
    pub member_max: i64,
    pub member_bloom: [u64; 4],
}
/// Full C-ABI mirror of `SiftPartSpec` (`src/col/f2/preagg/v2.h`, 176 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartSpec {
    pub ncols: c_int,
    pub _pad0: u32,
    pub kinds: *const i32,
    pub nsort: c_int,
    pub _pad1: u32,
    pub sort_cols: *const u16,
    pub sort_flags: [u8; 8],
    pub sort_without_tid: bool,
    pub preagg: bool,
    pub _pad2: [u8; 6],
    pub preagg_decl: *const c_void,
    pub hints: *const u8,
    pub scales: *const u8,
    pub key_leaf: *const bool,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; 2],
    pub compress_alg: c_int,
    pub parent: *const i16,
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub _pad3: u32,
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub _pad4: u32,
    pub r#gen: u64,
}
/// C-ABI mirror of `SiftColDeltaPatch` (`src/core/f2/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaPatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val_bits: u64,
}
/// C-ABI mirror of `SiftCatalog` (`src/core/runtime.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCatalog {
    pub am: u32,
    pub col_am: u32,
    pub proj_am: u32,
    pub preagg_am: u32,
    pub scope_am: u32,
    pub tbl_am: u32,
    pub match_op: u32,
    pub match_func: u32,
    pub match_idx_func: u32,
    pub score_func: u32,
    pub max_score_func: u32,
    pub json_build_object_func: u32,
}
/// C-ABI mirror of `SiftMaintOptions` (`src/core/maint/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMaintOptions {
    pub vl_len: i32,
    pub enabled: bool,
    pub delay: c_int,
    pub wal_rate: c_int,
}
/// C-ABI mirror of `SiftColDef` (`src/col/api/leaf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub name: *const c_char,
}
/// C-ABI mirror of `SiftAggKey` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggKey {
    pub expr: *const c_void,
    pub opno: u32,
    pub collid: u32,
    pub null_safe: bool,
}
impl Default for CSiftAggKey {
    fn default() -> Self {
        Self {
            expr: core::ptr::null(),
            opno: 0,
            collid: 0,
            null_safe: false,
        }
    }
}
/// C-ABI mirror of `SiftColVerSum` (`src/col/f1/portable.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColVerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}
/// C-ABI mirror of `SiftTblScanState` (`src/table/f1/ffi.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblScanState {
    pub st: *mut c_void,
    pub wbuf: *mut c_void,
    pub nwbuf: c_int,
    pub _pad: u32,
    pub vers: *mut c_void,
    pub snapshot: *mut sift_abi::HostSnap,
}
/// C-ABI mirror of `SiftAggAcc` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CAggAcc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}
/// C-ABI mirror of PostgreSQL `dlist_node` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDlistNode {
    pub prev: *mut CDlistNode,
    pub next: *mut CDlistNode,
}
/// C-ABI mirror of `SiftTimeStride` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTimeStride {
    pub time_min: i64,
    pub time_max: i64,
}
/// C-ABI mirror of `SiftStrCell` (`src/core/scan_types.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrCell {
    pub p: *const c_char,
    pub len: u32,
    pub isnull: bool,
}
impl Default for CSiftStrCell {
    fn default() -> Self {
        Self {
            p: core::ptr::null(),
            len: 0,
            isnull: false,
        }
    }
}
/// C-ABI mirror of `SiftCell` (`src/core/scan_types.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCell {
    pub isnull: bool,
    pub tag: u8,
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
    pub xp: *const c_char,
    pub xplen: u32,
}
impl Default for CSiftCell {
    fn default() -> Self {
        Self {
            isnull: false,
            tag: 0,
            i: 0,
            f: 0.0,
            s: core::ptr::null(),
            slen: 0,
            xp: core::ptr::null(),
            xplen: 0,
        }
    }
}
/// C-ABI mirror of `SiftF2Spans` (136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Spans {
    pub items: *mut [u32; 2],
    pub local: [[u32; 2]; 16],
}
#[repr(C)]
#[derive(Debug)]
pub struct CWorkerSlotsLocal {
    pub claim: [AtomicU64; SIFT_MAINT_MAX_WORKERS],
}
/// Shared admission-budget atomic ledger (`src/core/pg.h`).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CAdmitLedger {
    pub committed: AtomicU64,
    pub admit_spills: AtomicU64,
    pub admit_denials: AtomicU64,
}
/// (and layout-identical to `SiftPbLeafArgs`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftApArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 8],
    pub i: [i64; 4],
    pub d: [f64; 6],
}
impl SiftApArgs {
    crate::frame_pointers!();
    #[inline]
    pub fn with_u(mut self, v: &[u64]) -> Self {
        self.u[..v.len()].copy_from_slice(v);
        self
    }
    #[inline]
    pub fn with_i(mut self, v: &[i64]) -> Self {
        self.i[..v.len()].copy_from_slice(v);
        self
    }
    #[inline]
    pub fn with_d(mut self, v: &[f64]) -> Self {
        self.d[..v.len()].copy_from_slice(v);
        self
    }
}
impl Default for SiftApArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [core::ptr::null_mut(); 8],
            u: [0; 8],
            i: [0; 4],
            d: [0.0; 6],
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftParPlanC {
    pub refs: *mut core::ffi::c_void,
    pub ref_bytes: usize,
    pub nrefs: core::ffi::c_int,
    pub staged_dead: *mut u64,
    pub nstaged: u32,
    pub pad_36: [u8; 20],
}
const _: () = {
    assert!(core::mem::size_of::<SiftGranuleDict>() == 40);
    assert!(core::mem::size_of::<SiftKeyDict>() == 48);
    assert!(core::mem::size_of::<SiftChunkRef>() == 16);
    assert!(core::mem::size_of::<SiftPlanPartList>() == 32);
    assert!(core::mem::size_of::<CSiftColDeltaPatch>() == 16);
    assert!(core::mem::size_of::<CSiftCatalog>() == 48);
    assert!(core::mem::size_of::<CSiftColVerSum>() == 16);
    assert!(core::mem::size_of::<CSiftTblScanState>() == 40);
    assert!(core::mem::size_of::<CAggAcc>() == 32);
    assert!(core::mem::size_of::<CDlistNode>() == 16);
    assert!(core::mem::size_of::<CTimeStride>() == 16);
    assert!(core::mem::size_of::<CSiftStrCell>() == 16);
    assert!(core::mem::size_of::<CSiftCell>() == 56);
    assert!(core::mem::size_of::<CSiftF2Spans>() == 136);
    assert!(core::mem::size_of::<CSiftPartDesc>() == 312);
    assert!(core::mem::size_of::<CSiftPartSpec>() == 176);
};
