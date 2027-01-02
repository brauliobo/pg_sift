#[cfg(feature = "host-pg")]
use super::{CDv, CVariantExcEntry};
#[cfg(feature = "host-pg")]
use crate::abi::sift_types::SiftChunkRef as CChunkRef;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::{CRelFileLocator, CSiftExtent as CExtent};
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::opt_slice;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColIn` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColIn {
    pub kind: i32,
    pub _pad0: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub hint: u8,
    pub _pad1: u8,
    pub scale: i8,
    pub _pad2: u8,
    pub group1: u16,
    pub _pad3: u16,
    pub eoff: *const u32,
    pub _res0: *const c_void,
    pub _res1: *const c_void,
    pub dcode: *const u32,
    pub pdict: *const CDictEnc,
    pub astext: bool,
    pub _tail: [u8; 15],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CColIn);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColPred` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColPred {
    pub col: i32,
    pub op: i32,
    pub nvals: i32,
    pub _pad0: u32,
    pub vals: *const CColValue,
    pub collid: u32,
    pub exc_pass: bool,
    pub _pad1: [u8; 3],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CColPred);

#[cfg(feature = "host-pg")]
pub use sift_col_api::host_types_f2_abi_wire_abi::{
    CColPromo, CDvXmaxEntry, CExcHeader, CFrameRef, CGranuleHeader, CPromoPrefix, CRangeZone, CRowVer, CSecDirEntry,
    CVariantExcSummary,
};
pub use sift_col_api::host_types_f2_abi_wire_abi::{SIFT_IOS_SELECTIVE, SIFT_MSTATS_JOINT_MAX};

#[cfg(feature = "host-pg")]
pub use sift_abi::ffi::CSiftGranuleDesc as CGranuleDesc;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartBuf` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartBuf {
    pub data: *mut u8,
    pub len: u64,
    pub cap: u64,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CPartBuf);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartDesc` (312 bytes; opaque tail beyond known fields).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartDesc {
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
    pub _rest: [u8; 312 - 64],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CPartDesc);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftChunk` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CChunk {
    pub ref_: *const CChunkRef,
    pub view: *const CGranuleView,
    pub idx: c_int,
    pub enc: u16,
    pub owned: u8,
    pub _pad0: u8,
    pub _raw: *mut c_void,
    pub validity: *const u8,
    pub exc: *const CExcHeader,
    pub _f48: *mut c_void,
    pub _f56: *mut c_void,
    pub body: *const c_char,
    pub body_len: u32,
    pub nrows: c_int,
    pub nnonnull: c_int,
    pub _pad1: u32,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CChunk);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftChunkOpts` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CChunkOpts {
    pub tier: c_int,
    pub alg: c_int,
    pub dict: *const CDictEnc,
    pub fsst: *const c_void,
    pub cdict: *const sift_abi::handles::ZstdCDict,
    pub framed: bool,
    pub framed_large: bool,
    pub _pad: [u8; 6],
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftExcReader` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CExcReader {
    pub chunk: CChunk,
    pub entries: *const CVariantExcEntry,
    pub payloads: *const c_char,
    pub mask: *const u64,
    pub n_entries: u32,
    pub cursor: u32,
    pub open: bool,
    pub _pad: [u8; 7],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CExcReader);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftFsstChunk` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsstChunk {
    pub t: *const c_void,
    pub own: *mut c_void,
    pub lens: *mut c_void,
    pub coded: *const u8,
    pub coded_bytes: u32,
    pub raw_bytes: u32,
    pub clen: *mut i64,
    pub off: *mut u32,
    pub checkpoint: *const u32,
    pub frame_ready: u64,
    pub all_offsets: bool,
    pub _pad: [u8; 7],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CFsstChunk);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftGranuleIn` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleIn {
    pub nrows: c_int,
    pub ncols: c_int,
    pub tid: *const u64,
    pub cols: *const CColIn,
    pub min_xid: u64,
    pub max_xid: u64,
    pub row_base: u64,
    pub all_frozen: bool,
    pub _pad0: [u8; 3],
    pub compress_alg: c_int,
    pub tier: c_int,
    pub _pad1: u32,
    pub dicts: *const *const CDictEnc,
    pub part_fsst: *const *const c_void,
    pub part_cdict: *const *const sift_abi::handles::ZstdCDict,
    pub framed: bool,
    pub framed_large: bool,
    pub _pad2: [u8; 6],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CGranuleIn);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartDict` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranulePartDict {
    pub col: u16,
    pub kind: u8,
    pub _pad0: u8,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub fsst: *const c_void,
    pub _tail: *const sift_abi::handles::ZstdDDict,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftGranuleView` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleView {
    pub rec: *const c_char,
    pub len: u32,
    pub _pad: u32,
    pub hdr: *const CGranuleHeader,
    pub chunks: *const *const c_char,
    pub dicts: *const CPartDicts,
    pub dict_rel: *mut sift_abi::HostRel,
    pub dict_part: *const c_void,
    pub load_dict: CLoadDictFn,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CGranuleView);

#[cfg(feature = "host-pg")]
pub use super::part::CPartDicts;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::frame::CSiftFfiFrame;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Debug)]
pub struct CSiftPartReadPage {
    pub part: *const CSiftPart,
    pub block: u32,
    pub data: [u8; sift_abi::pg::BLCKSZ],
}
#[cfg(feature = "host-pg")]
const _: () = assert!(size_of::<CSiftPartReadPage>() == 8208);
#[cfg(feature = "host-pg")]
/// Raw C-ABI field values passed to [`CSiftPart::from_parts`].
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartParts {
    pub hdr: CPartHeaderData,
    pub pin: *mut CSiftF2PartPin,
    pub secdir: *mut CSecDirEntry,
    pub extents: *mut CExtent,
    pub pagestart: *mut u64,
    pub header_blk: u32,
    pub extlist_pages: *mut u32,
    pub nextlist_pages: c_int,
    pub inline_payload: *mut c_char,
    pub inline_len: u32,
    pub is_packed: bool,
    pub pack_slot: u8,
    pub remote: *mut c_void,
    pub wide: *mut c_void,
    pub dicts: *mut c_void,
    pub key_marks: *mut c_void,
    pub key_marks_read: bool,
    pub read_uncached: bool,
    pub aux: *mut c_void,
    pub read_page: *mut CSiftPartReadPage,
    pub read_page_mask: u8,
    pub decoded: *mut c_void,
    pub zone_cache: *mut *mut c_void,
    pub io_mode: c_int,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftPartParts);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPart` (`src/col/f2/meta.h`, 264 bytes).
#[repr(C)]
#[derive(Clone, Debug)]
pub struct CSiftPart {
    hdr: sift_f2_wire::tags::SiftPartHeaderData,
    pub pin: *mut CSiftF2PartPin,
    secdir: *mut CSecDirEntry,
    extents: *mut CExtent,
    pagestart: *mut u64,
    pub header_blk: u32,
    pub _pad0: u32,
    extlist_pages: *mut u32,
    nextlist_pages: c_int,
    pub _pad1: u32,
    inline_payload: *mut c_char,
    inline_len: u32,
    pub is_packed: bool,
    pub pack_slot: u8,
    pub _pad2: u16,
    pub remote: *mut c_void,
    pub wide: *mut c_void,
    pub dicts: *mut c_void,
    pub key_marks: core::cell::Cell<*mut c_void>,
    pub key_marks_read: core::cell::Cell<bool>,
    pub read_uncached: bool,
    pub _pad3: [u8; 6],
    pub aux: *mut c_void,
    pub read_page: *mut CSiftPartReadPage,
    pub read_page_mask: u8,
    pub _pad4: [u8; 7],
    pub decoded: *mut c_void,
    pub zone_cache: *mut *mut c_void,
    pub io_mode: c_int,
    pub _pad5: u32,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftPart);
#[cfg(feature = "host-pg")]
impl CSiftPart {
    /// Validates and constructs a [`CSiftPart`] from raw C-ABI fields.
    ///
    /// Refuses negative `nextlist_pages`, any non-zero count paired with a null or misaligned
    /// array pointer (`secdir`, `extents`, `pagestart`, `extlist_pages`), or non-zero
    /// `inline_len` paired with a null `inline_payload`.
    ///
    /// # Safety
    /// Every non-null array pointer (`secdir`, `extents`, `pagestart`, `extlist_pages`,
    /// `inline_payload`) must point to at least its corresponding header/field count of
    /// initialized elements and stay valid for as long as this part or any copy of it is read.
    pub unsafe fn from_parts(p: CSiftPartParts) -> Result<Self, SiftError> {
        if p.nextlist_pages < 0 {
            return Err(SiftError::invariant(format!("negative CSiftPart nextlist_pages {}", p.nextlist_pages)));
        }
        if p.nextlist_pages > 0 && (p.extlist_pages.is_null() || !p.extlist_pages.is_aligned()) {
            return Err(SiftError::invariant(format!(
                "invalid CSiftPart extlist_pages pointer for {} pages",
                p.nextlist_pages
            )));
        }
        if p.hdr.total_extents > 0 {
            if p.extents.is_null() || !p.extents.is_aligned() {
                return Err(SiftError::invariant(format!(
                    "invalid CSiftPart extents pointer for {} extents",
                    p.hdr.total_extents
                )));
            }
            if !p.pagestart.is_null() && !p.pagestart.is_aligned() {
                return Err(SiftError::invariant(format!(
                    "misaligned CSiftPart pagestart pointer for {} extents",
                    p.hdr.total_extents
                )));
            }
        }
        if p.hdr.nsec > 0 && (p.secdir.is_null() || !p.secdir.is_aligned()) {
            return Err(SiftError::invariant(format!("invalid CSiftPart secdir pointer for {} sections", p.hdr.nsec)));
        }
        if p.inline_len > 0 && p.inline_payload.is_null() {
            return Err(SiftError::invariant(format!(
                "null CSiftPart inline_payload pointer for {} bytes",
                p.inline_len
            )));
        }
        Ok(Self {
            hdr: p.hdr,
            pin: p.pin,
            secdir: p.secdir,
            extents: p.extents,
            pagestart: p.pagestart,
            header_blk: p.header_blk,
            extlist_pages: p.extlist_pages,
            nextlist_pages: p.nextlist_pages,
            inline_payload: p.inline_payload,
            inline_len: p.inline_len,
            is_packed: p.is_packed,
            pack_slot: p.pack_slot,
            remote: p.remote,
            wide: p.wide,
            dicts: p.dicts,
            key_marks: core::cell::Cell::new(p.key_marks),
            key_marks_read: core::cell::Cell::new(p.key_marks_read),
            read_uncached: p.read_uncached,
            aux: p.aux,
            read_page: p.read_page,
            read_page_mask: p.read_page_mask,
            decoded: p.decoded,
            zone_cache: p.zone_cache,
            io_mode: p.io_mode,
            ..sift_pg_base::zero::FromZeros::new_zeroed()
        })
    }

    #[inline]
    pub const fn hdr(&self) -> &CPartHeaderData {
        &self.hdr
    }

    #[inline]
    pub fn secdir(&self) -> &[CSecDirEntry] {
        unsafe { opt_slice(self.secdir, usize::from(self.hdr.nsec)) }
    }

    #[inline]
    pub fn extents(&self) -> &[CExtent] {
        unsafe { opt_slice(self.extents, self.hdr.total_extents as usize) }
    }

    #[inline]
    pub fn pagestart(&self) -> &[u64] {
        unsafe { opt_slice(self.pagestart, self.hdr.total_extents as usize) }
    }

    #[inline]
    pub fn extlist_pages(&self) -> &[u32] {
        unsafe { sift_pg_base::view::slice_i32(self.extlist_pages, self.nextlist_pages) }
    }

    #[inline]
    pub fn inline_payload(&self) -> Option<&[u8]> {
        unsafe { sift_pg_base::guard::some_slice(self.inline_payload.cast(), self.inline_len as usize) }
    }

    #[inline]
    pub const fn extents_ptr(&self) -> *mut CExtent {
        self.extents
    }

    #[inline]
    pub const fn extlist_pages_ptr(&self) -> *mut u32 {
        self.extlist_pages
    }

    #[inline]
    pub const fn nextlist_pages(&self) -> c_int {
        self.nextlist_pages
    }

    #[inline]
    pub const fn inline_payload_ptr(&self) -> *mut c_char {
        self.inline_payload
    }

    #[inline]
    pub const fn inline_len(&self) -> u32 {
        self.inline_len
    }
}
#[cfg(feature = "host-pg")]
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<CSiftPart>() == 264);
    assert!(offset_of!(CSiftPart, extents) == 120);
    assert!(offset_of!(CSiftPart, header_blk) == 136);
    assert!(offset_of!(CSiftPart, extlist_pages) == 144);
    assert!(offset_of!(CSiftPart, nextlist_pages) == 152);
    assert!(offset_of!(CSiftPart, is_packed) == 172);
    assert!(offset_of!(CSiftPart, remote) == 176);
};

#[cfg(feature = "host-pg")]
pub type CLoadDictFn = Option<
    unsafe extern "C" fn(
        rel: *mut sift_abi::HostRel,
        part: *const c_void,
        col: c_int,
        kind: c_int,
    ) -> *const CGranulePartDict,
>;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftDictEnc` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDictEnc {
    pub n: u32,
    pub _pad: u32,
    pub p: *const *const c_char,
    pub len: *const u32,
    pub row_codes: *const u32,
    pub _tail: *const c_void,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColValue` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColValue {
    pub v_bits: u64,
    pub len: u32,
    pub _pad: u32,
    pub _rest: [u8; 32],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CColValue);

#[cfg(feature = "host-pg")]
impl CColValue {
    #[inline]
    pub const fn is_null(&self) -> bool {
        self._rest[8] != 0
    }

    #[inline]
    pub const fn i64_val(&self) -> i64 {
        self.v_bits as i64
    }

    #[inline]
    pub fn from_i64(val: i64, isnull: bool) -> Self {
        let mut rest = [0u8; 32];
        rest[8] = u8::from(isnull);
        Self { v_bits: val as u64, len: 0, _pad: 0, _rest: rest }
    }

    #[inline]
    pub fn from_cell(cell: &sift_pg_base::abi::CSiftStrCell) -> Self {
        let mut rest = [0u8; 32];
        rest[8] = u8::from(cell.isnull);
        Self { v_bits: cell.p as usize as u64, len: cell.len, _pad: 0, _rest: rest }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartHeaderData` (104 bytes).
pub use sift_pg_base::abi::shared_types::CPartHeaderData;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2PartPin` (`src/col/f2/part/ffi.h`, 720 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftF2PartPin {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub refcnt: core::cell::Cell<u32>,
    pub stale: core::cell::Cell<bool>,
    pub uncached: core::cell::Cell<bool>,
    pub _pad1: [u8; 6],
    pub lru_tick: core::cell::Cell<u64>,
    pub cx: *mut HostMemCtx,
    pub dv_cx: core::cell::Cell<*mut HostMemCtx>,
    pub dv_old: core::cell::Cell<*mut HostMemCtx>,
    pub entry: core::cell::Cell<usize>,
    pub gidx: *mut c_void,
    xact_node: [*mut c_void; 2],
    pub subid: u32,
    pub on_xact_list: bool,
    pub _pad2: [u8; 3],
    pub ext_holds: c_int,
    pub _pad3: u32,
    pub gone: [*mut c_void; 3],
    pub holds: [*mut c_void; 2],
    part: *mut CSiftPart,
    pub desc: core::cell::Cell<CPartDesc>,
    gdir: *mut CGranuleDesc,
    pub tidx: core::cell::Cell<*mut c_void>,
    pub tid_hash: [u32; 4],
    pub col_map: *mut c_void,
    pub tid_min: u64,
    pub tid_max: u64,
    pub dv_current: core::cell::Cell<bool>,
    pub _pad4: [u8; 3],
    pub dv_blk: core::cell::Cell<u32>,
    pub dv_gen: core::cell::Cell<u64>,
    pub dv_len: core::cell::Cell<u32>,
    pub _pad5: u32,
    pub dv: core::cell::Cell<*mut CDv>,
    pub dv_cov_bits: core::cell::Cell<*mut u64>,
    pub dv_cov_nwords: core::cell::Cell<u32>,
    pub dv_cov_len: core::cell::Cell<u32>,
    pub dv_cov_gen: core::cell::Cell<u64>,
    pub dv_cov_blk: core::cell::Cell<u32>,
    pub dv_cov_valid: core::cell::Cell<bool>,
    pub _pad6: [u8; 3],
    exc: *mut CVariantExcSummary,
    nexc: c_int,
    exc_read: bool,
    pub _pad7: [u8; 3],
    pub exc_class: *mut c_void,
    range_zones: *const CRangeZone,
    nrange_zones: c_int,
    range_zones_read: bool,
    pub _pad8: [u8; 3],
    pub zones: *mut *mut c_void,
    pub point: *mut c_void,
    pub point_read: bool,
    pub _pad9: [u8; 7],
    pub tdir: *mut c_void,
    pub tdir_denied: bool,
    pub _pad10: [u8; 7],
    pub rescan: *mut c_void,
    pub r#dyn: *mut c_void,
    pub dyn_read: bool,
    pub _pad11: [u8; 7],
    pub daymask: *mut c_void,
    pub daymask_read: bool,
    pub _pad12: [u8; 7],
}

#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftF2PartPin);

#[cfg(feature = "host-pg")]
struct PinMetadata<'a> {
    header: Option<&'a CPartHeaderData>,
    granules: &'a [CGranuleDesc],
    exceptions: Option<&'a [CVariantExcSummary]>,
    range_zones: Option<&'a [CRangeZone]>,
}

#[cfg(feature = "host-pg")]
impl CSiftF2PartPin {
    /// # Safety
    /// The part and directory belong to this pin's context. The header and directory stay
    /// initialized and immutable until the last holder releases the pin.
    pub fn set_part(&mut self, part: &mut CSiftPart, directory: &[CGranuleDesc]) -> Result<(), SiftError> {
        if directory.len() != part.hdr().ngranules as usize {
            return Err(SiftError::invariant("granule directory length differs from part header"));
        }
        self.part = part;
        self.gdir = if directory.is_empty() { core::ptr::null_mut() } else { directory.as_ptr().cast_mut() };
        Ok(())
    }

    pub const fn part_ptr(&self) -> *mut CSiftPart {
        self.part
    }

    pub const fn gdir_ptr(&self) -> *mut CGranuleDesc {
        self.gdir
    }

    #[inline]
    fn metadata(&self) -> PinMetadata<'_> {
        // SAFETY: set_part publishes the immutable header and matching directory together.
        // Each optional section is initialized in the pin context before its read flag is set.
        unsafe {
            let header = (!self.part.is_null()).then(|| &(*self.part).hdr);
            PinMetadata {
                header,
                granules: header.map_or(&[], |h| opt_slice(self.gdir, h.ngranules as usize)),
                exceptions: self.exc_read.then(|| sift_pg_base::view::slice_i32(self.exc, self.nexc)),
                range_zones: self
                    .range_zones_read
                    .then(|| sift_pg_base::view::slice_i32(self.range_zones, self.nrange_zones)),
            }
        }
    }

    pub fn header(&self) -> Option<&CPartHeaderData> {
        self.metadata().header
    }

    pub fn granules(&self) -> &[CGranuleDesc] {
        self.metadata().granules
    }

    pub fn exceptions(&self) -> Option<&[CVariantExcSummary]> {
        self.metadata().exceptions
    }

    /// # Safety
    /// The entries must remain immutable in the pin context for its lifetime.
    pub fn set_exceptions(&mut self, entries: &[CVariantExcSummary]) {
        self.exc = if entries.is_empty() { core::ptr::null_mut() } else { entries.as_ptr().cast_mut() };
        self.nexc = entries.len() as c_int;
        self.exc_read = true;
    }

    pub fn range_zones(&self) -> Option<&[CRangeZone]> {
        self.metadata().range_zones
    }

    /// # Safety
    /// The entries must remain immutable in the pin context for its lifetime.
    pub fn set_range_zones(&mut self, entries: &[CRangeZone]) {
        self.range_zones = if entries.is_empty() { core::ptr::null() } else { entries.as_ptr() };
        self.nrange_zones = entries.len() as c_int;
        self.range_zones_read = true;
    }
}

#[cfg(feature = "host-pg")]
#[derive(Clone, Copy, Debug)]
pub struct OpenPart<'a> {
    raw: core::ptr::NonNull<CSiftPart>,
    borrow: core::marker::PhantomData<&'a CSiftPart>,
}

#[cfg(feature = "host-pg")]
impl<'a> OpenPart<'a> {
    /// # Safety
    /// The part and its arrays stay open for 'a. Its caches may change through the original pointer.
    pub const fn from_non_null(raw: core::ptr::NonNull<CSiftPart>) -> Self {
        Self { raw, borrow: core::marker::PhantomData }
    }

    pub unsafe fn borrow(part: *const CSiftPart) -> Result<Self, SiftError> {
        let raw = core::ptr::NonNull::new(part.cast_mut())
            .ok_or_else(|| SiftError::corrupt_index("The part is not open."))?;
        Ok(Self { raw, borrow: core::marker::PhantomData })
    }

    pub const fn raw(self) -> core::ptr::NonNull<CSiftPart> {
        self.raw
    }

    pub fn ncols(self) -> usize {
        usize::from(unsafe { self.raw.as_ref() }.hdr().ncols)
    }
}

#[cfg(feature = "host-pg")]
#[derive(Clone, Copy, Debug)]
pub struct PartReader<'a> {
    pub rel: &'a sift_abi::HostRel,
    pub part: OpenPart<'a>,
}

#[cfg(feature = "host-pg")]
impl<'a> PartReader<'a> {
    /// # Safety
    /// The relation and the part must stay open for 'a, as required by OpenPart::borrow.
    pub unsafe fn borrow(rel: &'a sift_abi::HostRel, part: *const CSiftPart) -> Result<Self, SiftError> {
        Ok(Self { rel, part: unsafe { OpenPart::borrow(part)? } })
    }
}

#[cfg(feature = "host-pg")]
#[derive(Clone, Copy, Debug)]
pub struct GranuleReader<'a> {
    pub reader: PartReader<'a>,
    pub dir: &'a [CGranuleDesc],
}

#[cfg(feature = "host-pg")]
impl<'a> GranuleReader<'a> {
    /// # Safety
    /// The open part and its complete directory stay live for 'a.
    pub unsafe fn borrow(
        rel: &'a sift_abi::HostRel,
        part: *const CSiftPart,
        dir: *const CGranuleDesc,
    ) -> Result<Self, SiftError> {
        unsafe {
            let reader = PartReader::borrow(rel, part)?;
            let n = reader.part.raw().as_ref().hdr().ngranules;
            let dir = sift_pg_base::guard::opt_slice(dir, n as usize);
            Ok(Self { reader, dir })
        }
    }
}
