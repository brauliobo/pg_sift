//! Engine ABI types shared by `sift-ffi` and the `sift-pg-*` crates that call it through a host table.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32};

use sift_abi::HostMemCtx;
pub use sift_abi::engine::{CSiftSegEntry, SiftTidBridgePage};
use sift_abi::ffi::{CSiftExtent, CSiftExtent as CExtent, CStringInfoData};
use sift_abi::format::SIFT_OFFMASK_WORDS;

use super::consts::SIFT_PAGEMASK_WORDS;
use super::consts_shared::SIFT_SR_PINS;

/// C-ABI mirror of `SiftCpu` in `src/core/cpu.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCpu {
    pub flags: u32,
    pub detected: c_int,
    pub active: c_int,
}
const _: () = assert!(core::mem::size_of::<CAtomicSiftCpu>() == core::mem::size_of::<CSiftCpu>());

/// Atomic-backed static storage matching `SiftCpu` ABI layout (12 bytes, zero `static mut`).
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicSiftCpu {
    pub flags: AtomicU32,
    pub detected: AtomicI32,
    pub active: AtomicI32,
}

pub const SIFT_ERRCTX_NAME_LEN: usize = 2 * 64 + 2; // 2 * NAMEDATALEN + 2

#[repr(C)]
#[derive(Debug)]
pub struct CErrorContextCallback {
    pub previous: *mut CErrorContextCallback,
    pub callback: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct CErrCtx {
    pub cb: CErrorContextCallback,
    pub relid: u32,
    pub segment: u64,
    pub segmented: bool,
    pub owner: *const c_void,
    pub what: *const c_char,
    pub name: [c_char; SIFT_ERRCTX_NAME_LEN],
}

#[repr(C)]
#[derive(Debug)]
pub struct CExplainLine {
    pub es: *mut c_void,
    pub label: *const c_char,
    pub buf: CStringInfoData,
    pub open: bool,
}

/// Per-superblock page and lossy bitmasks (`src/core/filter.h` `SiftFilterSB`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftFilterSB {
    pub sb: u32,
    pub row: u32,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
    pub lossy: [u64; SIFT_PAGEMASK_WORDS],
}

/// Superblock/offset mask filter (`src/core/filter.h` `SiftFilter`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftFilter {
    pub sb: *mut SiftFilterSB,
    pub nsb: i64,
    pub row: *mut [u64; SIFT_OFFMASK_WORDS],
    pub nrow: i64,
    pub exact_pages: i64,
    pub lossy_pages: i64,
    pub tuples: i64,
    pub mcxt: *mut HostMemCtx,
    pub capsb: i64,
    pub caprow: i64,
}

pub const SIFT_META_SIZE: usize = 704;

/// C-ABI `SiftDirSnapshot` prefix (736 bytes, `src/core/f1/store/store.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDirSnapshot {
    pub meta: [u8; SIFT_META_SIZE],
    pub version: u32,
    pub nsegs: c_int,
    pub partial: bool,
    pub _pad0: [u8; 7],
    pub chain: *mut u32,
    pub nchain: c_int,
    pub _pad1: u32,
}
const _: () = assert!(size_of::<CSiftDirSnapshot>() == 736);
const _: () = assert!(offset_of!(CSiftDirSnapshot, version) == 704);
const _: () = assert!(offset_of!(CSiftDirSnapshot, nsegs) == 708);
const _: () = assert!(offset_of!(CSiftDirSnapshot, chain) == 720);
const _: () = assert!(offset_of!(CSiftDirSnapshot, nchain) == 728);

impl CSiftDirSnapshot {
    /// # Safety
    /// `self` must be allocated with room for `self.nsegs` entries after the header.
    #[inline]
    pub unsafe fn segs_ptr(&self) -> *const CSiftSegEntry {
        // SAFETY: flexible array `segs[]` starts immediately after the 736-byte header.
        unsafe {
            ptr::from_ref(self)
                .cast::<u8>()
                .add(size_of::<Self>())
                .cast()
        }
    }

    /// # Safety
    /// `self` must be allocated with room for `self.nsegs` entries after the header.
    #[inline]
    pub unsafe fn segs_mut_ptr(&mut self) -> *mut CSiftSegEntry {
        // SAFETY: flexible array `segs[]` starts immediately after the 736-byte header.
        unsafe {
            ptr::from_mut(self)
                .cast::<u8>()
                .add(size_of::<Self>())
                .cast()
        }
    }

    /// # Safety
    /// `self` must be allocated with room for `self.nsegs` entries after the header.
    #[inline]
    pub unsafe fn segs_slice(&self) -> &[CSiftSegEntry] {
        let n = self.nsegs.max(0) as usize;
        if n == 0 {
            &[]
        } else {
            // SAFETY: caller guarantees `self` was allocated with room for `self.nsegs` entries.
            unsafe { core::slice::from_raw_parts(self.segs_ptr(), n) }
        }
    }

    #[inline]
    pub fn total_bytes(&self) -> usize {
        size_of::<Self>() + (self.nsegs.max(0) as usize) * size_of::<CSiftSegEntry>()
    }

    #[inline]
    pub fn meta_u32(&self, off: usize) -> u32 {
        u32::from_ne_bytes(self.meta[off..off + 4].try_into().unwrap_or([0; 4]))
    }

    #[inline]
    pub fn meta_u64(&self, off: usize) -> u64 {
        u64::from_ne_bytes(self.meta[off..off + 8].try_into().unwrap_or([0; 8]))
    }
}

/// C-ABI `SiftMaintInputs` matching `core/maint/dir_maint.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMaintInputs {
    pub gens: *mut u64,
    pub release: *mut CSiftExtent,
    pub nrelease: c_int,
    pub _pad: c_int,
    pub bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMemTracker {
    pub name: *const c_char,
    pub root_cx: *mut c_void,
    pub cls: i32,
    pub budget: usize,
    pub soft_limit: usize,
    pub hard_limit: usize,
    pub peak_bytes: usize,
    pub checks: u64,
    pub sample_mask: u32,
    pub sample_cnt: u32,
    pub last_used: usize,
    pub admitted_bytes: usize,
    pub admit_denied: bool,
    pub owns_cx: bool,
    pub parent: *mut CMemTracker,
    pub base: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CMetaPeek {
    pub status: u32,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub magic: u32,
    pub used: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct CParMember {
    pub b: *mut c_void,
    pub pcxt: *mut c_void,
    pub joined: bool,
    pub next: *mut CParMember,
}

/// Snapshot visibility cache key (`src/core/visibility/snapkey.h` `SiftSnapVisKey`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftSnapVisKey {
    pub mvcc: bool,
    pub xmin: u32,
    pub xmax: u32,
    pub xcnt: u32,
    pub nsub: u32,
    pub suboverflowed: bool,
    pub recovery: bool,
    pub xids: *mut u32,
}

/// C-ABI mirror of `SiftSpoolPool` in `src/core/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSpoolPool {
    pub budget: usize,
    pub used: usize,
}

/// C-ABI mirror of `SiftSpoolRef` in `src/core/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSpoolRef {
    pub len: u64,
    pub mem: u64,
    pub first: usize,
}

pub type CSrAheadFn = Option<unsafe extern "C" fn(*mut c_void, *mut u64, *mut u64) -> bool>;

#[repr(C)]
#[derive(Debug)]
pub struct CStreamReader {
    pub index: *mut c_void,
    pub mcxt: *mut c_void,
    pub extents: *const CExtent,
    pub nextents: i32,
    pub gen_id: u64,
    pub buf: i32,
    pub blkno: u32,
    pub locked: bool,
    pub pin: [i32; SIFT_SR_PINS],
    pub pin_blk: [u32; SIFT_SR_PINS],
    pub cur: i32,
    pub npages: u32,
    pub pagestart: *mut u32,
    pub stream: *mut c_void,
    pub ahead: CSrAheadFn,
    pub ahead_arg: *mut c_void,
    pub cold: bool,
    pub slow: i32,
    pub pf_cur: i32,
    pub pf_limit: u32,
    pub pf_page: u32,
    pub pf_end: u32,
    pub pf_buf: i32,
    pub pf_buf_page: u32,
    pub ra: u32,
    pub miss_page: i64,
    pub bas: *mut c_void,
}
const _: () = assert!(core::mem::size_of::<CStreamReader>() == 216);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CMultiRange {
    pub sr: *const CStreamReader,
    pub off: u64,
    pub len: u64,
}

pub const SW_BATCH_PAGES: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CExtentList {
    pub ext: *mut CExtent,
    pub n: i32,
    pub cap: i32,
    pub max: i32,
}

pub type CWriteBytesFn = Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>;

#[repr(C)]
#[derive(Debug)]
pub struct CStreamWriter {
    pub wt: *mut c_void,
    pub gen_id: u64,
    pub pos: u64,
    pub page: *mut u8,
    pub local: *mut u8,
    pub local_blk: [u32; SW_BATCH_PAGES],
    pub nlocal: i32,
    pub used: usize,
    pub blk: u32,
    pub run_next: u32,
    pub run_end: u32,
    pub grow: u32,
    pub blocks: u64,
    pub ext: CExtentList,
    pub spool: *mut c_void,
    pub emit: CWriteBytesFn,
    pub emit_arg: *mut c_void,
}
const _: () = assert!(core::mem::size_of::<CStreamWriter>() == 160);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFreeStats {
    pub pages: i64,
    pub records: i64,
    pub blocks: i64,
    pub reusable: i64,
    pub largest: i64,
}
const _: () = assert!(core::mem::size_of::<CFreeStats>() == 40);

/// Probe verdict (`src/core/tidbridge.h` `SiftTidProbe`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiftTidProbe {
    No = 0,
    Exact = 1,
    Lossy = 2,
}

pub type SiftTidBridgeSB = sift_abi::engine::SiftTidBridgeSB<SIFT_PAGEMASK_WORDS>;
const _: () = assert!(size_of::<SiftTidBridgeSB>() == 24 + 16 * SIFT_PAGEMASK_WORDS);

/// Columnar row locator (`src/core/tidbridge.h` `SiftTidRowLoc`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiftTidRowLoc {
    pub local_g: u32,
    pub part_slot: u16,
    pub row_ord: u16,
}
const _: () = assert!(size_of::<SiftTidRowLoc>() == 8);

/// Pending score / rowloc entry (`src/core/tidbridge.h` `SiftTidBridgePending`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftTidBridgePending {
    pub key: u64,
    pub loc: SiftTidRowLoc,
    pub score: f32,
    pub seq: u32,
    pub has: u32,
    pub pad: u32,
}

/// Build-time open-addressing u32 -> u32 map (`src/core/tidbridge.h` `SiftTidBridgeMap`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftTidBridgeMap {
    pub key: *mut u32,
    pub val: *mut u32,
    pub mask: u32,
    pub n: u32,
}

/// TID bridge state (`src/core/tidbridge.h` `SiftTidBridge`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftTidBridge {
    pub mcxt: *mut HostMemCtx,
    pub flags: u32,
    pub mem_budget: usize,
    pub finalized: bool,

    pub sbs: *mut SiftTidBridgeSB,
    pub nsbs: u32,
    pub sb_cap: u32,

    pub pages: *mut SiftTidBridgePage,
    pub npages: u32,
    pub page_cap: u32,

    pub array_pool: *mut u16,
    pub array_len: u32,
    pub array_cap: u32,

    pub bm_pool: *mut [u64; SIFT_OFFMASK_WORDS],
    pub bm_len: u32,
    pub bm_cap: u32,

    pub scores: *mut f32,
    pub rowlocs: *mut SiftTidRowLoc,

    pub ntids: u64,
    pub min_tid: u64,
    pub max_tid: u64,
    pub blk_bloom_union: u64,

    pub pblk: *mut u32,
    pub pending: *mut SiftTidBridgePending,
    pub npending: u64,
    pub pending_cap: u64,
    pub sb_map: SiftTidBridgeMap,
    pub page_map: SiftTidBridgeMap,
    pub hot_sb: u32,
    pub hot_page: u32,
    pub hot_blk: u32,
}

pub const SIFT_TBR_COMPACT: u32 = 1 << 6;

pub type SiftVisNextFn = unsafe extern "C" fn(*mut c_void) -> u32;

/// Exact C-ABI mirror of `SiftVis` in `src/core/visibility/visibility.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftVis {
    pub heap: *mut c_void,
    pub snapshot: *mut c_void,
    pub use_vm: bool,
    pub index: *mut c_void,
    pub dir_version: u32,
    pub dir_moved: bool,
    pub dirbuf: i32,
    pub vmbuf: i32,
    pub vm_nblocks: u32,
    pub heap_nblocks: u32,
    pub fetch: *mut c_void,
    pub mcxt: *mut c_void,
    pub pagevis: *mut c_void,
    pub stream_offered: u64,
    pub stream_consumed: u64,
    pub stream_buffer_seq: u64,
    pub stream_buffer: i32,
    pub stream_eof: bool,
    pub stream: *mut c_void,
    pub next: Option<SiftVisNextFn>,
    pub whole: bool,
    pub next_arg: *mut c_void,
    pub heap_checks: i64,
    pub heap_pages: i64,
}

pub const UNIQUE_CHECK_NO: c_int = 0;

pub const UNIQUE_CHECK_YES: c_int = 1;

pub const UNIQUE_CHECK_EXISTING: c_int = 3;

pub const SIFT_SB_SHIFT: u32 = if cfg!(feature = "sb-shift-3") { 3 } else { 8 };
pub const SIFT_BLK_SHIFT: u32 = if SIFT_SB_SHIFT < 4 { SIFT_SB_SHIFT } else { 4 };
pub const SUPERBLOCK_PAGES: usize = 1 << SIFT_SB_SHIFT;
pub const BLOCK_PAGES: usize = 1 << SIFT_BLK_SHIFT;

pub const SIFT_WK_BM25_READ_PROMOTE: u32 = 1;

pub const PG_ELEVEL_DEBUG1: i64 = 14;

/// C-ABI `SiftLive` (40 bytes, `src/core/f1/live/live.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLiveBridge {
    pub index: *mut c_void,
    pub generation: u64,
    pub first: u32,
    pub npages: u32,
    pub nsb: u32,
    pub _pad: u32,
    pub nbits: u64,
}
const _: () = assert!(size_of::<CSiftLiveBridge>() == 40);

/// C-ABI mirror of `SiftLive2HeaderData` in `src/core/f1/page.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLive2HeaderDataC {
    pub nsb: u32,
    pub ndead: u32,
    pub dead_dl: u64,
    pub nslots: u32,
    pub tbl_ndead: u32,
    pub reg_off: u64,
    pub rows_off: u64,
    pub tbl_off: u64,
}

/// C-ABI mirror of `SiftLive2BoundsHdr` in `src/core/f1/page.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLive2BoundsHdrC {
    pub magic: u32,
    pub cap: u32,
    pub nentries: u32,
    pub ndead: u32,
    pub checksum: u32,
    pub pad: u32,
}

/// Planner values as the aggregate planner's datum words carry them.
pub mod plan {
    pub const CMD_SELECT: u64 = 1;
    pub const IS_NULL: u64 = 0;
    pub const JOIN_INNER: u64 = 0;
    pub const LIMIT_OPTION_COUNT: u64 = 0;
    pub const RELOPT_JOINREL: u64 = 1;
    pub const RELOPT_OTHER_MEMBER_REL: u64 = 2;
    pub const AGG_REFUSE_NO_SOURCE: u32 = 2;
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSrRange {
    pub off: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CCheck {
    pub relid: u32,
    pub rows: *mut c_void,
    pub desc: *mut c_void,
    pub max_problems: i32,
    pub nproblems: i32,
    pub cx: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSortRun {
    pub file: *mut c_void,
    pub n: u64,
    pub fence: *mut u64,
    pub nblocks: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSortRunSet {
    pub cxt: *mut c_void,
    pub resowner: *mut c_void,
    pub recsz: u32,
    pub runs: *mut CSortRun,
    pub nruns: u32,
    pub capruns: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSortRunCur {
    pub run: *const CSortRun,
    pub recsz: u32,
    pub pos: u64,
    pub blkno: i64,
    pub blk: *mut u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSegEntry {
    pub gen_id: u64,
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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CApiSpace {
    pub relation_blocks: i64,
    pub high_water: i64,
    pub used_blocks: i64,
    pub free_blocks: i64,
    pub reusable_blocks: i64,
    pub tail_blocks: i64,
    pub pending_blocks: i64,
    pub struct_pending_blocks: i64,
    pub free_extents: i64,
    pub largest_free_extent: i64,
    pub has_largest: bool,
    pub parts: i32,
    pub rows: i64,
    pub dead_rows: i64,
    pub bytes: i64,
    pub has_buffered: bool,
    pub buffered_rows: i64,
    pub busy_known: bool,
    pub busy: bool,
    pub last_shrink: i64,
    pub shrink_blocked_by: *const c_char,
    pub has_vblocks: bool,
    pub vblocks_left: i64,
    pub has_dir_summary: bool,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub granules: i64,
    pub maint_failures: u32,
    pub last_maint_at: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyMap {
    pub store: u32,
    pub typid: u32,
    pub collation: u32,
    pub write: bool,
    pub _pad0: [u8; 3],
    pub pending: *mut CSiftCDictHead,
    pub extra: *mut CSiftCDictHead,
    pub extra_cx: *mut c_void,
    pub held: *mut c_void,
    pub holds: c_int,
    pub _pad1: c_int,
    pub cx: *mut c_void,
    pub pol: [u64; 16], // >= sizeof(SiftCcPolicy)
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCDictHead {
    pub mcxt: *mut c_void,
    pub n: u32,
    pub cap: u32,
}

impl Default for CApiSpace {
    fn default() -> Self {
        // SAFETY: all fields are plain integers, bools, or raw pointers; zero is valid.
        unsafe { core::mem::zeroed() }
    }
}
