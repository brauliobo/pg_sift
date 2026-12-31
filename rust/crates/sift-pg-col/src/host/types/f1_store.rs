use super::agg::SiftSegEntry;
use super::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, SIFT_CGORD_CAP, SIFT_COL_CUT_MAX, SIFT_COL_DICT_MAX_ENTRY,
    SIFT_CONN_MAX_CONNECTIONS, SetsLeafC, SiftCDictC, SiftCDictLookC, SiftCGOrdHdrC, SiftCGOrdSeekC, SiftCHistDimC,
    SiftCPackParC, SiftCStrPosC, SiftCSuperLeafC, SiftColPredC, SiftColSBRefC, SiftColSchema, SiftSegHeaderDataC,
    SuperHeaderC, VersUnitC, ZoneArraysC,
};
#[cfg(feature = "testing")]
use super::{SiftColDictC, SiftColValueC, SiftSegEntryC};
use crate::abi::consts::{SIFT_LANES, SIFT_SCOPE_MAX};
#[cfg(feature = "testing")]
use crate::abi::sift_types::SiftColDef;
use crate::common::SIFT_SCOPE_JOURNALS;
use crate::scope::journal::SiftConnStampC;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::ManuallyDrop;
use sift_abi::{HostMemCtx, HostRel};
#[cfg(feature = "testing")]
use sift_abi::{SiftErrBuf, SiftStatus};
pub use sift_col_api::f1_store_abi_types::{
    DictLookHeadC, SiftCBisectHeadC, SiftCBisectSlotsC, SiftColCountersFullC, SiftStreamReaderC, SiftWbufSetStatsC,
};
use sift_f1_store::mirror::Mirror;
use sift_host::SiftError;
use sift_keystore::VRunHead;
use sift_pg_base::abi::engine::CSiftLiveBridge;
pub use sift_pg_base::abi::engine::CSiftSegEntry;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CKeystoreNeed {
    pub heap: *mut HostRel,
    pub relid: u32,
    pub attno: i16,
    pub _pad: i16,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDictInfo {
    pub mcxt: *mut HostMemCtx,
    pub n: u32,
    pub stored_order: bool,
    pub nbytes: usize,
}
#[derive(Copy, Clone, Debug)]
pub struct CDirSnapView {
    pub snap: *mut sift_abi::HostSnap,
    pub segs: *const CSiftSegEntry,
    pub nsegs: i32,
    pub version: u32,
}
/// C-ABI mirror of `SiftColGroupPred` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColGroupPredC {
    pub group: c_int,
    pub npreds: c_int,
    pub preds: *const SiftColPredC,
    pub negate: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftCLensC {
    pub nelems: u32,
    pub counts: *const u16,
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
/// C-ABI mirror of `SiftCBisect` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectC {
    pub spent: u64,
    pub have_head: bool,
    pub _pad0: [u8; 7],
    pub head: DictLookHeadC,
}
/// C-ABI mirror of `SiftColSegment` (712 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColSegmentC {
    pub dv: *mut c_void,
    pub index: *mut HostRel,
    pub entry: SiftSegEntry,
    pub hdr: *mut SiftSegHeaderDataC,
    pub sr: SiftStreamReaderC,
    pub mcxt: *mut HostMemCtx,
    pub schema: *const SiftColSchema,
    pub nsb: u32,
    pub _pad0: u32,
    pub sbdir: *const SiftColSBRefC,
    /// The [`SegPriv`] of the segment, which C only passes on.
    pub private: *mut c_void,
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
impl SiftColSegmentC {
    #[inline]
    pub const fn private(&self) -> *mut SegPriv<'static> {
        self.private.cast()
    }
}
#[cfg(feature = "testing")]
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
#[cfg(feature = "testing")]
/// C-ABI mirror of `SiftTestDamage` in `src/col/f1/portable.h`.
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
#[cfg(feature = "testing")]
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
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct WbufTestCbs {
    pub lock_busy:
        unsafe extern "C" fn(index: *mut HostRel, hint: *mut SiftCWbufHintC, rnd: u64, bufs: *mut c_int) -> c_int,
    pub unlock_busy: unsafe extern "C" fn(bufs: *const c_int, n: c_int),
    pub set_fail_grow: unsafe extern "C" fn(n: c_int),
    pub lane_blocks: unsafe extern "C" fn(index: *mut HostRel, e: *const SiftSegEntryC, nb: *mut c_int) -> *mut u32,
    pub page_head: unsafe extern "C" fn(
        index: *mut HostRel,
        blk: u32,
        nrecs: *mut u16,
        flags: *mut u16,
        kmin: *mut i64,
        kmax: *mut i64,
    ),
    pub lanes_used: unsafe extern "C" fn(index: *mut HostRel, e: *const SiftSegEntryC) -> c_int,
    pub global_rand_u64: unsafe extern "C" fn() -> u64,
}
pub const CDICT_HEADER_U32S: usize = 4;
pub const VRUN_HEAD_SIZE: usize = VRunHead::WIRE_SIZE;
pub const BISECT_STR: usize = 24;
/// Bytes in a memory context that grow with the largest use. The context frees the last chunk.
#[derive(Debug, Default)]
pub struct Room<'cx>(Option<ManuallyDrop<PgSlice<'cx, u8>>>);
impl<'cx> Room<'cx> {
    /// Returns `len` bytes, whose content the caller replaces.
    pub fn bytes(&mut self, memory: McxtRef<'cx>, len: usize) -> Result<&mut [u8], SiftError> {
        let have = self.0.as_ref().map_or(0, |chunk| chunk.len());
        if len > have {
            drop(self.0.take().map(ManuallyDrop::into_inner));
            self.0 = Some(ManuallyDrop::new(memory.zeroed_slice(len.max(2 * have))?));
        }
        Ok(match &mut self.0 {
            Some(chunk) => &mut chunk[..len],
            None => &mut [],
        })
    }
    /// The first `len` bytes of the last content.
    pub fn kept(&self, len: usize) -> &[u8] {
        self.0.as_ref().map_or(&[], |chunk| &chunk[..len])
    }
}
/// The blobs that a section holds for units or key groups: where each one starts, once read, and the last one.
#[derive(Debug, Default)]
pub struct UnitBlobs<'cx> {
    pub starts: Option<&'cx [u64]>,
    pub room: Room<'cx>,
}
/// The superblocks `lo` to `hi`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCSbSpanC {
    pub lo: u32,
    pub hi: u32,
}
/// The superunit block of a segment.
#[derive(Copy, Clone, Debug)]
pub struct SuperUnits<'cx> {
    pub header: SuperHeaderC,
    /// The first unit of each key group of a scope segment; empty for a fan of units, as the next two.
    pub first: &'cx [u32],
    pub units: &'cx [u32],
    /// The bytes of the cubes in the blob of each key group, and its kinds of id sets.
    pub cubes: &'cx [u64],
    /// Offset in the block of the id sets of the key groups, and their bytes.
    pub sets_at: u64,
    pub sets_bytes: u64,
}
/// The blobs that a section holds for the units of each leaf.
#[derive(Debug, Default)]
pub struct LeafBlobs<'cx> {
    /// The record of each leaf, once read; without an offset the leaf has no blobs.
    pub records: Option<&'cx [SetsLeafC]>,
    /// Where the blobs of each leaf start, once read.
    pub starts: &'cx mut [Option<&'cx [u64]>],
    /// The last blob, of any leaf.
    pub room: Room<'cx>,
}
/// What an open segment keeps for one leaf, each part read on first use.
#[derive(Copy, Clone, Debug, Default)]
pub struct SegLeaf<'cx> {
    /// Null: not read yet. With `stream_cx` it belongs to this segment, else to the cache of the backend.
    pub dict: *mut SiftCDictC,
    /// The context of a dictionary parsed for a maintenance read.
    pub stream_cx: *mut HostMemCtx,
    /// Null after `look_checked`: the dictionary is not of the form that single entries are read from.
    pub look: *mut DictLookC,
    pub look_checked: bool,
    pub zones: *mut ZoneArraysC,
    /// The records of an INT leaf over the groups of the superunit block.
    pub supers: Option<&'cx [SiftCSuperLeafC]>,
    pub key_table: Option<&'cx SiftCHistDimC>,
    /// The opened small-set summaries of all units, when they are few bytes.
    pub set_open: *mut c_void,
}
/// What an open segment keeps between reads. The memory context of the segment owns it and all that it points to.
#[derive(Debug, Default)]
pub struct SegPriv<'cx> {
    pub live: CSiftLiveBridge,
    /// The LIVE page the last dirty bit came from, pinned between reads (never locked) and released by cseg_close
    pub live_pin: c_int,
    /// One for each leaf of the schema.
    pub leaves: &'cx mut [SegLeaf<'cx>],
    pub key_tables_read: bool,
    pub unitbuf: *mut u8,
    pub unitcap: usize,
    /// `unitbuf` goes back to the backend's spare buffers when the segment's context ends
    pub unit_kept: bool,
    /// The sidecar's header, read on first use
    pub pagg: Option<PaggHeader<'cx>>,
    /// Offset of the sidecar in the ZONES section
    pub pagg_end: usize,
    /// The net pre-aggregates of the dirty units, NULL: the segment has none
    pub net: *mut c_void,
    pub net_read: bool,
    /// The copies of ranges of the stream in the header page.
    pub mirror: Option<Mirror<'cx>>,
    /// Its checksum was checked, when a read first took from it or by the backend for the same header (`SegHeadC`).
    pub mirror_sound: bool,
    /// The segment's head, which keeps that check for the backend.
    pub head: Option<&'cx SegHeadC>,
    /// The leaf statistics block (LstHeader first), NULL: the segment has none
    pub lst: *const u8,
    pub lst_read: bool,
    pub cube: UnitBlobs<'cx>,
    /// The superunit block, once looked for.
    pub super_units: Option<Option<&'cx SuperUnits<'cx>>>,
    pub super_cube: UnitBlobs<'cx>,
    pub group_sets: UnitBlobs<'cx>,
    /// The key group whose id sets are in `group_sets`, and their bytes.
    pub sets_kept: Option<(u32, usize)>,
    pub ecube: UnitBlobs<'cx>,
    pub xcube: UnitBlobs<'cx>,
    pub xecube: UnitBlobs<'cx>,
    /// [ncols] sums of the INT leaves, read on first use: slo, shi, qlo, qhi, then flags
    pub lagg: &'cx mut [Option<&'cx [u64]>],
    /// The small-set summaries.
    pub sets: LeafBlobs<'cx>,
    pub sketches: LeafBlobs<'cx>,
    /// The sorted runs, whose blobs are read piece by piece.
    pub runs: LeafBlobs<'cx>,
    /// Offset of the version section in the DOCMAP section; vers_len 0: there is none
    pub vers_at: usize,
    pub vers_len: usize,
    /// Its directory of units, read on first use
    pub vu: Option<&'cx [VersUnitC]>,
    /// Stream offset of the vectors
    pub vblob_at: u64,
    pub vblob_len: u64,
    pub vmin: u32,
    pub vmax: u32,
    /// The point directories at the end of the DICT section were looked for
    pub pt_checked: bool,
    /// Where the dictionaries end in the DICT section (before the point directories, if any)
    pub dict_end: u64,
    /// The tables of the point directories and the bytes of the global orders that follow the dictionaries
    pub point_bytes: u64,
    pub gorder_bytes: u64,
    /// One for each leaf, or none at all.
    pub pt: &'cx [PointLeafC],
    /// The superblocks the units have rows of, once asked (cseg_sb_spans)
    pub spans: Option<&'cx [SiftCSbSpanC]>,
    /// Two for each leaf, or none at all.
    pub go: &'cx mut [GOrdLeafC],
}
impl<'cx> SegPriv<'cx> {
    /// The header of the pre-aggregates, for code that runs after it was read.
    pub fn read_pagg(&self) -> Result<PaggHeader<'cx>, SiftError> {
        self.pagg.ok_or_else(|| SiftError::invariant("the header of the pre-aggregates was not read"))
    }
}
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
sift_pg_base::from_zeros!(SiftCWbufHintC);
/// The two `u32` that a stored word holds, in the order of their addresses.
#[inline]
pub const fn u32_pair(word: u64) -> [u32; 2] {
    let [a, b, c, d, e, f, g, h] = word.to_ne_bytes();
    [u32::from_ne_bytes([a, b, c, d]), u32::from_ne_bytes([e, f, g, h])]
}
/// The header of the pre-aggregates of a segment: its fixed fields and the offsets that follow them.
#[derive(Copy, Clone, Debug)]
pub struct PaggHeader<'cx> {
    pub magic: u32,
    pub version: u32,
    pub ncols: u32,
    pub nsb: u32,
    pub cubedir_off: u64,
    pub cube_bytes: u64,
    offsets: &'cx [u64],
}
impl<'cx> PaggHeader<'cx> {
    /// Takes the stored words apart; `None` when they are fewer than the fixed fields.
    pub fn of(words: &'cx [u64]) -> Option<Self> {
        let [magic_version, ncols_nsb, cubedir_off, cube_bytes, offsets @ ..] = words else {
            return None;
        };
        let ([magic, version], [ncols, nsb]) = (u32_pair(*magic_version), u32_pair(*ncols_nsb));
        Some(Self { magic, version, ncols, nsb, cubedir_off: *cubedir_off, cube_bytes: *cube_bytes, offsets })
    }
    /// The word `at` behind the fixed fields: first the sums of each leaf, then an offset and a length for each later part.
    #[inline]
    pub fn lagg_off(&self, at: usize) -> u64 {
        self.offsets[at]
    }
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
    pub buf: [c_char; SIFT_COL_DICT_MAX_ENTRY as usize],
    pub _tail_pad: [u8; 7],
}
/// What the backend keeps of the header of a segment.
#[repr(C)]
#[derive(Debug)]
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
    pub mirror_sound: Cell<bool>,
}
/// The point directory of a leaf.
#[derive(Copy, Clone, Debug, Default)]
pub struct PointLeafC {
    pub at: u64,
    pub nslots: u32,
    pub nkeys: u32,
    pub count: u32,
    pub words: u32,
    pub tids: bool,
    pub zrows: bool,
    pub exact: bool,
    pub packed: bool,
    pub pk: SiftCPackParC,
}
/// C-ABI mirror of `GOrdLeaf` (200 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
