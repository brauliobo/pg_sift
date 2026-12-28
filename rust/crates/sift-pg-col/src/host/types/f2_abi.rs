#[cfg(feature = "host-pg")]
use super::{CDv, CVariantExcEntry};
#[cfg(feature = "host-pg")]
use crate::abi::sift_types::SiftChunkRef as CChunkRef;
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::{CRelFileLocator, CSiftExtent as CExtent};
#[cfg(feature = "host-pg")]
use sift_shred::dyn_jsonb::{DynStats, DynZone};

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
/// C-ABI mirror of `SiftColPromo` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColPromo {
    pub col: u16,
    pub kind: u8,
    pub _b3: u8,
    pub _b4: u8,
    pub orig_tag: u8,
    pub _tail: u16,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftGranuleDesc` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleDesc {
    pub data_off: u64,
    pub data_len: u32,
    pub nrows: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub single_cmin: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub tid_min: u64,
    pub tid_max: u64,
    pub row_base: u64,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CGranuleDesc);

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
    pub level: u16,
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
/// C-ABI mirror of `SiftRangeZone` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRangeZone {
    pub granule: u32,
    pub col: i32,
    pub type_oid: u32,
    pub nvalues: u32,
    pub min: [i64; 2],
    pub max: [i64; 2],
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRowVer {
    pub xmin: u32,
    pub cmin: u32,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSecDirEntry {
    pub tag: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub off: u64,
    pub len: u64,
}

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
/// C-ABI mirror of `SiftFrameRef` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFrameRef {
    pub frame: u32,
    pub row: u16,
    pub _pad: u16,
}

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
/// C-ABI mirror of `SiftGranuleHeader` (16 bytes before flexible `chunks[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleHeader {
    pub magic: u32,
    pub nrows: u16,
    pub nchunks: u16,
    pub _pad: [u32; 2],
}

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
/// C-ABI mirror of `SiftPromoPrefix` (34 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPromoPrefix {
    pub plen: u8,
    pub min_digits: u8,
    pub prefix: [u8; 32],
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftDynStats` in `src/col/f2/dyn.h` (56 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDynStats {
    pub nrows: u32,
    pub ngranules: u32,
    pub n_distinct_keys: u32,
    pub n_subcols: u32,
    pub raw_input_bytes: u64,
    pub subcol_bytes: u64,
    pub residual_bytes: u64,
    pub blob_bytes: u64,
    pub mixed_type_subcols: u32,
    pub blob_values: u32,
}

#[cfg(feature = "host-pg")]
impl From<DynStats> for CSiftDynStats {
    fn from(s: DynStats) -> Self {
        Self {
            nrows: s.nrows,
            ngranules: s.ngranules,
            n_distinct_keys: s.n_distinct_keys,
            n_subcols: s.n_subcols,
            raw_input_bytes: s.raw_input_bytes,
            subcol_bytes: s.subcol_bytes,
            residual_bytes: s.residual_bytes,
            blob_bytes: s.blob_bytes,
            mixed_type_subcols: s.mixed_type_subcols,
            blob_values: s.blob_values,
        }
    }
}

/// C-ABI mirror of `SiftDynZone` in `src/col/f2/dyn.h` (80 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDynZone {
    pub imin: i64,
    pub imax: i64,
    pub fmin: f64,
    pub fmax: f64,
    pub bloom: u64,
    pub str_min_len: u32,
    pub str_max_len: u32,
    pub n_present: u32,
    pub n_null: u32,
    pub n_int: u32,
    pub n_float: u32,
    pub n_str: u32,
    pub n_blob: u32,
    pub type_mask: u16,
    pub flags: u16,
    pub pad: u32,
}

#[cfg(feature = "host-pg")]
impl From<&DynZone> for CSiftDynZone {
    fn from(z: &DynZone) -> Self {
        Self {
            imin: z.imin,
            imax: z.imax,
            fmin: z.fmin,
            fmax: z.fmax,
            bloom: z.bloom,
            str_min_len: z.str_min_len,
            str_max_len: z.str_max_len,
            n_present: z.n_present,
            n_null: z.n_null,
            n_int: z.n_int,
            n_float: z.n_float,
            n_str: z.n_str,
            n_blob: z.n_blob,
            type_mask: z.type_mask,
            flags: z.flags,
            pad: z.pad,
        }
    }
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
/// C-ABI mirror of `SiftPart` (`src/col/f2/meta.h`, 264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPart {
    pub hdr: CPartHeaderData,
    pub pin: *mut CSiftF2PartPin,
    pub secdir: *mut CSecDirEntry,
    pub extents: *mut CExtent,
    pub pagestart: *mut u64,
    pub header_blk: u32,
    pub _pad0: u32,
    pub extlist_pages: *mut u32,
    pub nextlist_pages: c_int,
    pub _pad1: u32,
    pub inline_payload: *mut c_char,
    pub inline_len: u32,
    pub is_packed: bool,
    pub pack_slot: u8,
    pub _pad2: u16,
    pub remote: *mut c_void,
    pub wide: *mut c_void,
    pub dicts: *mut c_void,
    pub key_marks: *mut c_void,
    pub key_marks_read: bool,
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

pub const SIFT_IOS_SELECTIVE: c_int = 2;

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
        Self {
            v_bits: val as u64,
            len: 0,
            _pad: 0,
            _rest: rest,
        }
    }

    #[inline]
    pub fn from_str_ptr(p: *const c_char, len: u32, isnull: bool) -> Self {
        let mut rest = [0u8; 32];
        rest[8] = u8::from(isnull);
        Self {
            v_bits: p as usize as u64,
            len,
            _pad: 0,
            _rest: rest,
        }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftExcHeader` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CExcHeader {
    pub n_entries: u16,
    pub flags: u16,
    pub payload_bytes: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartHeaderData` (104 bytes).
pub use sift_pg_base::abi::shared_types::CPartHeaderData;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2PartPin` (`src/col/f2/part/ffi.h`, 720 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PartPin {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub refcnt: u32,
    pub stale: bool,
    pub uncached: bool,
    pub _pad1: [u8; 6],
    pub lru_tick: u64,
    pub cx: *mut HostMemCtx,
    pub dv_cx: *mut HostMemCtx,
    pub dv_old: *mut HostMemCtx,
    pub entry: *mut c_void,
    pub gidx: *mut c_void,
    pub xact_node: [*mut c_void; 2],
    pub subid: u32,
    pub on_xact_list: bool,
    pub _pad2: [u8; 3],
    pub ext_holds: c_int,
    pub _pad3: u32,
    pub gone: [*mut c_void; 3],
    pub holds: [*mut c_void; 2],
    pub part: *mut CSiftPart,
    pub desc: CPartDesc,
    pub gdir: *mut CGranuleDesc,
    pub tidx: *mut c_void,
    pub tid_hash: [u32; 4],
    pub col_map: *mut c_void,
    pub tid_min: u64,
    pub tid_max: u64,
    pub dv_current: bool,
    pub _pad4: [u8; 3],
    pub dv_blk: u32,
    pub dv_gen: u64,
    pub dv_len: u32,
    pub _pad5: u32,
    pub dv: *mut CDv,
    pub dv_cov_bits: *mut u64,
    pub dv_cov_nwords: u32,
    pub dv_cov_len: u32,
    pub dv_cov_gen: u64,
    pub dv_cov_blk: u32,
    pub dv_cov_valid: bool,
    pub _pad6: [u8; 3],
    pub exc: *mut CVariantExcSummary,
    pub nexc: c_int,
    pub exc_read: bool,
    pub _pad7: [u8; 3],
    pub exc_class: *mut c_void,
    pub range_zones: *const CRangeZone,
    pub nrange_zones: c_int,
    pub range_zones_read: bool,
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CDvXmaxEntry {
    pub xmax: u32,
    pub cmax: u32,
}

pub const SIFT_MSTATS_JOINT_MAX: usize = 8;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub _pad: u32,
}
