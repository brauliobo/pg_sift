//! Shared C-ABI mirrors and arena-safe hooks for `src/col/granule/*` cutovers.

use core::ffi::{c_char, c_int, c_void};
pub use sift_abi::format::{SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CColIn, CDictEnc, CPartBuf};

pub const SIFT_GRANULE_MAGIC: u32 = 1_196_576_306;
pub const SIFT_COL_TID_IDX: c_int = 0;
pub const SIFT_FRAME_ROWS: u32 = 256;
pub const SIFT_FSST_CHECKPOINT_ROWS: u32 = 256;
pub const SIFT_FSST_CHECKPOINT_MAGIC: u32 = 1_179_861_840;
pub const SIFT_FSST_SLACK: u64 = 8;
pub const SIFT_COL_PAD: usize = 64;
pub const SIFT_ENC_MASK: u16 = 0xFF;
pub const SIFT_ENC_PART_DICT: u16 = 512;
pub const SIFT_ENC_FRAMED: u16 = 32768;

pub const SIFT_CENC_DICT_CODE: u16 = 5;
pub const SIFT_CENC_ALL_NULL: u16 = 9;
pub const SIFT_CENC_STR_FSST: u16 = 21;
pub const SIFT_CENC_STR_BLOCK: u16 = 22;
pub const SIFT_CENC_FIXED16: u16 = 23;
pub const SIFT_CENC_STR_PROMO: u16 = 26;

pub const SIFT_DICT_KIND_STR: c_int = 0;
pub const SIFT_DICT_KIND_FSST: c_int = 1;
pub const SIFT_DICT_KIND_ZSTD: c_int = 2;

pub const SIFT_CHUNK_ALL_VALID: u16 = 1;
pub const SIFT_CHUNK_HAS_KINDS: u16 = 4;
pub const SIFT_CHUNK_COMPRESSED: u16 = 8;
pub const SIFT_CHUNK_HAS_OVERFLOW: u16 = 16;
pub const SIFT_CHUNK_ELEMS: u16 = 32;
pub const SIFT_CHUNK_GROUP_SHIFT: u16 = 6;
pub const SIFT_CHUNK_GROUP_MAX: c_int = 1023;
pub const SIFT_CHUNK_WIDE_STR_MIN: u64 = 1_069_481_729;
pub const SIFT_CHUNK_OWN_RAW: u8 = 1;

pub const SIFT_EXC_MASKED: u16 = 1;
pub const SIFT_EXC_KINDS_PACKED: u16 = 2;

pub const SIFT_GDESC_ALL_FROZEN: u16 = 1;
pub const SIFT_GDESC_HAS_NULLS: u16 = 4;

pub const SIFT_PROMO_NONE: u8 = 0;
pub const SIFT_PROMO_BOOL: u8 = 1;
pub const SIFT_PROMO_INT64: u8 = 2;
pub const SIFT_PROMO_NUM64: u8 = 3;
pub const SIFT_PROMO_DATE: u8 = 5;
pub const SIFT_PROMO_TIMESTAMPTZ: u8 = 6;
pub const SIFT_PROMO_FLOAT64: u8 = 7;
pub const SIFT_PROMO_PREFIX_INT: u8 = 8;
pub const SIFT_PROMO_FLAG_TS_Z_SUFFIX: u8 = 8;
pub const SIFT_PROMO_FLAG_TS_T_SEP: u8 = 16;
pub const SIFT_PROMO_PREFIX_MAX: usize = 31;
pub const SIFT_PROMO_PREFIX_DIGITS: usize = 18;

pub const SIFT_CFILT_ALL_TRUE: c_int = 1;
pub const SIFT_CFILT_BITS: c_int = 2;
pub const SIFT_CFILT_UNSUPPORTED: c_int = 3;
pub const SIFT_CFILT_DENSE_WORDS: usize = 136;

pub const SIFT_FSST_SIZE: usize = 7176;

pub use sift_abi::ffi::CStringInfoData;

/// C-ABI mirror of `SiftChunkRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}

/// C-ABI mirror of `SiftGranuleHeader` (16 bytes before flexible `chunks[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleHeader {
    pub magic: u32,
    pub nrows: u16,
    pub nchunks: u16,
    pub _pad: [u32; 2],
}

pub type CLoadDictFn = Option<
    unsafe extern "C" fn(
        rel: *mut c_void,
        part: *const c_void,
        col: c_int,
        kind: c_int,
    ) -> *const CGranulePartDict,
>;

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
    pub _tail: *const c_void,
}

/// C-ABI mirror of `SiftPartDicts` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartDicts {
    pub n: c_int,
    pub _pad: u32,
    pub d: *const CGranulePartDict,
    pub _tail: *const c_void,
}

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
    pub dict_rel: *mut c_void,
    pub dict_part: *const c_void,
    pub load_dict: CLoadDictFn,
}

/// C-ABI mirror of `SiftExcHeader` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CExcHeader {
    pub n_entries: u16,
    pub flags: u16,
    pub payload_bytes: u32,
}

/// C-ABI mirror of `SiftVariantExcEntry` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVariantExcEntry {
    pub row_idx: u16,
    pub _b2: u8,
    pub reserved: u8,
    pub payload_off: u32,
}

/// C-ABI mirror of `SiftChunk` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// C-ABI mirror of `SiftGranuleDict` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleDict {
    pub n: u32,
    pub _pad0: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub part: bool,
    pub _pad1: [u8; 7],
    pub gcx_gen: u64,
}

/// C-ABI mirror of `SiftStrCell` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrCell {
    pub p: *const c_char,
    pub len: u32,
    pub isnull: bool,
    pub _pad: [u8; 3],
}

/// C-ABI mirror of `SiftFrameRef` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFrameRef {
    pub frame: u32,
    pub row: u16,
    pub _pad: u16,
}

/// C-ABI mirror of `SiftGranuleIn` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
    pub part_cdict: *const *const c_void,
    pub framed: bool,
    pub framed_large: bool,
    pub _pad2: [u8; 6],
}

/// C-ABI mirror of `SiftChunkOpts` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CChunkOpts {
    pub tier: c_int,
    pub alg: c_int,
    pub dict: *const CDictEnc,
    pub fsst: *const c_void,
    pub cdict: *const c_void,
    pub framed: bool,
    pub framed_large: bool,
    pub _pad: [u8; 6],
}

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

/// C-ABI mirror of `SiftColPromo` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPromoSpec {
    pub col: u16,
    pub kind: u8,
    pub flags: u8,
    pub param: u8,
    pub orig_tag: u8,
    pub _pad: u16,
}

/// C-ABI mirror of `SiftPromoPrefix` (34 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPromoPrefix {
    pub plen: u8,
    pub min_digits: u8,
    pub prefix: [u8; 32],
}

/// C-ABI mirror of `SiftZone` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftExcReader` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

const _: () = assert!(core::mem::size_of::<CStringInfoData>() == 24);
const _: () = assert!(core::mem::size_of::<CChunkRef>() == 16);
const _: () = assert!(core::mem::size_of::<CGranuleHeader>() == 16);
const _: () = assert!(core::mem::size_of::<CGranulePartDict>() == 40);
const _: () = assert!(core::mem::size_of::<CPartDicts>() == 24);
const _: () = assert!(core::mem::size_of::<CGranuleView>() == 64);
const _: () = assert!(core::mem::size_of::<CChunk>() == 88);
const _: () = assert!(core::mem::size_of::<CGranuleDict>() == 40);
const _: () = assert!(core::mem::size_of::<CStrCell>() == 16);
const _: () = assert!(core::mem::size_of::<CFrameRef>() == 8);
const _: () = assert!(core::mem::size_of::<CGranuleIn>() == 96);
const _: () = assert!(core::mem::size_of::<CChunkOpts>() == 40);
const _: () = assert!(core::mem::size_of::<CFsstChunk>() == 80);
const _: () = assert!(core::mem::size_of::<CPromoSpec>() == 8);
const _: () = assert!(core::mem::size_of::<CPromoPrefix>() == 34);
const _: () = assert!(core::mem::size_of::<CZone>() == 24);
const _: () = assert!(core::mem::size_of::<CExcReader>() == 128);

#[inline]
pub(crate) const fn maxalign64(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
pub(crate) const fn cc_cap32(n: usize) -> usize {
    n + 16
}

#[inline]
pub(crate) unsafe fn chunk_row_valid(c: &CChunk, row: c_int) -> bool {
    if c.validity.is_null() {
        return c.nnonnull > 0;
    }
    let r = row as usize;
    // SAFETY: `c.validity` holds `(c.nrows + 7) / 8` bytes.
    let b = unsafe { *c.validity.add(r >> 3) };
    ((b >> (r & 7)) & 1) != 0
}

#[inline]
pub(crate) const fn exc_block_len(h: CExcHeader) -> u64 {
    let pay = maxalign64(h.payload_bytes as u64);
    if (h.flags & SIFT_EXC_KINDS_PACKED) != 0 {
        8 + pay
    } else {
        let mask_bytes = if (h.flags & SIFT_EXC_MASKED) != 0 {
            ((8192 / 64) * 8) as u64
        } else {
            0
        };
        let ent_bytes = ((h.n_entries as u64) + 1) * 8;
        8 + mask_bytes + ent_bytes + pay
    }
}

#[inline]
pub(crate) unsafe fn exc_entries(h: *const CExcHeader) -> *const CVariantExcEntry {
    // SAFETY: `h` points to a valid `SiftExcHeader` followed by optional 1024-byte mask and entries.
    let flags = unsafe { (*h).flags };
    let off = if (flags & SIFT_EXC_MASKED) != 0 {
        8 + 1024
    } else {
        8
    };
    // SAFETY: caller guarantees exception block fits in chunk.
    unsafe { h.cast::<u8>().add(off).cast::<CVariantExcEntry>() }
}

unsafe extern "C" {
    pub fn sift_f2d_scope_alloc(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut c_void;
    pub fn sift_f2d_scope_alloc_huge(bytes: usize, err: *mut SiftErrBuf) -> *mut c_void;
    pub fn sift_f2d_scope_free(ptr: *mut c_void);
    pub fn sift_f2d_gran_sb_init(s: *mut CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_f2d_gran_sb_append(
        s: *mut CStringInfoData,
        data: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_sb_spaces(
        s: *mut CStringInfoData,
        n: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_sb_pad8(s: *mut CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_f2d_gran_part_buf_reset(b: *mut CPartBuf);
    pub fn sift_f2d_gran_part_buf_zero(
        b: *mut CPartBuf,
        n: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_part_buf_pad8(b: *mut CPartBuf, err: *mut SiftErrBuf) -> SiftStatus;

    pub fn sift_chunk_validity_len(ref_: *const CChunkRef, nrows: c_int) -> u32;
    pub fn sift_f2d_gran_chunk_tids_head_try(
        c: *const CChunk,
        nrows: c_int,
        w: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_chunk_put_tids_try(
        body: *mut CStringInfoData,
        tids: *const u64,
        n: c_int,
        ref_: *mut CChunkRef,
        opt: *const CChunkOpts,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_f2d_gran_cc_min_max(cc: *const c_void, min_out: *mut i64, max_out: *mut i64);
    pub fn sift_f2d_gran_cc_decode_try(
        cc: *const c_void,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_u32_try(
        cc: *const c_void,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_range_try(
        cc: *const c_void,
        from: u32,
        cnt: u32,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_sel_try(
        cc: *const c_void,
        idx: *const u32,
        m: u32,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_strs_dict_try(
        blob: *const u8,
        len: u32,
        cnt: c_int,
        off: *mut *mut u32,
        bytes: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_strs_bytes_try(
        blob: *const u8,
        len: u32,
        cnt: c_int,
        out_bytes: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_strs_into_try(
        blob: *const u8,
        len: u32,
        cnt: c_int,
        off: *mut u32,
        dst: *mut c_char,
        cap: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_bss_encode_f8(vals: *const f64, cnt: u32, planes: *mut u8);
    pub fn sift_f2d_gran_bss_decode_f8(planes: *const u8, cnt: u32, lo: u32, n: u32, out: *mut f64);
    pub fn sift_f2d_gran_double_shortest(v: f64, out: *mut c_char) -> c_int;
    pub fn sift_prefix_derive(col: *const CColIn, n: c_int, px: *mut CPromoPrefix) -> bool;
    pub fn sift_promo_prefix_infer(
        col: *const CColIn,
        n: c_int,
        dict: *const CDictEnc,
        out: *mut CPromoSpec,
    ) -> bool;
    pub fn sift_f2d_gran_prefix_put_head_try(
        s: *mut CStringInfoData,
        px: *const CPromoPrefix,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_prefix_get_head_try(
        b: *const c_char,
        end: *const c_char,
        px: *mut CPromoPrefix,
        consumed: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_part_dict_load_fn() -> CLoadDictFn;
    pub fn sift_f2d_gran_part_dicts_of(part: *const c_void) -> *const CPartDicts;
    pub fn sift_f2d_gran_xid_to_fxid(xid: u32) -> u64;
    pub fn sift_f2d_gran_range_zone_types(rel: *mut c_void, rows: *const c_void) -> *mut u32;
    pub fn sift_f2d_gran_col_range_span(image: *const u64, lo: *mut i64, hi: *mut i64) -> bool;
    pub fn sift_f2d_gran_dict_stat_code_u32();
    pub fn sift_f2d_gran_cfilt_framed_begin();
    pub fn sift_f2d_gran_cfilt_framed_end();
    pub fn sift_f2d_gran_cfilt_blocks_skipped();
    pub fn sift_f2d_gran_part_desc_crc(rec: *const u8, hdrlen: usize) -> u32;
}

pub use crate::core_runtime::codec_bridge_ffi::sift_cc_close;

/// Direct Rust forwarders to `sift-ffi` exports (avoids self-FFI `extern "C"`).
///
/// # Safety
/// Callers uphold the target function's C-ABI pointer invariants.
#[inline]
pub unsafe fn sift_chunk_close(c: *mut CChunk) {
    unsafe { crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_chunk_close(c.cast()) }
}

/// # Safety
/// Caller upholds `sift_chunk_release_strs` invariants.
#[inline]
pub unsafe fn sift_chunk_release_strs(c: *mut CChunk) {
    unsafe { crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_chunk_release_strs(c.cast()) }
}

/// # Safety
/// Caller upholds `sift_chunk_rank` invariants.
#[inline]
pub unsafe fn sift_chunk_rank(c: *const CChunk, row: c_int) -> c_int {
    unsafe { crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_chunk_rank(c.cast(), row) }
}

/// # Safety
/// Caller upholds `sift_chunk_rank_advance` invariants.
#[inline]
pub unsafe fn sift_chunk_rank_advance(
    c: *const CChunk,
    word: *mut c_int,
    rank: *mut c_int,
    row: c_int,
) -> c_int {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_chunk_rank_advance(
            c.cast(),
            word,
            rank,
            row,
        )
    }
}

/// # Safety
/// Caller upholds `sift_chunk_payload` invariants.
#[inline]
pub unsafe fn sift_chunk_payload(col: *const CColIn, n: c_int) -> u64 {
    unsafe { crate::r3_f2_gp_ffi::granule_enc_str_ffi::dict::sift_chunk_payload(col.cast(), n) }
}

/// # Safety
/// Caller upholds `sift_fsst_read_table` invariants.
#[inline]
pub unsafe fn sift_fsst_read_table(t: *mut c_void, body: *const u8, avail: u32) -> u32 {
    unsafe { crate::codec::sift_fsst_read_table(t.cast(), body, avail) }
}

/// # Safety
/// Caller upholds `sift_fsst_decode_strs` invariants.
#[inline]
pub unsafe fn sift_fsst_decode_strs(
    t: *const c_void,
    coded: *const u8,
    off: *const u32,
    n: u32,
    out: *mut u8,
    cap: u64,
    outoff: *mut u32,
) -> bool {
    unsafe { crate::codec::sift_fsst_decode_strs(t.cast(), coded, off, n, out, cap, outoff) }
}

/// # Safety
/// Caller upholds `sift_prefix_typed` invariants.
#[inline]
pub unsafe fn sift_prefix_typed(
    px: *const CPromoPrefix,
    s: *const c_char,
    len: u32,
    tag: u8,
    v: *mut i64,
) -> bool {
    unsafe {
        crate::flip3_f2_storage::granule_promo_ffi::sift_prefix_typed(px.cast(), s, len, tag, v)
    }
}

/// # Safety
/// Caller upholds `sift_prefix_format` invariants.
#[inline]
pub unsafe fn sift_prefix_format(px: *const CPromoPrefix, v: i64, out: *mut c_char) -> u32 {
    unsafe { crate::flip3_f2_storage::granule_promo_ffi::sift_prefix_format(px.cast(), v, out) }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_open_try(
    v: *const CGranuleView,
    idx: c_int,
    c: *mut CChunk,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_open(
            v.cast(),
            idx,
            c.cast(),
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_dict_try(
    c: *const CChunk,
    d: *mut CGranuleDict,
    codes: *mut *const c_char,
    codes_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_dict(
            c.cast(),
            d.cast(),
            codes,
            codes_len,
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_ints_try(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_ints(
            c.cast(),
            k0,
            k1,
            out,
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_ints_sel_try(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_ints_sel(
            c.cast(),
            idx,
            m,
            out,
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_f8_try(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_f8(c.cast(), k0, k1, out, err)
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_f8_sel_try(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_f8_sel(
            c.cast(),
            idx,
            m,
            out,
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_strs_try(
    c: *mut CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_strs_own(
            c.cast(),
            k0,
            k1,
            p,
            len,
            core::ptr::null_mut(),
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_str_one_try(
    c: *mut CChunk,
    k: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_str_one(
            c.cast(),
            k,
            p,
            len,
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_fixed16_sel_try(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_fixed16_sel(
            c.cast(),
            idx,
            m,
            p,
            len,
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_put_try(
    body: *mut CStringInfoData,
    col: *const CColIn,
    n: c_int,
    ref_: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_enc_ffi::f8::sift_r3_chunk_put(
            body.cast(),
            col.cast(),
            n,
            ref_.cast(),
            opt.cast(),
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_put_int_try(
    body: *mut CStringInfoData,
    col: *const CColIn,
    n: c_int,
    nn: c_int,
    ref_: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_enc_ffi::f8::sift_r3_chunk_put_int(
            body.cast(),
            col.cast(),
            n,
            nn,
            ref_.cast(),
            opt.cast(),
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_chunk_put_spliced_try(
    body: *mut CPartBuf,
    col: *const CColIn,
    n: c_int,
    ref_: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_enc_str_ffi::dict::sift_r3_chunk_put_spliced(
            body.cast(),
            col.cast(),
            n,
            ref_.cast(),
            opt.cast(),
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_cc_blob_open_try(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    out_cc: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_cc_blob_open(
            p,
            avail,
            nvals,
            core::ptr::null_mut(),
            out_cc,
            err,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime invariants.
#[inline]
pub unsafe fn sift_f2d_gran_cc_blob_ints_try(
    p: *const c_char,
    avail: u32,
    cnt: c_int,
    lo: c_int,
    hi: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_cc_blob_ints(
            p, avail, cnt as u32, lo, hi, out, err,
        )
    }
}
