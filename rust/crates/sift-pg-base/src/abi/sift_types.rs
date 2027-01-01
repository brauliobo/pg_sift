use super::consts::{SIFT_COL_SHAPE_INET, SIFT_COL_SHAPE_RANGE, SIFT_MAINT_MAX_WORKERS};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::NonNull;
use core::sync::atomic::AtomicU64;
use sift_abi::acc::Acc;
use sift_abi::col::{SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLT_VARLENA};
pub use sift_host::sift_abi_types::{CSiftCatalog, CSiftMaintOptions, CTimeStride, SiftChunkRef};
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
        if self.off.is_null() || self.bytes.is_null() {
            return &[];
        }
        unsafe {
            let [start, end] = *self.off.add(code as usize).cast::<[u32; 2]>();
            crate::guard::opt_slice(self.bytes.add(start as usize).cast(), end.saturating_sub(start) as usize)
        }
    }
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
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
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
    path: Option<NonNull<c_char>>,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    name: Option<NonNull<c_char>>,
}
impl SiftColDef {
    #[inline]
    pub const fn has_path(&self) -> bool {
        self.path.is_some()
    }
    #[inline]
    pub const fn has_name(&self) -> bool {
        self.name.is_some()
    }
    /// # Safety
    /// The schema's path storage must remain readable for the borrow.
    pub unsafe fn path(&self) -> Option<&CStr> {
        // SAFETY: a present path is a NUL-terminated string in the schema.
        self.path.map(|p| unsafe { CStr::from_ptr(p.as_ptr()) })
    }
    /// # Safety
    /// The schema's path storage must remain readable for the borrow.
    pub unsafe fn path_bytes(&self) -> &[u8] {
        unsafe { self.path() }.map_or(&[], CStr::to_bytes)
    }
    /// # Safety
    /// The schema's name storage must remain readable for the borrow.
    pub unsafe fn name(&self) -> Option<&CStr> {
        self.name.map(|p| unsafe { CStr::from_ptr(p.as_ptr()) })
    }
    /// # Safety
    /// The schema's name storage must remain readable for the borrow.
    pub unsafe fn name_bytes(&self) -> &[u8] {
        unsafe { self.name() }.map_or(&[], CStr::to_bytes)
    }
    pub fn take_path(&mut self) -> Option<NonNull<c_char>> {
        self.path.take()
    }
    pub fn set_path(&mut self, path: Option<NonNull<c_char>>) {
        self.path = path;
    }
    pub fn set_name(&mut self, name: Option<NonNull<c_char>>) {
        self.name = name;
    }
    pub fn with_path_cstr(mut self, s: &'static CStr) -> Self {
        self.path = NonNull::new(s.as_ptr().cast_mut());
        self
    }
    pub fn with_name_cstr(mut self, s: &'static CStr) -> Self {
        self.name = NonNull::new(s.as_ptr().cast_mut());
        self
    }
    /// `SIFT_COL_SHAPE_*` of the first lane of a range or network column, 0 for every other lane and column.
    #[inline]
    pub const fn shape(&self) -> c_int {
        if self.lane != 0 || self.col_type != SIFT_COLT_VARLENA || (self.flags & SIFT_COLD_SHAPE) == 0 {
            0
        } else if (self.flags & SIFT_COLD_NET) != 0 {
            SIFT_COL_SHAPE_INET
        } else if self.lanes == 3 {
            SIFT_COL_SHAPE_RANGE
        } else {
            0
        }
    }
    /// Whether the column stores if a member is present.
    ///
    /// # Safety
    /// `path` is null or a valid C string.
    #[inline]
    pub unsafe fn is_present(&self) -> bool {
        self.path.is_some_and(|p| {
            // SAFETY: caller upholds `path` is a valid NUL-terminated C string.
            unsafe { CStr::from_ptr(p.as_ptr()) }
                .to_bytes()
                .strip_suffix(b"#present")
                .is_some_and(|member| !member.is_empty())
        })
    }
}
/// C-ABI mirror of `SiftAggKey` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggKey {
    pub expr: *const sift_abi::PgNode,
    pub opno: u32,
    pub collid: u32,
    pub null_safe: bool,
}
impl Default for CSiftAggKey {
    fn default() -> Self {
        Self { expr: core::ptr::null(), opno: 0, collid: 0, null_safe: false }
    }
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
        Self { p: core::ptr::null(), len: 0, isnull: false }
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
        Self { isnull: false, tag: 0, i: 0, f: 0.0, s: core::ptr::null(), slen: 0, xp: core::ptr::null(), xplen: 0 }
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
pub struct SiftParPlanC {
    pub refs: *mut core::ffi::c_void,
    pub ref_bytes: usize,
    pub nrefs: core::ffi::c_int,
    pub staged_dead: *mut u64,
    pub nstaged: u32,
    pub pad_36: [u8; 20],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyDict {
    pub d: SiftGranuleDict,
    pub r#gen: u64,
}

crate::from_zeros!(
    SiftGranuleDict,
    CSiftPartDesc,
    CSiftPartSpec,
    CSiftColDeltaPatch,
    Acc,
    CSiftStrCell,
    CSiftCell,
    CSiftF2Spans,
    SiftParPlanC,
);
