//! Format 1 column segment reader cutover (`src/col/f1/seg/*.c`).
//!
//! Mirrors `SiftColSegment`, `SegPriv`, `PointLeaf`, `GOrdLeaf`, `DictLook`,
//! `SegHead`, `SegGOrdHead`, `SiftColLeafStats`, `SiftCPresence`, `SiftLiveAudit`,
//! `SiftLiveUnit`, `SiftCGOrdBuf`, and `TidAcc` with compile-time layout assertions.

pub mod dead;
pub mod dict;
pub mod dict_exports;
pub mod dict_search;
pub mod dict_search_exports;
pub mod gorder_core;
pub mod gorder_core_exports;
pub mod gorder_exports;
pub mod gorder_scan;
pub mod gorder_sub;
pub mod hooks;
pub mod maint;
pub mod maint_exports;
pub mod maint_verify;
pub mod maint_verify_parts;
pub mod net;
pub mod net_exports;
pub mod pagg;
pub mod pagg_super;
pub mod pagg_super_exports;
pub mod points;
pub mod points_stream;
pub mod probe;
pub mod prune;
pub mod seg_core;
pub mod seg_core_exports;
pub mod seg_points_read;
#[cfg(feature = "testing")]
pub mod seg_test;
pub mod sets;
pub mod sets_exports;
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

use crate::seg::seg_core::cseg_close_impl;
use crate::seg::seg_core::cseg_open_impl;
use core::ffi::c_int;
use core::mem::{offset_of, size_of};

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::abi::bm::{SiftColSBRefC, SiftSectionRefC, SiftSegHeaderDataC};
use crate::bm25::SiftSegEntry;
use crate::table::col::gorder_read::SiftCGOrdHdrC;

pub const SIFT_SEG_NET: u16 = 0x2000;
pub const SEGMENT_PAGE_PAYLOAD_BYTES: u64 = sift_abi::format::SIFT_PAGE_PAYLOAD as u64;
pub const SIFT_COL_ZONE_SAMPLE: u32 = sift_col_api::SIFT_COL_ZONE_SAMPLE as u32;
pub use crate::consts::{SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_PAD};
pub(crate) use crate::table::col::dict_ser::{DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX};
pub const LOOK_KEEP: usize = 32;
pub const DICT_READ_COST: u64 = 1600;
pub const DICT_ZSTD_COST: u64 = 24000;
pub const DICT_LZ4_COST: u64 = 6000;
pub const DICT_PARSE_COST: u64 = 400;
pub use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};

pub use crate::consts::SIFT_CGORD_CAP;
pub use crate::table::col::gorder_read::{SIFT_CGORD_DIRENT, SIFT_CGORD_ROWS};
pub use crate::table::col::gorder_seek::SIFT_CGORD_SUB;
pub const SIFT_CGORD_DIR_EAGER: usize = 262_144;
pub use crate::consts::{SIFT_CGORD_COMPACT, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_CGORD_STR_MAX};
pub use crate::table::col::gorder_read::SIFT_CGORD_STR_BLK;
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
pub(crate) use crate::consts::SIFT_CRUN_HDR;
pub(crate) use crate::table::col::setsum::{SIFT_CSET_HDR, SIFT_CSET_LIMIT_MAX, SIFT_CSET_PROBES};
pub const HLL_LIST: u32 = 0x1;
pub const HLL_DENSE: u32 = 0x2;

pub use sift_pg_core::sys::common::SIFT_SB_SHIFT;

pub use sift_pg_col::host::types::{
    BISECT_STR, BisectSlotC, DictLookC, DictLookHeadC, GOrdLeafC, GOrdPlainCacheC, LookKeptC,
    PaggHeaderHeadC, PointLeafC, SegGOrdHeadC, SegHeadC, SegPrivC, SiftCBisectC, SiftCBisectSlotsC,
    SiftColSegmentC, SiftStreamReaderC,
};

pub const BISECT_NOSTR: u16 = u16::MAX;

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

pub use crate::table::col::gorder_read::SiftCStrPosC;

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
    pub exact: [u64; SIFT_CGORD_ROWS as usize / 64],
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

pub use crate::abi::ws::SiftCHeadEntC;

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

fn segment_damage(seg: &SiftColSegmentC, detail: String) -> SiftError {
    let name = crate::store::store::rel_name(seg.index);
    crate::common::corrupt_index_err(
        format!(
            "sift index \"{name}\" segment {} is corrupted",
            seg.entry.seg_gen
        ),
        detail,
    )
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
    u64::from(npages) * SEGMENT_PAGE_PAYLOAD_BYTES
}

#[inline]
pub(crate) fn payload_pages(bytes: u64) -> u32 {
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(SEGMENT_PAGE_PAYLOAD_BYTES) as u32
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
    crate::abi::bm::SEG_HDR_EXTENTS_OFF + (h.nextents as usize) * 8
}

/// Opens `e` into a `SiftColSegmentC`, runs `f`, and always closes the segment.
///
/// # Safety
/// `index`, `e`, and `mcxt` must be valid PG pointers.
pub(crate) unsafe fn with_open_seg<F>(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    f: F,
) -> Result<(), SiftError>
where
    F: FnOnce(*mut SiftColSegmentC) -> Result<(), SiftError>,
{
    let seg = unsafe { cseg_open_impl(index, e, mcxt) }?;
    let step = f(seg);
    let cl = unsafe { cseg_close_impl(seg) };
    step?;
    cl
}
