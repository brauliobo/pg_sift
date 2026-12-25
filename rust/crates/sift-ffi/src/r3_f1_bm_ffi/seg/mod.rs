//! Format 1 column segment reader cutover (`src/col/f1/seg/*.c`).
//!
//! Mirrors `SiftColSegment`, `SegPriv`, `PointLeaf`, `GOrdLeaf`, `DictLook`,
//! `SegHead`, `SegGOrdHead`, `SiftColLeafStats`, `SiftCPresence`, `SiftLiveAudit`,
//! `SiftLiveUnit`, `SiftCGOrdBuf`, and `TidAcc` with compile-time layout assertions.

pub mod dead;
pub mod dict;
pub mod dict_ffi;
pub mod dict_search;
pub mod dict_search_ffi;
pub mod gorder_core;
pub mod gorder_core_ffi;
pub mod gorder_ffi;
pub mod gorder_scan;
pub mod gorder_sub;
pub mod hooks;
pub mod maint;
pub mod maint_ffi;
pub mod maint_verify;
pub mod maint_verify_parts;
pub mod net;
pub mod net_ffi;
pub mod pagg;
pub mod pagg_super;
pub mod pagg_super_ffi;
pub mod points;
pub mod points_stream;
pub mod probe;
pub mod prune;
pub mod seg_core;
pub mod seg_core_ffi;
pub mod seg_points_read;
pub mod seg_test;
pub mod sets;
pub mod sets_ffi;
#[cfg(feature = "testing")]
pub mod test_set_damage;
#[cfg(feature = "testing")]
pub mod test_unit_cube_damage;
pub mod unitbuf;
pub mod verify;
pub mod verify_super;
pub mod vers_live;
pub mod zone_prune;

pub use hooks::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::{SiftCDictC, SiftCDictLookC};
use crate::am_table_ffi::f1_gorder_read::{SiftCGOrdHdrC, SiftCGOrdSeekC};
use crate::am_table_ffi::f1_point::SiftCPackParC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::SiftCHistDimC;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SetsLeafC,
    SiftColSBRefC, SiftConnStampC, SiftSectionRefC, SiftSegHeaderDataC, VersUnitC, ZoneArraysC,
};

pub const SIFT_SEG_NET: u16 = 0x2000;
pub const SIFT_PAGE_PAYLOAD_U64: u64 = 8152;
pub const SIFT_COL_ZONE_SAMPLE: u32 = sift_col_api::SIFT_COL_ZONE_SAMPLE as u32;
pub const SIFT_COL_PAD: usize = 64;
pub const SIFT_COL_DICT_MAX_ENTRY: usize = 255;
pub const DICT_BLOCK: usize = 64;
pub const DICT_BLOCK_HEAD: usize = 4;
pub const DICT_BLOCK_RAW_MAX: usize = DICT_BLOCK * (SIFT_COL_DICT_MAX_ENTRY + 1);
pub const LOOK_KEEP: usize = 32;
pub const DICT_READ_COST: u64 = 1600;
pub const DICT_ZSTD_COST: u64 = 24000;
pub const DICT_LZ4_COST: u64 = 6000;
pub const DICT_PARSE_COST: u64 = 400;
pub use sift_abi::format::SIFT_CC_ALG_LZ4;
pub use sift_abi::format::SIFT_CC_ALG_ZSTD;

pub const SIFT_CGORD_CAP: usize = 1032;
pub const SIFT_CGORD_ROWS: usize = 1024;
pub const SIFT_CGORD_SUB: u32 = 32;
pub const SIFT_CGORD_DIRENT: usize = 24;
pub const SIFT_CGORD_DIR_EAGER: usize = 262_144;
pub const SIFT_CGORD_STR_BLK: u32 = 16;
pub const SIFT_CGORD_STR_MAX: usize = 256;
pub const SIFT_CGORD_COMPACT: u32 = 2;
pub const SIFT_CGORD_SEEK: u32 = 8;
pub const SIFT_CGORD_POS: u32 = 16;
pub const SIFT_CGORD_POS_FIRST: u32 = 4;

pub const LST_HAS_RANGE: u32 = 0x01;
pub const LST_HAS_SUM: u32 = 0x02;
pub const LST_HAS_OVF: u32 = 0x04;
pub const LST_HAS_JNULL: u32 = 0x08;
pub const LST_NOKINDS: u32 = 0x10;
pub const LST_ANY_INL: u32 = 0x20;
pub const LST_ANY_OVF: u32 = 0x40;

pub const SIFT_CSET_EXACT_K: u8 = 1;
pub const SIFT_CSET_PRES_K: u8 = 3;
pub const SIFT_CSET_PLIST_K: u8 = 4;
pub const SIFT_CSET_RUNS_K: u8 = 5;
pub const SIFT_CSET_HDR: u32 = 16;
pub const SIFT_CSET_LIMIT_MAX: usize = 1024;
pub const SIFT_CSET_PROBES: u64 = 8;
pub const SIFT_CRUN_HDR: usize = 16;
pub const HLL_LIST: u32 = 0x1;
pub const HLL_DENSE: u32 = 0x2;

#[cfg(feature = "sb-shift-3")]
pub const SIFT_SB_SHIFT: u32 = 3;
#[cfg(not(feature = "sb-shift-3"))]
pub const SIFT_SB_SHIFT: u32 = 8;

/// C-ABI mirror of `SiftStreamReader` (216 bytes; `npages` at offset 120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStreamReaderC {
    pub _head: [u64; 15],
    pub npages: u32,
    pub _pad: u32,
    pub _tail: [u64; 11],
}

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

pub const BISECT_STR: usize = 24;
pub const BISECT_NOSTR: u16 = u16::MAX;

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

/// C-ABI mirror of `SegPts` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SegPtsC {
    pub dict_end: u64,
    pub point_bytes: u64,
    pub gorder_bytes: u64,
    pub pt: *mut PointLeafC,
    pub go: *mut GOrdLeafC,
}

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

/// C-ABI mirror of `SiftCBisect` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectC {
    pub spent: u64,
    pub have_head: bool,
    pub _pad0: [u8; 7],
    pub head: DictLookHeadC,
}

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

/// C-ABI mirror of `SiftCBisectSlots` header (4 bytes; flexible `slot[]` follows).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectSlotsC {
    pub mask: u32,
}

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

/// C-ABI mirror of `SiftCStrPos` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCStrPosC {
    pub idx: u32,
    pub off: u32,
    pub len: u32,
}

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

/// C-ABI mirror of `SiftCBisect` (first field is `spent: u64`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectHeadC {
    pub spent: u64,
}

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
    pub buf: [c_char; SIFT_COL_DICT_MAX_ENTRY],
    pub _tail_pad: [u8; 7],
}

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
    pub super_hdr: *const crate::r3_f1_bm_ffi::abi::SuperHeaderC,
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
    pub sleaf: *mut *mut crate::flip2_f1::pagg_types::SiftCSuperLeafC,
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

/// C-ABI mirror of `SiftColLeafStats` (264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColLeafStatsC {
    pub nvals: f64,
    pub nnull: f64,
    pub sum: f64,
    pub min: i64,
    pub max: i64,
    pub span: f64,
    pub nzone: f64,
    pub nunits: f64,
    pub novf: f64,
    pub ovf_slots: f64,
    pub ovf_vals: f64,
    pub set_sampled: f64,
    pub set_units: f64,
    pub set_keys: f64,
    pub point_units: f64,
    pub point_keys: f64,
    pub point_rows: f64,
    pub point_tid_units: f64,
    pub head_units: f64,
    pub gord_rows: f64,
    pub gord_bytes: f64,
    pub gord_chunks: f64,
    pub gord_compact_blocks: f64,
    pub gord_perm: f64,
    pub gord_ends_bytes: f64,
    pub gord_ends_rows: f64,
    pub gord_free_rows: f64,
    pub gord_grp_rows: f64,
    pub gord_gcol: c_int,
    pub gord_coll: u32,
    pub dict_n: u32,
    pub has_range: bool,
    pub has_sum: bool,
    pub has_ovf: bool,
    pub inl: bool,
    pub has_jnull: bool,
    pub _pad0: [u8; 7],
    pub rootless: f64,
    pub nokinds: bool,
    pub _pad1: [u8; 7],
}

/// C-ABI mirror of `SiftCPresence` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCPresenceC {
    pub wbase: i64,
    pub nwords: u64,
    pub words: *const u8,
    pub nkeys: u32,
    pub _pad: u32,
    pub keys: *mut i64,
}

/// C-ABI mirror of `SiftLiveUnit` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLiveUnitC {
    pub sbidx: u32,
    pub nrows: u32,
    pub rank_base: u64,
}

/// C-ABI mirror of `SiftLiveAudit` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLiveAuditC {
    pub pages_damaged: u32,
    pub first_damaged: u32,
    pub units_lost: u32,
    pub _pad: u32,
    pub cleared: u64,
    pub ndead_header: u64,
    pub pages_written: u32,
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftCGOrdBuf` (24936 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCGOrdBufC {
    pub at: u32,
    pub cm: u32,
    pub afrom: u32,
    pub an: u32,
    pub desc: bool,
    pub _pad0: [u8; 3],
    pub rows: u32,
    pub kfrom: u32,
    pub kn: u32,
    pub stored: bool,
    pub compact: bool,
    pub kmin_ok: bool,
    pub _pad1: u8,
    pub sh: u32,
    pub key: [i64; SIFT_CGORD_CAP],
    pub addr: [u64; SIFT_CGORD_CAP],
    pub kmin: [i64; SIFT_CGORD_CAP],
    pub exact: [u64; SIFT_CGORD_ROWS / 64],
}

/// C-ABI mirror of `TidAcc` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TidAccC {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub _pad0: u32,
    pub pl: *const PointLeafC,
    pub t: *mut u64,
    pub n: u32,
    pub cap: u32,
    pub limit: u32,
    pub over: bool,
    pub _pad1: [u8; 3],
    pub words: u32,
    pub slots: u32,
    pub last_sb: u32,
    pub last_u: u32,
    pub seen: bool,
    pub some: bool,
    pub _pad2: [u8; 6],
    pub keep: *const u64,
    pub last_keep: u32,
    pub _pad3: u32,
    pub slot_seen: *mut u64,
}

/// C-ABI mirror of `SiftCHeadEnt` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCHeadEntC {
    pub key: i64,
    pub addr: u64,
}

const _: () = assert!(size_of::<SiftCHeadEntC>() == 16);
const _: () = assert!(size_of::<SiftStreamReaderC>() == 216);
const _: () = assert!(offset_of!(SiftStreamReaderC, npages) == 120);
const _: () = assert!(size_of::<SiftColSegmentC>() == 712);
const _: () = assert!(offset_of!(SiftColSegmentC, priv_ptr) == 328);
const _: () = assert!(offset_of!(SiftColSegmentC, nscope) == 472);
const _: () = assert!(offset_of!(SiftColSegmentC, ncut) == 688);
const _: () = assert!(size_of::<SegPrivC>() == 632);
const _: () = assert!(offset_of!(SegPrivC, zones) == 80);
const _: () = assert!(offset_of!(SegPrivC, pagg) == 112);
const _: () = assert!(offset_of!(SegPrivC, net) == 128);
const _: () = assert!(offset_of!(SegPrivC, mirror) == 144);
const _: () = assert!(offset_of!(SegPrivC, lst) == 168);
const _: () = assert!(offset_of!(SegPrivC, sets) == 424);
const _: () = assert!(offset_of!(SegPrivC, runs) == 504);
const _: () = assert!(offset_of!(SegPrivC, vers_at) == 520);
const _: () = assert!(offset_of!(SegPrivC, pt) == 600);
const _: () = assert!(offset_of!(SegPrivC, go) == 624);
const _: () = assert!(size_of::<PointLeafC>() == 72);
const _: () = assert!(offset_of!(PointLeafC, pk) == 40);
const _: () = assert!(size_of::<GOrdLeafC>() == 200);
const _: () = assert!(offset_of!(GOrdLeafC, head) == 184);
const _: () = assert!(offset_of!(GOrdLeafC, pcache) == 192);
const _: () = assert!(size_of::<SegGOrdHeadC>() == 80);
const _: () = assert!(size_of::<SegHeadC>() == 408);
const _: () = assert!(offset_of!(SegHeadC, mirror_sound) == 404);
const _: () = assert!(size_of::<SegPtsC>() == 40);
const _: () = assert!(size_of::<DictLookHeadC>() == 104);
const _: () = assert!(size_of::<SiftCBisectC>() == 120);
const _: () = assert!(offset_of!(SiftCBisectC, head) == 16);
const _: () = assert!(size_of::<BisectSlotC>() == 36);
const _: () = assert!(size_of::<SiftCBisectSlotsC>() == 4);
const _: () = assert!(size_of::<LookKeptC>() == 152);
const _: () = assert!(size_of::<DictLookC>() == 33528);
const _: () = assert!(offset_of!(DictLookC, blkoff) == 364);
const _: () = assert!(offset_of!(DictLookC, blkraw) == 494);
const _: () = assert!(offset_of!(DictLookC, blkz) == 16878);
const _: () = assert!(size_of::<SiftColLeafStatsC>() == 264);
const _: () = assert!(size_of::<SiftCPresenceC>() == 40);
const _: () = assert!(size_of::<SiftLiveUnitC>() == 16);
const _: () = assert!(size_of::<SiftLiveAuditC>() == 40);
const _: () = assert!(size_of::<SiftCGOrdBufC>() == 24936);
const _: () = assert!(size_of::<TidAccC>() == 96);

#[inline]
pub(crate) fn head_cached() -> bool {
    #[cfg(feature = "testing")]
    // SAFETY: PG testing global initialized at extension load.
    {
        // SAFETY: `sift_test_seg_flip_at` is a single-threaded PostgreSQL backend global.
        unsafe { sift_test_seg_flip_at == u64::MAX }
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}

#[inline]
pub(crate) fn seg_corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) unsafe fn seg_sec_ref(seg: &SiftColSegmentC, s: usize) -> &SiftSectionRefC {
    // SAFETY: `seg.hdr` is valid for open segment and `s < 4`.
    unsafe { &(*seg.hdr).sections[s] }
}

#[inline]
pub(crate) fn payload_bytes(npages: u32) -> u64 {
    u64::from(npages) * SIFT_PAGE_PAYLOAD_U64
}

#[inline]
pub(crate) fn payload_pages(bytes: u64) -> u32 {
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(SIFT_PAGE_PAYLOAD_U64) as u32
    }
}

#[inline]
pub(crate) fn ckeyed_get(buf: &[u8], bit: usize, bits: u32) -> u32 {
    if bits == 0 {
        return 0;
    }
    let byte = bit / 8;
    let sh = bit % 8;
    let mut w = 0u64;
    let mut i = 0usize;
    while i < 8 && byte + i < buf.len() {
        w |= (buf[byte + i] as u64) << (i * 8);
        i += 1;
    }
    let mask = if bits == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    ((w >> sh) & mask) as u32
}

#[inline]
pub(crate) const fn cgord_chunk_rows(h: &SiftCGOrdHdrC, c: u32) -> u32 {
    let rem = h.entries - c * h.crows;
    if rem < h.crows { rem } else { h.crows }
}

#[inline]
pub(crate) const fn cgord_anchors(pad: u32) -> u32 {
    sift_f1_store::gorder::cgord_anchors(pad)
}

#[inline]
pub(crate) fn cgord_anchor_bytes(n: u32) -> u64 {
    if n == 0 {
        0
    } else {
        ((u64::from(n) * 2 + 7) & !7) + u64::from(n) * 8
    }
}

#[inline]
pub(crate) const fn seg_hdrlen(h: &SiftSegHeaderDataC) -> usize {
    crate::r3_f1_bm_ffi::abi::SEG_HDR_EXTENTS_OFF + (h.nextents as usize) * 8
}

/// Opens `e` into a `SiftColSegmentC`, runs `f`, and always closes the segment.
///
/// # Safety
/// `index`, `e`, and `mcxt` must be valid PG pointers.
pub(crate) unsafe fn with_open_seg<F>(
    index: *mut c_void,
    e: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    f: F,
) -> Result<(), SiftError>
where
    F: FnOnce(*mut SiftColSegmentC) -> Result<(), SiftError>,
{
    let mut seg: *mut SiftColSegmentC = core::ptr::null_mut();
    crate::guard::host_try(|eb| unsafe {
        seg_core_ffi::sift_rs_cseg_open(index, e, mcxt, &mut seg, eb)
    })?;
    let step = f(seg);
    let cl = crate::guard::host_try(|eb| unsafe { seg_core_ffi::sift_rs_cseg_close(seg, eb) });
    step?;
    cl
}
