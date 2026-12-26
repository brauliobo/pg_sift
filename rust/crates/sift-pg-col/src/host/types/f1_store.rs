#[cfg(feature = "host-pg")]
use super::agg::SiftSegEntry;
#[cfg(feature = "host-pg")]
use super::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, SIFT_CGORD_CAP, SIFT_COL_CUT_MAX,
    SIFT_COL_DICT_MAX_ENTRY, SIFT_CONN_MAX_CONNECTIONS, SetsLeafC, SiftCDictC, SiftCDictLookC,
    SiftCGOrdHdrC, SiftCGOrdSeekC, SiftCHistDimC, SiftCPackParC, SiftCStrPosC, SiftColPredC,
    SiftColSBRefC, SiftColSchema, SiftSegHeaderDataC, VersUnitC, ZoneArraysC,
};
#[cfg(all(feature = "host-pg", feature = "testing"))]
use super::{SiftColDictC, SiftColValueC, SiftSegEntryC};
#[cfg(feature = "host-pg")]
use crate::abi::consts::{SIFT_LANES, SIFT_SCOPE_MAX};
#[cfg(all(feature = "host-pg", feature = "testing"))]
use crate::abi::sift_types::SiftColDef;
#[cfg(feature = "host-pg")]
use crate::common::SIFT_SCOPE_JOURNALS;
#[cfg(feature = "host-pg")]
use crate::scope::journal::SiftConnStampC;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(all(feature = "host-pg", feature = "testing"))]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_keystore::VRunHead;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::abi::engine::CSiftSegEntry;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CKeystoreNeed {
    pub heap: *mut c_void,
    pub relid: u32,
    pub attno: i16,
    pub _pad: i16,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDictInfo {
    pub mcxt: *mut HostMemCtx,
    pub n: u32,
    pub stored_order: bool,
    pub nbytes: usize,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDirSnapView {
    pub snap: *mut c_void,
    pub segs: *const CSiftSegEntry,
    pub nsegs: i32,
    pub version: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColCounters` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColCountersFullC {
    pub segments: u64,
    pub wbuf_rows: u64,
    pub dirty_rows: u64,
    pub units: u64,
    pub units_pruned: u64,
    pub units_set: u64,
    pub rows_scanned: u64,
    pub point_units: u64,
    pub point_rows: u64,
    pub run_windows: u64,
    pub rows_vetted: u64,
    pub rows_log: u64,
    pub heap_pages: u64,
    pub bytes_decoded: u64,
    pub tests_made: u64,
    pub simd: c_int,
    pub pad_124: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColGroupPred` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColGroupPredC {
    pub group: c_int,
    pub npreds: c_int,
    pub preds: *const SiftColPredC,
    pub negate: bool,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Debug)]
pub struct SiftCLensC {
    pub nelems: u32,
    pub counts: *const u16,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `BisectSlot` (36 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BisectSlotC {
    pub pos1: u32,
    pub code: u32,
    pub len: u16,
    pub hits: u8,
    pub str_buf: [c_char; BISECT_STR],
    pub _pad: u8,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCBisect` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectC {
    pub spent: u64,
    pub have_head: bool,
    pub _pad0: [u8; 7],
    pub head: DictLookHeadC,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCBisectSlots` header (4 bytes; flexible `slot[]` follows).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectSlotsC {
    pub mask: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColSegment` (712 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColSegmentC {
    pub dv: *mut c_void,
    pub index: *mut c_void,
    pub entry: SiftSegEntry,
    pub hdr: *mut SiftSegHeaderDataC,
    pub sr: SiftStreamReaderC,
    pub mcxt: *mut HostMemCtx,
    pub schema: *const SiftColSchema,
    pub nsb: u32,
    pub _pad0: u32,
    pub sbdir: *const SiftColSBRefC,
    pub priv_ptr: *mut SegPrivC,
    pub nconn: c_int,
    pub _pad1: u32,
    pub conn: [SiftConnStampC; SIFT_CONN_MAX_CONNECTIONS],
    pub nscope: c_int,
    pub _pad2: u32,
    pub scope: [[SiftConnStampC; SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
    pub scope_journals: [c_int; SIFT_SCOPE_MAX],
    pub ncut: c_int,
    pub cut: [c_int; SIFT_COL_CUT_MAX],
    pub _tail_pad: u32,
}

#[cfg(all(feature = "host-pg", feature = "testing"))]
/// C-ABI result counters matching `BlobDamage` in `set_damage.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBlobDamage {
    pub blobs: i64,
    pub kinds: [i64; 2],
    pub intact: i64,
    pub matching: i64,
    pub cut: i64,
    pub cut_accepted: i64,
    pub named: i64,
    pub named_accepted: i64,
    pub damaged: i64,
    pub accepted: i64,
    pub missed: i64,
}

#[cfg(all(feature = "host-pg", feature = "testing"))]
/// C-ABI mirror of `SiftTestDamage` in `src/col/f1/seg/seg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTestDamageC {
    pub blobs: i64,
    pub intact: i64,
    pub minmax: i64,
    pub calendar: i64,
    pub cut: i64,
    pub cut_accepted: i64,
    pub damaged: i64,
    pub accepted: i64,
    pub unsound: i64,
    pub census_cut_odd: i64,
    pub census_odd: i64,
}

#[cfg(all(feature = "host-pg", feature = "testing"))]
/// Host callbacks from `col_f1_test_c.c` for PG datum parsing & holdoff check.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct QueryTestCbs {
    pub parse_special: unsafe extern "C" fn(
        def: *const SiftColDef,
        tok: *const c_char,
        val_out: *mut SiftColValueC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub value_lanes: unsafe extern "C" fn(def: *const SiftColDef) -> c_int,
    pub check_holdoff: unsafe extern "C" fn(after: bool, err: *mut SiftErrBuf) -> SiftStatus,
    pub dict_str_hash: unsafe extern "C" fn(dict: *const SiftColDictC, code: u32) -> u64,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftWbufSetStatsC {
    pub rows: i64,
    pub allocated: i64,
    pub consumed: i64,
    pub recbytes: i64,
    pub kept: i64,
    pub batches: i64,
}

#[cfg(all(feature = "host-pg", feature = "testing"))]
/// Host callbacks from `col_f1_test_g.c` for PG buffer-lock/lane-page leaves.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct WbufTestCbs {
    pub lock_busy: unsafe extern "C" fn(
        index: *mut c_void,
        hint: *mut SiftCWbufHintC,
        rnd: u64,
        bufs: *mut c_int,
    ) -> c_int,
    pub unlock_busy: unsafe extern "C" fn(bufs: *const c_int, n: c_int),
    pub set_fail_grow: unsafe extern "C" fn(n: c_int),
    pub lane_blocks: unsafe extern "C" fn(
        index: *mut c_void,
        e: *const SiftSegEntryC,
        nb: *mut c_int,
    ) -> *mut u32,
    pub page_head: unsafe extern "C" fn(
        index: *mut c_void,
        blk: u32,
        nrecs: *mut u16,
        flags: *mut u16,
        kmin: *mut i64,
        kmax: *mut i64,
    ),
    pub lanes_used: unsafe extern "C" fn(index: *mut c_void, e: *const SiftSegEntryC) -> c_int,
    pub global_rand_u64: unsafe extern "C" fn() -> u64,
}

#[cfg(feature = "host-pg")]
pub const CDICT_HEADER_U32S: usize = 4;

#[cfg(feature = "host-pg")]
pub const VRUN_HEAD_SIZE: usize = VRunHead::WIRE_SIZE;

#[cfg(feature = "host-pg")]
pub const BISECT_STR: usize = 24;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `DictLookHead` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DictLookHeadC {
    pub n: u32,
    pub fixed: u32,
    pub nbytes: u32,
    pub _pad0: u32,
    pub offs_at: u64,
    pub bytes_at: u64,
    pub boff_at: u64,
    pub blk_at: u64,
    pub blk_len: u64,
    pub perm_at: u64,
    pub perm_bits: u32,
    pub _pad1: u32,
    pub cum_at: u64,
    pub hash_at: u64,
    pub sig_at: u64,
    pub sig_lg: u32,
    pub _pad2: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SegPriv` (632 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SegPrivC {
    pub live: [u64; 5],
    pub live_pin: c_int,
    pub _pad0: u32,
    pub dict: *mut *mut SiftCDictC,
    pub stream_cx: *mut *mut HostMemCtx,
    pub look: *mut *mut DictLookC,
    pub look_checked: *mut bool,
    pub zones: *mut *mut ZoneArraysC,
    pub unitbuf: *mut u8,
    pub unitcap: usize,
    pub unit_kept: bool,
    pub _pad1: [u8; 7],
    pub pagg: *mut PaggHeaderHeadC,
    pub pagg_end: usize,
    pub net: *mut c_void,
    pub net_read: bool,
    pub _pad2: [u8; 7],
    pub mirror: *const u8,
    pub mirror_sound: bool,
    pub _pad3: [u8; 7],
    pub head: *mut SegHeadC,
    pub lst: *const u8,
    pub lst_read: bool,
    pub _pad4: [u8; 7],
    pub cubedir: *mut u64,
    pub cubebuf: *mut u8,
    pub cubecap: usize,
    pub super_hdr: *const crate::host::types::SuperHeaderC,
    pub super_checked: bool,
    pub _pad_sup: [u8; 7],
    pub sgfirst: *mut u32,
    pub sgn: *mut u32,
    pub sgx: *mut u64,
    pub supdir: *mut u64,
    pub supbuf: *mut u8,
    pub supcap: usize,
    pub setsat: u64,
    pub setsbytes: u64,
    pub setsdir: *mut u64,
    pub setsbuf: *mut u8,
    pub setscap: usize,
    pub setsk: u32,
    pub _pad_sk: u32,
    pub setsblob: *mut u8,
    pub setslen: u32,
    pub _pad_sl: u32,
    pub sleaf: *mut *mut crate::host::types::SiftCSuperLeafC,
    pub ecubedir: *mut u64,
    pub ecubebuf: *mut u8,
    pub ecubecap: usize,
    pub xcubedir: *mut u64,
    pub xcubebuf: *mut u8,
    pub xcubecap: usize,
    pub xecubedir: *mut u64,
    pub xecubebuf: *mut u8,
    pub xecubecap: usize,
    pub lagg: *mut *const u64,
    pub sets: *mut SetsLeafC,
    pub setdir: *mut *mut u64,
    pub setbuf: *mut u8,
    pub setcap: usize,
    pub setopen: *mut *mut c_void,
    pub hlls: *mut SetsLeafC,
    pub hlldir: *mut *mut u64,
    pub hllbuf: *mut u8,
    pub hllcap: usize,
    pub ktdim: *mut *mut SiftCHistDimC,
    pub runs: *mut SetsLeafC,
    pub rundir: *mut *mut u64,
    pub vers_at: usize,
    pub vers_len: usize,
    pub vu: *mut VersUnitC,
    pub vblob_at: u64,
    pub vblob_len: u64,
    pub vmin: u32,
    pub vmax: u32,
    pub pt_checked: bool,
    pub _pad5: [u8; 7],
    pub dict_end: u64,
    pub point_bytes: u64,
    pub gorder_bytes: u64,
    pub pt: *mut PointLeafC,
    pub spans: *mut c_void,
    pub nspans: u32,
    pub _pad6: u32,
    pub go: *mut GOrdLeafC,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftStreamReader` (216 bytes; `npages` at offset 120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStreamReaderC {
    pub _head: [u64; 15],
    pub npages: u32,
    pub _pad: u32,
    pub _tail: [u64; 11],
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCWbufHintC {
    pub seg_gen: u64,
    pub hdr: u32,
    pub tail: [u32; SIFT_LANES],
    pub ovf_gen: u64,
    pub ovf_known: u32,
    pub jnull_known: u32,
    pub ref_gen: u64,
    pub format: u16,
}

#[cfg(feature = "host-pg")]
/// Fixed header prefix of `PaggHeader` (32 bytes; flexible `lagg_off[]` follows).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PaggHeaderHeadC {
    pub magic: u32,
    pub version: u32,
    pub ncols: u32,
    pub nsb: u32,
    pub cubedir_off: u64,
    pub cube_bytes: u64,
}

#[cfg(feature = "host-pg")]
impl PaggHeaderHeadC {
    /// Reads `lagg_off[idx]` after the 32-byte header.
    ///
    /// # Safety
    /// Caller guarantees `idx` lies within the allocated flexible array of `PaggHeader`.
    #[inline]
    pub unsafe fn lagg_off(&self, idx: usize) -> u64 {
        let base = (self as *const Self).cast::<u8>();
        // SAFETY: `lagg_off` starts at byte offset 32 and is 8-byte aligned.
        unsafe { *base.add(32).cast::<u64>().add(idx) }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `DictLook` (33528 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct DictLookC {
    pub look: SiftCDictLookC,
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub n: u32,
    pub fixed: u32,
    pub nbytes: u32,
    pub offs_at: u64,
    pub bytes_at: u64,
    pub boff_at: u64,
    pub blk_at: u64,
    pub blk_len: u64,
    pub perm_at: u64,
    pub perm_bits: u32,
    pub _pad0: u32,
    pub cum_at: u64,
    pub hash_at: u64,
    pub sig_at: u64,
    pub sig_lg: u32,
    pub blkno: u32,
    pub searchable: bool,
    pub blocked: bool,
    pub _pad1: [u8; 2],
    pub reads: u32,
    pub loads: u32,
    pub _pad2: u32,
    pub stub: SiftCDictC,
    pub bc: *mut SiftCBisectHeadC,
    pub slots: *mut c_void,
    pub bc_tried: bool,
    pub _pad3: [u8; 7],
    pub kept: *mut LookKeptC,
    pub kept_ring: u32,
    pub _pad4: u32,
    pub boffw: *mut u32,
    pub boffw_b0: u32,
    pub boffw_n: u32,
    pub boffw_last1: u32,
    pub blkoff: [u16; DICT_BLOCK + 1],
    pub blkraw: [u8; DICT_BLOCK_RAW_MAX],
    pub blkz: [u8; DICT_BLOCK_RAW_MAX + DICT_BLOCK_HEAD],
    pub buf: [c_char; SIFT_COL_DICT_MAX_ENTRY as usize],
    pub _tail_pad: [u8; 7],
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SegHead` (408 bytes; `mirror_sound` at offset 404).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SegHeadC {
    pub hdr: *mut SiftSegHeaderDataC,
    pub hdrlen: usize,
    pub schema: *mut SiftColSchema,
    pub sbdir: *mut SiftColSBRefC,
    pub nconn: c_int,
    pub _pad0: u32,
    pub conn: [SiftConnStampC; SIFT_CONN_MAX_CONNECTIONS],
    pub nscope: c_int,
    pub _pad1: u32,
    pub scope: [[SiftConnStampC; SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
    pub scope_journals: [c_int; SIFT_SCOPE_MAX],
    pub ncut: c_int,
    pub cut: [c_int; SIFT_COL_CUT_MAX],
    pub mirror_sound: bool,
    pub _pad2: [u8; 3],
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `PointLeaf` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PointLeafC {
    pub at: u64,
    pub nslots: u32,
    pub nkeys: u32,
    pub count: u32,
    pub words: u32,
    pub tids: bool,
    pub zrows: bool,
    pub exact: bool,
    pub _pad0: u8,
    pub ndense: u32,
    pub packed: bool,
    pub _pad1: [u8; 7],
    pub pk: SiftCPackParC,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `GOrdLeaf` (200 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GOrdLeafC {
    pub at: u64,
    pub bytes: u64,
    pub hdr: SiftCGOrdHdrC,
    pub dir: *mut u8,
    pub gat: u64,
    pub ents: *mut u8,
    pub nstr: u32,
    pub sbno: u32,
    pub sblen: u32,
    pub pbits: u32,
    pub sdict: *mut SiftCDictC,
    pub sblk: *mut u8,
    pub spos: SiftCStrPosC,
    pub probe: i8,
    pub _pad0: u8,
    pub hatt: i16,
    pub hrel: u32,
    pub _pad1: u32,
    pub pdead: *mut c_void,
    pub grps: *mut c_void,
    pub gprobes: u32,
    pub ghint: u32,
    pub gfirst: i64,
    pub gfirst_ok: bool,
    pub _pad2: [u8; 7],
    pub head: *mut SegGOrdHeadC,
    pub pcache: *mut GOrdPlainCacheC,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCBisect` (first field is `spent: u64`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectHeadC {
    pub spent: u64,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `LookKept` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct LookKeptC {
    pub b1: u32,
    pub cap: u32,
    pub off: [u16; DICT_BLOCK + 1],
    pub _pad: [u8; 6],
    pub raw: *mut u8,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SegGOrdHead` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SegGOrdHeadC {
    pub hdr: SiftCGOrdHdrC,
    pub gat: u64,
    pub dir: *mut u8,
    pub cx: *mut HostMemCtx,
    pub ents: *mut u8,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `GOrdPlainCache`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GOrdPlainCacheC {
    pub c: u32,
    pub _pad0: u32,
    pub raw: *mut u8,
    pub s: SiftCGOrdSeekC,
    pub seek: bool,
    pub _pad1: [u8; 3],
    pub from: u32,
    pub n: u32,
    pub _pad2: u32,
    pub key: [i64; SIFT_CGORD_CAP],
    pub addr: [u64; SIFT_CGORD_CAP],
}
