use super::agg::SiftSegEntry;
use super::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, SIFT_CGORD_CAP, SIFT_COL_CUT_MAX, SIFT_COL_DICT_MAX_ENTRY,
    SIFT_CONN_MAX_CONNECTIONS, SetSummary, SetsLeafC, SiftCDictC, SiftCDictLookC, SiftCGOrdHdrC, SiftCGOrdSeekC,
    SiftCHistDimC, SiftCPackParC, SiftCStrPosC, SiftCSuperLeafC, SiftColPredC, SiftColSBRefC, SiftColSchema,
    SiftSegHeaderDataC, SuperHeaderC, VersUnitC,
};
#[cfg(feature = "testing")]
use super::{SiftColDictC, SiftColValueC, SiftSegEntryC};
use crate::abi::consts::{SIFT_LANES, SIFT_SCOPE_MAX};
#[cfg(feature = "testing")]
use crate::abi::sift_types::SiftColDef;
use crate::common::SIFT_SCOPE_JOURNALS;
use crate::scope::journal::SiftConnStampC;
use core::cell::{Cell, RefCell, UnsafeCell};
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
use core::fmt;
use core::mem::{ManuallyDrop, offset_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
#[cfg(feature = "testing")]
use sift_abi::{SiftErrBuf, SiftStatus};
pub use sift_col_api::f1_store_abi_types::{
    DictLookHeadC, SiftCBisectHeadC, SiftCBisectSlotsC, SiftColCountersFullC, SiftStreamReaderC, SiftWbufSetStatsC,
};
use sift_f1_store::abi_bm_abi_types::LstLeafC;
use sift_f1_store::mirror::Mirror;
use sift_f1_store::seg_net_records::{NetAggC, NetHeaderC, NetUnitC};
use sift_host::SiftError;
use sift_keystore::VRunHead;
use sift_pg_base::abi::engine::CSiftLiveBridge;
pub use sift_pg_base::abi::engine::CSiftSegEntry;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, PgSlice};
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
    pub str_buf: [u8; BISECT_STR],
    pub _pad: u8,
}
/// C-ABI mirror of `SiftCBisect` (120 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCBisectC {
    pub spent: Cell<u64>,
    pub have_head: Cell<bool>,
    pub _pad0: [u8; 7],
    pub head: Cell<DictLookHeadC>,
}
/// C-ABI mirror of `SiftColSegment` (712 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct SiftColSegmentC {
    /// The deletions that a scan lays over the segment.
    pub dv: Cell<*mut c_void>,
    pub index: *mut HostRel,
    pub entry: SiftSegEntry,
    pub hdr: *mut SiftSegHeaderDataC,
    pub sr: UnsafeCell<SiftStreamReaderC>,
    pub mcxt: *mut HostMemCtx,
    pub schema: *const SiftColSchema,
    pub nsb: u32,
    pub _pad0: u32,
    pub sbdir: *const SiftColSBRefC,
    /// The [`SegPriv`] of the segment, which C only passes on.
    private: *mut c_void,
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
const _: () = assert!(size_of::<SiftColSegmentC>() == 712);
const _: () = assert!(offset_of!(SiftColSegmentC, private) == 328);
const _: () = assert!(offset_of!(SiftColSegmentC, nscope) == 472);
const _: () = assert!(offset_of!(SiftColSegmentC, ncut) == 688);
impl SiftColSegmentC {
    /// Gives the segment its state, before anything reads it.
    ///
    /// # Safety
    /// `state` lives as long as the segment.
    pub const unsafe fn set_state(&mut self, state: &SegPriv<'_>) {
        self.private = ptr::from_ref(state).cast_mut().cast();
    }
    #[inline]
    pub const fn state(&self) -> &SegPriv<'_> {
        // SAFETY: the opener sets the state before it gives out the segment, and both live equally long.
        unsafe { &*self.private.cast() }
    }
    /// The pages of the stream.
    #[inline]
    pub const fn npages(&self) -> u32 {
        // SAFETY: a segment belongs to one thread, and the count does not change after the stream was opened.
        unsafe { (*self.sr.get()).npages }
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
pub struct Room<'cx> {
    chunk: Option<ManuallyDrop<PgSlice<'cx, u8>>>,
    /// The blob that the content is and its bytes, once its reader says so.
    pub holds: Option<(u32, usize)>,
}
impl<'cx> Room<'cx> {
    /// Returns `len` bytes, whose content the caller replaces.
    pub fn bytes(&mut self, memory: McxtRef<'cx>, len: usize) -> Result<&mut [u8], SiftError> {
        self.holds = None;
        let have = self.chunk.as_ref().map_or(0, |chunk| chunk.len());
        if len > have {
            drop(self.chunk.take().map(ManuallyDrop::into_inner));
            self.chunk = Some(ManuallyDrop::new(memory.zeroed_slice(len.max(2 * have))?));
        }
        Ok(match &mut self.chunk {
            Some(chunk) => &mut chunk[..len],
            None => &mut [],
        })
    }
    /// The first `len` bytes of the last content.
    pub fn kept(&self, len: usize) -> &[u8] {
        self.chunk.as_ref().map_or(&[], |chunk| &chunk[..len])
    }
}
/// The blobs that a section holds for units or key groups: where each one starts, once read, and the last one.
#[derive(Default)]
pub struct UnitBlobs<'cx> {
    pub starts: Cell<Option<&'cx [u64]>>,
    pub room: Cell<Room<'cx>>,
}
impl fmt::Debug for UnitBlobs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnitBlobs").field("starts", &self.starts).finish_non_exhaustive()
    }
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
#[derive(Default)]
pub struct LeafBlobs<'cx> {
    /// The record of each leaf, once read; without an offset the leaf has no blobs.
    pub records: Cell<Option<&'cx [SetsLeafC]>>,
    /// Where the blobs of each leaf start, once read.
    pub starts: Cell<&'cx [Cell<Option<&'cx [u64]>>]>,
    /// The last blob, of any leaf.
    pub room: Cell<Room<'cx>>,
}
impl fmt::Debug for LeafBlobs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LeafBlobs").field("records", &self.records).finish_non_exhaustive()
    }
}
/// The values as cells, for tables that are filled while they are shared.
pub const fn as_cells<T>(values: &mut [T]) -> &[Cell<T>] {
    Cell::from_mut(values).as_slice_of_cells()
}
#[derive(Debug, Default)]
pub struct Zones<'a> {
    pub sum: &'a [i64],
    pub min: &'a [i64],
    pub max: &'a [i64],
    pub nnull: &'a [u32],
    pub nvals: &'a [u32],
    pub flags: &'a [u32],
    pub set: &'a [[u64; 4]],
    pub words: Option<ZoneWords<'a>>,
    pub any_inl: bool,
    pub any_ovf: bool,
}
#[derive(Debug)]
pub struct ZoneWords<'a> {
    pub min: &'a [i64],
    pub max: &'a [i64],
    pub bad: &'a [u64],
}
pub const SET_MEMO_N: usize = 4;
#[derive(Debug)]
pub struct OpenSets<'c> {
    pub starts: &'c [u64],
    pub blobs: &'c [u8],
    pub units: &'c [Cell<Option<SetSummary<'c>>>],
    pub memo: &'c [Cell<u8>],
    pub ranges: [Cell<(i64, i64)>; SET_MEMO_N],
    pub next_range: Cell<usize>,
}
impl<'c> OpenSets<'c> {
    /// What is known of each unit for the keys `lo` to `hi`.
    pub fn range_memo(&self, lo: i64, hi: i64) -> &'c [Cell<u8>] {
        let nsb = self.units.len();
        let known = self.ranges.iter().position(|range| range.get() == (lo, hi));
        let slot = known.unwrap_or_else(|| self.next_range.get());
        let memo = &self.memo[slot * nsb..(slot + 1) * nsb];
        if known.is_none() {
            memo.iter().for_each(|unit| unit.set(0));
            self.ranges[slot].set((lo, hi));
            self.next_range.set((slot + 1) % SET_MEMO_N);
        }
        memo
    }
}
#[derive(Debug)]
pub struct StreamDict<'cx> {
    pub memory: RefCell<Option<ManuallyDrop<PgMemCtx<'cx>>>>,
    pub dict: Cell<SiftCDictC>,
}
/// What an open segment keeps for one leaf, each part read on first use.
#[derive(Copy, Clone, Debug, Default)]
pub struct SegLeaf<'cx> {
    pub dict: Option<&'cx Cell<SiftCDictC>>,
    pub stream: Option<&'cx StreamDict<'cx>>,
    /// Once inspected, a dictionary can support direct entry reads or require full parsing.
    pub look: Option<Option<&'cx DictLookup<'cx>>>,
    pub zones: Option<&'cx Zones<'cx>>,
    /// The records of an INT leaf over the groups of the superunit block.
    pub supers: Option<&'cx [SiftCSuperLeafC]>,
    pub key_table: Option<&'cx SiftCHistDimC>,
    /// The opened small-set summaries of all units, when they are few bytes.
    pub set_open: Option<&'cx OpenSets<'cx>>,
}
pub struct NetSidecar<'cx> {
    pub at: u64,
    pub header: NetHeaderC,
    pub units: &'cx [NetUnitC],
    pub sums: &'cx [Cell<Option<&'cx [NetAggC]>>],
    pub blobs: [Cell<Room<'cx>>; 2],
}
impl fmt::Debug for NetSidecar<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetSidecar").field("at", &self.at).field("header", &self.header).finish_non_exhaustive()
    }
}
#[derive(Clone, Copy, Debug)]
pub struct LeafStatsBlock<'a> {
    pub leaves: &'a [LstLeafC],
    pub data: &'a [i64],
    pub nsample: usize,
}
impl<'a> LeafStatsBlock<'a> {
    pub fn sample(self, col: usize) -> Option<&'a [i64]> {
        let off = self.leaves[col].sample_off;
        if off == 0 || !off.is_multiple_of(8) {
            return None;
        }
        self.data.get((off / 8) as usize..)?.get(..2 * self.nsample)
    }
}
pub type UnitBuffer = PgSlice<'static, Cell<core::mem::MaybeUninit<u8>>>;
/// What an open segment keeps between reads. The memory context of the segment owns it and all that it points to.
#[derive(Default)]
pub struct SegPriv<'cx> {
    pub live: Cell<CSiftLiveBridge>,
    /// The LIVE page the last dirty bit came from, pinned between reads (never locked) and released by cseg_close
    pub live_pin: Cell<c_int>,
    /// One for each leaf of the schema.
    pub leaves: Cell<&'cx [Cell<SegLeaf<'cx>>]>,
    pub key_tables_read: Cell<bool>,
    pub unitbuf: Cell<Option<ManuallyDrop<UnitBuffer>>>,
    /// `unitbuf` goes back to the backend's spare buffers when the segment's context ends
    pub unit_kept: Cell<bool>,
    /// The sidecar's header, read on first use
    pub pagg: Cell<Option<PaggHeader<'cx>>>,
    /// Offset of the sidecar in the ZONES section
    pub pagg_end: Cell<usize>,
    pub net: Cell<Option<&'cx NetSidecar<'cx>>>,
    /// The copies of ranges of the stream in the header page.
    pub mirror: Cell<Option<Mirror<'cx>>>,
    /// Its checksum was checked, when a read first took from it or by the backend for the same header (`SegHeadC`).
    pub mirror_sound: Cell<bool>,
    /// The segment's head, which keeps that check for the backend.
    pub head: Cell<Option<&'cx SegHeadC>>,
    pub lst: Cell<Option<LeafStatsBlock<'cx>>>,
    pub cube: UnitBlobs<'cx>,
    /// The superunit block, once looked for.
    pub super_units: Cell<Option<Option<&'cx SuperUnits<'cx>>>>,
    pub super_cube: UnitBlobs<'cx>,
    pub group_sets: UnitBlobs<'cx>,
    pub ecube: UnitBlobs<'cx>,
    pub xcube: UnitBlobs<'cx>,
    pub xecube: UnitBlobs<'cx>,
    /// [ncols] sums of the INT leaves, read on first use: slo, shi, qlo, qhi, then flags
    pub lagg: Cell<&'cx [Cell<Option<&'cx [u64]>>]>,
    /// The small-set summaries.
    pub sets: LeafBlobs<'cx>,
    pub sketches: LeafBlobs<'cx>,
    /// The sorted runs, whose blobs are read piece by piece.
    pub runs: LeafBlobs<'cx>,
    /// Offset of the version section in the DOCMAP section; vers_len 0: there is none
    pub vers_at: Cell<usize>,
    pub vers_len: Cell<usize>,
    /// Its directory of units, read on first use
    pub vu: Cell<Option<&'cx [VersUnitC]>>,
    /// Stream offset of the vectors
    pub vblob_at: Cell<u64>,
    pub vblob_len: Cell<u64>,
    pub vmin: Cell<u32>,
    pub vmax: Cell<u32>,
    /// The point directories at the end of the DICT section were looked for
    pub pt_checked: Cell<bool>,
    /// Where the dictionaries end in the DICT section (before the point directories, if any)
    pub dict_end: Cell<u64>,
    /// The tables of the point directories and the bytes of the global orders that follow the dictionaries
    pub point_bytes: Cell<u64>,
    pub gorder_bytes: Cell<u64>,
    /// One for each leaf, or none at all.
    pub pt: Cell<&'cx [PointLeafC]>,
    /// The superblocks the units have rows of, once asked (cseg_sb_spans)
    pub spans: Cell<Option<&'cx [SiftCSbSpanC]>>,
    /// Two for each leaf, or none at all.
    pub go: Cell<&'cx [RefCell<GOrdLeafC<'cx>>]>,
}
impl fmt::Debug for SegPriv<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SegPriv").field("live", &self.live).finish_non_exhaustive()
    }
}
impl<'cx> SegPriv<'cx> {
    /// What the segment keeps for leaf `col`.
    #[inline]
    pub fn leaf(&self, col: usize) -> SegLeaf<'cx> {
        self.leaves.get()[col].get()
    }
    pub fn change_leaf(&self, col: usize, change: impl FnOnce(&mut SegLeaf<'cx>)) {
        let mut leaf = self.leaf(col);
        change(&mut leaf);
        self.leaves.get()[col].set(leaf);
    }
    /// The header of the pre-aggregates, for code that runs after it was read.
    pub fn read_pagg(&self) -> Result<PaggHeader<'cx>, SiftError> {
        self.pagg.get().ok_or_else(|| SiftError::invariant("the header of the pre-aggregates was not read"))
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
/// The callback record stays at the start of the segment allocation.
#[repr(C)]
#[derive(Debug)]
pub struct DictLookup<'cx> {
    pub record: UnsafeCell<DictLookC<'cx>>,
    pub access: RefCell<()>,
}
const _: () = assert!(offset_of!(DictLookup<'_>, record) == 0);
const _: () = assert!(offset_of!(DictLookC<'_>, look) == 0);
/// A dictionary read in place. It starts with what C knows of it, `DictLook`.
#[repr(C)]
#[derive(Debug)]
pub struct DictLookC<'cx> {
    pub look: SiftCDictLookC,
    pub seg: &'cx SiftColSegmentC,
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
    pub bc: Option<&'cx SiftCBisectC>,
    pub slots: Option<&'cx [Cell<BisectSlotC>]>,
    pub bc_tried: bool,
    pub _pad3: [u8; 7],
    pub kept: Option<&'cx mut [Option<KeptBlock<'cx>>; LOOK_KEEP]>,
    pub kept_ring: u32,
    pub _pad4: u32,
    pub boffw: Option<&'cx mut [u32; BOFF_WIN]>,
    pub boffw_b0: u32,
    pub boffw_n: u32,
    pub boffw_last1: u32,
    pub blkoff: [u16; DICT_BLOCK + 1],
    pub blkraw: [u8; DICT_BLOCK_RAW_MAX],
    pub blkz: [u8; DICT_BLOCK_RAW_MAX + DICT_BLOCK_HEAD],
    pub buf: [u8; SIFT_COL_DICT_MAX_ENTRY as usize],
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
/// Global order metadata and caches for one segment leaf.
#[derive(Debug)]
pub struct GOrdLeafC<'cx> {
    pub at: u64,
    pub bytes: u64,
    pub hdr: SiftCGOrdHdrC,
    dir: bool,
    pub gat: u64,
    ents: &'cx [u8],
    pub nstr: u32,
    pub sbno: u32,
    pub sblen: u32,
    pub pbits: u32,
    sdict: Option<&'cx Cell<SiftCDictC>>,
    sblk: &'cx mut [u8],
    pub spos: SiftCStrPosC,
    pub probe: i8,
    pub hatt: i16,
    pub hrel: u32,
    pdead: &'cx [Cell<Option<&'cx [u64]>>],
    grps: &'cx [super::SiftCGOrdGrpC],
    pub gprobes: u32,
    pub ghint: u32,
    pub gfirst: i64,
    pub gfirst_ok: bool,
    head: Option<&'cx Cell<SegGOrdHeadC>>,
    pcache: Option<&'cx mut GOrdPlainCacheC>,
    seek_bytes: Option<ManuallyDrop<PgSlice<'cx, u8>>>,
}
impl Default for GOrdLeafC<'_> {
    fn default() -> Self {
        Self {
            at: 0,
            bytes: 0,
            hdr: SiftCGOrdHdrC::default(),
            dir: false,
            gat: 0,
            ents: &[],
            nstr: 0,
            sbno: 0,
            sblen: 0,
            pbits: 0,
            sdict: None,
            sblk: &mut [],
            spos: SiftCStrPosC::default(),
            probe: 0,
            hatt: 0,
            hrel: 0,
            pdead: &[],
            grps: &[],
            gprobes: 0,
            ghint: 0,
            gfirst: 0,
            gfirst_ok: false,
            head: None,
            pcache: None,
            seek_bytes: None,
        }
    }
}
impl<'cx> GOrdLeafC<'cx> {
    /// Copies header metadata into a fresh leaf entry with empty runtime caches.
    pub fn clone_empty<'a>(&self) -> GOrdLeafC<'a> {
        GOrdLeafC {
            at: self.at,
            bytes: self.bytes,
            hdr: self.hdr,
            gat: self.gat,
            nstr: self.nstr,
            sbno: self.sbno,
            sblen: self.sblen,
            pbits: self.pbits,
            spos: self.spos,
            probe: self.probe,
            hatt: self.hatt,
            hrel: self.hrel,
            gprobes: self.gprobes,
            ghint: self.ghint,
            gfirst: self.gfirst,
            gfirst_ok: self.gfirst_ok,
            ..GOrdLeafC::default()
        }
    }
    #[inline]
    pub const fn has_dir(&self) -> bool {
        self.dir
    }
    #[inline]
    pub fn mark_dir(&mut self) {
        self.dir = true;
    }
    #[inline]
    pub const fn ents(&self) -> &'cx [u8] {
        self.ents
    }
    #[inline]
    pub fn set_ents(&mut self, ents: &'cx [u8]) {
        self.ents = ents;
    }
    #[inline]
    pub fn dirent_bytes(&self, c: u32, width: usize) -> Option<&'cx [u8]> {
        let start = (c as usize).checked_mul(width)?;
        let end = start.checked_add(width)?;
        self.ents.get(start..end)
    }
    #[inline]
    pub const fn sdict(&self) -> Option<&'cx Cell<SiftCDictC>> {
        self.sdict
    }
    #[inline]
    pub fn set_sdict(&mut self, sdict: Option<&'cx Cell<SiftCDictC>>) {
        self.sdict = sdict;
    }
    pub fn ensure_sblk_pos(
        &mut self,
        mcxt: McxtRef<'cx>,
        len: usize,
    ) -> Result<(&mut [u8], &mut SiftCStrPosC, u32), SiftError> {
        if self.sblk.len() < len {
            self.sblk = mcxt.alloc_zeroed_slice(len)?;
        }
        Ok((self.sblk, &mut self.spos, self.sblen))
    }
    #[inline]
    pub const fn pdead(&self) -> &'cx [Cell<Option<&'cx [u64]>>] {
        self.pdead
    }
    #[inline]
    pub fn set_pdead(&mut self, pdead: &'cx [Cell<Option<&'cx [u64]>>]) {
        self.pdead = pdead;
    }
    #[inline]
    pub const fn grps(&self) -> &'cx [super::SiftCGOrdGrpC] {
        self.grps
    }
    #[inline]
    pub fn set_grps(&mut self, grps: &'cx [super::SiftCGOrdGrpC]) {
        self.grps = grps;
    }
    #[inline]
    pub const fn head(&self) -> Option<&'cx Cell<SegGOrdHeadC>> {
        self.head
    }
    #[inline]
    pub fn set_head(&mut self, head: Option<&'cx Cell<SegGOrdHeadC>>) {
        self.head = head;
    }
    pub fn retain_seek_bytes(&mut self, bytes: Option<PgSlice<'cx, u8>>) {
        if let Some(previous) = self.seek_bytes.take() {
            drop(ManuallyDrop::into_inner(previous));
        }
        self.seek_bytes = bytes.map(ManuallyDrop::new);
    }
    pub fn pcache_or_init(&mut self, mcxt: McxtRef<'cx>) -> Result<&mut GOrdPlainCacheC, SiftError> {
        if self.pcache.is_none() {
            let slot = mcxt.zeroed::<GOrdPlainCacheC>()?.leak();
            slot.c = u32::MAX;
            self.pcache = Some(slot);
        }
        self.pcache.as_deref_mut().ok_or_else(|| SiftError::invariant("missing global order cache"))
    }
}
pub const LOOK_KEEP: usize = 32;
pub const BOFF_WIN: usize = 256;
#[derive(Debug)]
pub struct KeptBlock<'cx> {
    pub block: u32,
    pub off: [u16; DICT_BLOCK + 1],
    pub bytes: ManuallyDrop<PgSlice<'cx, u8>>,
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
#[derive(Debug)]
pub struct GOrdPlainCacheC {
    pub c: u32,
    pub s: SiftCGOrdSeekC,
    pub seek: bool,
    pub key: [i64; SIFT_CGORD_CAP],
    pub addr: [u64; SIFT_CGORD_CAP],
}
sift_pg_base::from_zeros!(GOrdPlainCacheC);

#[cfg(all(feature = "host-pg", feature = "testing"))]
#[derive(Debug)]
pub struct WbufTestScan<'a> {
    pub rsinfo: &'a mut sift_pg_base::sys::pg::ReturnSetInfo,
    pub index: &'a sift_abi::HostRel,
    pub sc: &'a SiftColSchema,
    pub mcxt: Option<&'a sift_abi::HostMemCtx>,
    pub segs: &'a [SiftSegEntryC],
    pub snap_ver: u32,
}
