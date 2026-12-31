//! Shared `#[repr(C)]` ABI types lifted from upper `sift-pg-*` crates so they compile in parallel.
use crate::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SR_PINS};
use crate::abi::sift_types::SiftGranuleDict;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CSiftExtent;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostMemCtx, HostRel};

/// C-ABI mirror of `SiftSegEntry` in `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSegEntry {
    pub seg_gen: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}
impl From<SiftSegEntry> for sift_abi::engine::CSiftSegEntry {
    fn from(e: SiftSegEntry) -> Self {
        let SiftSegEntry { seg_gen: generation, kind, format, flags, header_blk, sb_lo, sb_hi, reserved, pad, .. } = e;
        let SiftSegEntry { ndocs, sum_dl, bytes, .. } = e;
        Self { generation, kind, format, flags, header_blk, sb_lo, sb_hi, reserved, pad, ndocs, sum_dl, bytes }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidBridgeSB {
    pub sb: u32,
    pub first_page_idx: u32,
    pub page_mask: [u64; SIFT_PAGEMASK_WORDS],
    pub lossy_mask: [u64; SIFT_PAGEMASK_WORDS],
    pub sb_blk_bloom: u64,
    pub active_pages: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidBridgeMap {
    pub key: *mut u32,
    pub val: *mut u32,
    pub mask: u32,
    pub n: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidBridge {
    pub mcxt: *mut HostMemCtx,
    pub flags: u32,
    pub mem_budget: usize,
    pub finalized: bool,
    pub sbs: *mut CSiftTidBridgeSB,
    pub nsbs: u32,
    pub sb_cap: u32,
    pub pages: *mut c_void,
    pub npages: u32,
    pub page_cap: u32,
    pub array_pool: *mut u16,
    pub array_len: u32,
    pub array_cap: u32,
    pub bm_pool: *mut [u64; SIFT_OFFMASK_WORDS],
    pub bm_len: u32,
    pub bm_cap: u32,
    pub scores: *mut f32,
    pub rowlocs: *mut c_void,
    pub ntids: u64,
    pub min_tid: u64,
    pub max_tid: u64,
    pub blk_bloom_union: u64,
    pub pblk: *mut u32,
    pub pending: *mut c_void,
    pub npending: u64,
    pub pending_cap: u64,
    pub sb_map: CSiftTidBridgeMap,
    pub page_map: CSiftTidBridgeMap,
    pub hot_sb: u32,
    pub hot_page: u32,
    pub hot_blk: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPageMatch {
    pub blk: u32,
    pub offmask: [u64; SIFT_OFFMASK_WORDS],
    pub sure: [u64; SIFT_OFFMASK_WORDS],
    pub attr_sure: [u64; SIFT_OFFMASK_WORDS],
    pub recheck: bool,
}
crate::from_zeros!(CSiftPageMatch);

#[cfg(feature = "host-embed")]
pub type CBuffer = *mut c_void;
#[cfg(not(feature = "host-embed"))]
pub type CBuffer = c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamReader {
    pub index: *mut HostRel,
    pub mcxt: *mut HostMemCtx,
    pub extents: *const CSiftExtent,
    pub nextents: c_int,
    pub seg_gen: u64,
    pub buf: CBuffer,
    pub blkno: u32,
    pub locked: bool,
    pub pin: [CBuffer; SIFT_SR_PINS],
    pub pin_blk: [u32; SIFT_SR_PINS],
    pub cur: c_int,
    pub npages: u32,
    pub pagestart: *mut u32,
    pub stream: *mut c_void,
    pub ahead: *mut c_void,
    pub ahead_arg: *mut c_void,
    pub cold: bool,
    pub slow: c_int,
    pub pf_cur: c_int,
    pub pf_limit: u32,
    pub pf_page: u32,
    pub pf_end: u32,
    pub pf_buf: CBuffer,
    pub pf_buf_page: u32,
    pub ra: u32,
    pub miss_page: i64,
    pub bas: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DListHead {
    pub head: DListNode,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DListNode {
    pub prev: *mut DListNode,
    pub next: *mut DListNode,
}

/// Keyed LRU backend cache (`src/core/runtime.h` `SiftCacheLru`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCacheLru {
    pub name: *const c_char,
    pub htab_name: *const c_char,
    pub keysize: usize,
    pub entrysize: usize,
    pub node_off: usize,
    pub drop_fn: Option<unsafe extern "C" fn(*mut c_void)>,
    pub hold_in_xact: bool,
    pub kind: *const c_void,
    pub cx: *mut HostMemCtx,
    pub htab: *mut c_void,
    pub lru: DListHead,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftCacheLruNode {
    pub lru: DListNode,
    pub used: u64,
}

pub type CXactCb = Option<unsafe extern "C" fn(i32, *mut c_void)>;
pub type PgOnExitCb = unsafe extern "C" fn(c_int, usize);
pub type MutateFn = Option<unsafe extern "C" fn(*mut c_void, bool, *mut c_void)>;

/// C-ABI mirror of `SiftCacheKind` (`src/core/cachebudget.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCacheKind {
    pub name: *const c_char,
    pub oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    pub counts: *mut c_void,
    pub bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    pub ctx: *mut c_void,
}

/// `Sync` wrapper around `CCacheKind` for static PG cache registrations.
#[derive(Debug)]
pub struct SyncCacheKind(pub CCacheKind);
// SAFETY: `CCacheKind` contains only static C strings and function pointers.
unsafe impl Sync for SyncCacheKind {}
// SAFETY: the same static contents may move between threads.
unsafe impl Send for SyncCacheKind {}

/// Boolean summary flags stored on [`CSiftColSchema`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColSchemaFlags {
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
}

/// C-ABI mirror of `SiftColSchema` (`include/col/col.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSchema<Col> {
    ncols: c_int,
    ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    _pad0: [u8; 2],
    cols: *mut Col,
    child_off: *mut i16,
    children: *mut i16,
    pub hash: u32,
    _pad1: u32,
}

impl<Col> CSiftColSchema<Col> {
    /// Empty schema with zero columns and null backing pointers.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            ncols: 0,
            ngroups: 0,
            contain: false,
            wide: false,
            kinds: false,
            connected: false,
            coded: false,
            scoped: false,
            _pad0: [0; 2],
            cols: core::ptr::null_mut(),
            child_off: core::ptr::null_mut(),
            children: core::ptr::null_mut(),
            hash: 0,
            _pad1: 0,
        }
    }

    /// Constructs a `CSiftColSchema` from its C-ABI parts.
    ///
    /// # Safety
    /// - `cols` must be null (only if `ncols <= 0`) or point to `ncols.max(0)` initialized `Col`
    ///   entries that stay valid for as long as any reference to this schema lives.
    /// - `child_off` must be null or point to `ncols.max(0) + 1` initialized `i16` offsets in
    ///   non-decreasing order, and `children` must be null (only if `child_off` is null or its
    ///   final entry is `<= 0`) or point to at least `child_off[ncols]` initialized `i16` column
    ///   indices for the same lifetime.
    #[inline]
    pub const unsafe fn from_parts(
        ncols: c_int,
        ngroups: c_int,
        flags: ColSchemaFlags,
        cols: *mut Col,
        child_off: *mut i16,
        children: *mut i16,
        hash: u32,
    ) -> Self {
        Self {
            ncols,
            ngroups,
            contain: flags.contain,
            wide: flags.wide,
            kinds: flags.kinds,
            connected: flags.connected,
            coded: flags.coded,
            scoped: flags.scoped,
            _pad0: [0; 2],
            cols,
            child_off,
            children,
            hash,
            _pad1: 0,
        }
    }

    #[inline]
    pub const fn ncols(&self) -> usize {
        if self.ncols > 0 { self.ncols as usize } else { 0 }
    }

    #[inline]
    pub const fn ncols_raw(&self) -> c_int {
        self.ncols
    }

    #[inline]
    pub const fn ngroups(&self) -> usize {
        if self.ngroups > 0 { self.ngroups as usize } else { 0 }
    }

    #[inline]
    pub const fn ngroups_raw(&self) -> c_int {
        self.ngroups
    }

    #[inline]
    pub const fn cols_ptr(&self) -> *const Col {
        self.cols
    }

    #[inline]
    pub fn cols(&self) -> &[Col] {
        // SAFETY: `from_parts` guarantees `cols` is null or valid for `ncols()` entries.
        unsafe { crate::guard::opt_slice(self.cols, self.ncols()) }
    }

    #[inline]
    pub fn col(&self, idx: usize) -> Option<&Col> {
        self.cols().get(idx)
    }

    #[inline]
    pub fn child_off(&self) -> &[i16] {
        if self.child_off.is_null() {
            &[]
        } else {
            // SAFETY: `from_parts` guarantees `child_off` has `ncols() + 1` entries when non-null.
            unsafe { crate::guard::opt_slice(self.child_off, self.ncols().saturating_add(1)) }
        }
    }

    #[inline]
    pub fn children(&self) -> &[i16] {
        let n = self.child_off().last().copied().unwrap_or(0).max(0) as usize;
        // SAFETY: `from_parts` guarantees `children` has `child_off[ncols]` entries.
        unsafe { crate::guard::opt_slice(self.children, n) }
    }

    #[inline]
    pub fn group_children(&self, group: usize) -> &[i16] {
        let off = self.child_off();
        let (Some(&lo), Some(&hi)) = (off.get(group), off.get(group + 1)) else {
            return &[];
        };
        let (s, e) = (lo.max(0) as usize, hi.max(0) as usize);
        if e <= s { &[] } else { self.children().get(s..e).unwrap_or(&[]) }
    }
}

const _: () = assert!(core::mem::size_of::<CSiftColSchema<crate::abi::sift_types::SiftColDef>>() == 48);

/// C-ABI mirror of `ColView` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColView {
    pub kind: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub keyp: *const bool,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub dict: *const SiftGranuleDict,
}

pub use sift_f2_wire::tags::SiftPartHeaderData as CPartHeaderData;

/// C-ABI mirror of `SiftPart` (`src/col/f2/meta.h`, 264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPart {
    pub hdr: CPartHeaderData,
    pub _mid0: [u8; 16],
    pub extents: *mut c_void,
    pub _mid1: [u8; 8],
    pub header_blk: u32,
    pub _pad0: u32,
    pub extlist_pages: *mut u32,
    pub nextlist_pages: c_int,
    pub _mid2: [u8; 16],
    pub is_packed: bool,
    pub _pad1: [u8; 3],
    pub remote: *mut c_void,
    pub _tail: [u8; 80],
}

const _: () = assert!(core::mem::size_of::<CPart>() == 264);
const _: () = assert!(core::mem::offset_of!(CPart, extents) == 120);
const _: () = assert!(core::mem::offset_of!(CPart, header_blk) == 136);
const _: () = assert!(core::mem::offset_of!(CPart, extlist_pages) == 144);
const _: () = assert!(core::mem::offset_of!(CPart, nextlist_pages) == 152);
const _: () = assert!(core::mem::offset_of!(CPart, is_packed) == 172);
const _: () = assert!(core::mem::offset_of!(CPart, remote) == 176);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub _pad: [u8; 3],
    pub value: i64,
}

const _: () = assert!(core::mem::size_of::<CSiftF2Bound>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftIndexStats {
    pub segments: i64,
    pub buffered_rows: i64,
    pub rows: i64,
    pub dead_rows: i64,
}

crate::from_zeros!(CColView);

crate::from_zeros!(SiftSegEntry);
