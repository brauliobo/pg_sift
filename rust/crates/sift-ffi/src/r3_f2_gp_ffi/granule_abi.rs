//! Shared C-ABI mirrors and arena/host-safe hooks for (`src/col/granule/*`).

use core::ffi::{c_char, c_int, c_void};
pub use sift_abi::agg::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL,
    SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128,
    SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
pub use sift_abi::col::{
    SIFT_COLOP_ARR_CONTAINS, SIFT_COLOP_ARR_OVERLAP, SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ,
    SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_ICONTAINS, SIFT_COLOP_IEQ, SIFT_COLOP_IIN,
    SIFT_COLOP_IN, SIFT_COLOP_IPREFIX, SIFT_COLOP_ISNULL, SIFT_COLOP_JSON_TYPE,
    SIFT_COLOP_KEY_EXISTS, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTCONTAINS,
    SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX, SIFT_COLOP_SHAPE, SIFT_COLS_F4,
    SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLTAG_ARRAY, SIFT_COLTAG_JNULL,
    SIFT_COLTAG_NONE, SIFT_COLTAG_OBJECT, SIFT_COLTAG_UNKNOWN,
};
pub use sift_abi::format::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD, SIFT_GRANULE_ROWS,
};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CColIn, CColPred, CPartBuf};
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CChunkRef, CExcHeader, CFsstChunk, CGranuleDict, CGranulePartDict, CGranuleView,
    CStringInfoData,
};
use crate::shred::SiftLikeNeedle;
use crate::simd_ffi::agg_kern::SiftStrView;

/// Exact C-ABI mirror of `SiftColDef` (`src/col/api/leaf.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3ColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad1: [u8; 5],
    pub name: *const c_char,
}

/// Exact C-ABI mirror of `SiftDictPredCache` (`src/col/granule/filter.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3DictPredCache {
    pub dict_n: u32,
    pub n_matches: u32,
    pub n_maybe: u32,
    pub min_match: u32,
    pub max_match: u32,
    pub is_contiguous: bool,
    pub is_all: bool,
    pub _pad0: u16,
    pub nwords64: u32,
    pub _pad1: u32,
    pub bits: *mut u64,
    pub maybe_bits: *mut u64,
}

/// Exact C-ABI mirror of `SiftDictEnc` (`src/col/granule/granule.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3DictEnc {
    pub n: u32,
    pub _pad0: u32,
    pub p: *mut *const c_char,
    pub len: *mut u32,
    pub row_codes: *mut u32,
    pub nrows: c_int,
    pub _pad1: c_int,
}

#[inline]
pub(crate) fn col_in_key_leaf(col: &CColIn) -> bool {
    col._pad1 != 0
}

#[inline]
pub(crate) fn col_in_xpay(col: &CColIn) -> *const *const c_char {
    col._res0.cast()
}

#[inline]
pub(crate) fn col_in_xplen(col: &CColIn) -> *const u32 {
    col._res1.cast()
}

#[inline]
pub(crate) fn col_in_promo(col: &CColIn) -> *const c_void {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&col._tail[7..15]);
    usize::from_ne_bytes(raw) as *const c_void
}

#[inline]
pub(crate) fn view_hdr_chunks(v: &CGranuleView) -> *const CChunkRef {
    // SAFETY: `SiftGranuleHeader` is immediately followed by flexible `chunks[]`.
    unsafe { v.hdr.add(1).cast::<CChunkRef>() }
}

#[inline]
pub(crate) fn chunk_zeroed() -> CChunk {
    // SAFETY: all-zero `CChunk` is valid (null pointers, zero ints).
    unsafe { core::mem::zeroed() }
}

#[inline]
pub(crate) fn fsst_chunk_zeroed() -> CFsstChunk {
    // SAFETY: all-zero `CFsstChunk` is valid.
    unsafe { core::mem::zeroed() }
}

#[inline]
pub(crate) fn granule_dict_zeroed() -> CGranuleDict {
    // SAFETY: all-zero `CGranuleDict` is valid.
    unsafe { core::mem::zeroed() }
}

#[inline]
pub(crate) fn like_needle_zeroed() -> SiftLikeNeedle {
    // SAFETY: all-zero `SiftLikeNeedle` is valid before `sift_like_needle_borrow`.
    unsafe { core::mem::zeroed() }
}

#[inline]
pub(crate) fn chunk_raw(c: &CChunk) -> *const c_char {
    c._raw.cast_const().cast::<c_char>()
}

#[inline]
pub(crate) fn chunk_set_raw(c: &mut CChunk, p: *const c_char) {
    c._raw = p.cast_mut().cast();
}

#[inline]
pub(crate) fn chunk_exc_len(c: &CChunk) -> u32 {
    (c._f48 as usize) as u32
}

#[inline]
pub(crate) fn chunk_set_exc_len(c: &mut CChunk, len: u32) {
    c._f48 = (len as usize) as *mut c_void;
}

#[inline]
pub(crate) fn chunk_keyp(c: &CChunk) -> *const CKeyPresentHdr {
    c._f56.cast_const().cast::<CKeyPresentHdr>()
}

#[inline]
pub(crate) fn chunk_set_keyp(c: &mut CChunk, p: *const CKeyPresentHdr) {
    c._f56 = p.cast_mut().cast();
}

#[inline]
pub(crate) fn part_dict_zstd(pd: &CGranulePartDict) -> *const c_void {
    pd._tail
}

pub const SIFT_CHUNK_RAW_MAX: u32 = 1_073_741_815;
pub const SIFT_CHUNK_WIDE_STR_MIN: u64 = 1_069_481_729;
pub const SIFT_DICT_GRANULE_MAX: u32 = 65536;
pub const SIFT_DICT_PART_MAX: u64 = 1 << 20;
pub const SIFT_EXC_SPARSE_MAX: u32 = 511;
pub const SIFT_EXC_MASK_WORDS: usize = 128;
pub const SIFT_EXC_MASK_MIN_ROWS: i32 = 2048;
pub const SIFT_NULL_SPARSE_MAX_DIV: i32 = 16;

pub const SIFT_CHUNK_ALL_VALID: u16 = 1;
pub const SIFT_CHUNK_ALL_NULL: u16 = 2;
pub const SIFT_CHUNK_HAS_KINDS: u16 = 4;
pub const SIFT_CHUNK_COMPRESSED: u16 = 8;
pub const SIFT_CHUNK_HAS_OVERFLOW: u16 = 16;
pub const SIFT_CHUNK_ELEMS: u16 = 32;
pub const SIFT_CHUNK_GROUP_SHIFT: u16 = 6;

pub const SIFT_CHUNK_OWN_RAW: u8 = 1;
pub const SIFT_CHUNK_OWN_VALID: u8 = 2;
pub const SIFT_CHUNK_OWN_EXC: u8 = 4;

pub const SIFT_ENC_MASK: u16 = 0xFF;
pub const SIFT_ENC_NULL_SPARSE: u16 = 256;
pub const SIFT_ENC_PART_DICT: u16 = 512;
pub const SIFT_ENC_NONNULL_SPARSE: u16 = 1024;
pub const SIFT_ENC_KEY_ALL_PRESENT: u16 = 2048;
pub const SIFT_ENC_KEY_ALL_ABSENT: u16 = 4096;
pub const SIFT_ENC_KEY_EQ_VALID: u16 = 8192;
pub const SIFT_ENC_KEY_HAS_MASK: u16 = 16384;
pub const SIFT_ENC_KEY_ANY: u16 = 30720;
pub const SIFT_ENC_FRAMED: u16 = 32768;

pub const SIFT_CENC_INT_FOR: u16 = 2;
pub const SIFT_CENC_INT_DELTA: u16 = 3;
pub const SIFT_CENC_INT_CONST: u16 = 4;
pub const SIFT_CENC_DICT_CODE: u16 = 5;
pub const SIFT_CENC_STR_INLINE: u16 = 6;
pub const SIFT_CENC_FLOAT_RAW: u16 = 7;
pub const SIFT_CENC_LIST_LEN: u16 = 8;
pub const SIFT_CENC_ALL_NULL: u16 = 9;
pub const SIFT_CENC_BOOL_BITS: u16 = 10;
pub const SIFT_CENC_NUM64: u16 = 11;
pub const SIFT_CENC_NUM128: u16 = 12;
pub const SIFT_CENC_UUID16: u16 = 13;
pub const SIFT_CENC_INTERVAL16: u16 = 14;
pub const SIFT_CENC_RLE: u16 = 15;
pub const SIFT_CENC_ALP: u16 = 16;
pub const SIFT_CENC_STR_VIEW: u16 = 18;
pub const SIFT_CENC_FLOAT_BSS: u16 = 20;
pub const SIFT_CENC_STR_FSST: u16 = 21;
pub const SIFT_CENC_STR_BLOCK: u16 = 22;
pub const SIFT_CENC_FIXED16: u16 = 23;
pub const SIFT_CENC_KEY_PRESENT: u16 = 24;
pub const SIFT_CENC_ALP_RD: u16 = 25;
pub const SIFT_CENC_STR_PROMO: u16 = 26;

pub const SIFT_CHINT_AUTO: u8 = 0;
pub const SIFT_CHINT_NUM64: u8 = 1;
pub const SIFT_CHINT_NUM128: u8 = 2;
pub const SIFT_CHINT_UUID: u8 = 3;
pub const SIFT_CHINT_INTERVAL: u8 = 4;
pub const SIFT_CHINT_BOOL: u8 = 5;
pub const SIFT_CHINT_VIEW: u8 = 6;
pub const SIFT_CHINT_LIST: u8 = 7;
pub const SIFT_CHINT_KEY_PRESENT: u8 = 8;
pub const SIFT_CHINT_DOC_PRESENT: u8 = 9;
pub const SIFT_CHINT_F4: u8 = 10;

pub const SIFT_TIER_WARM_L1: i32 = 2;
pub const SIFT_TIER_COLD_L2: i32 = 3;

pub const SIFT_CCM_LAYER: u8 = 2;

pub const SIFT_CCN_CONST: u8 = 1;
pub const SIFT_CCN_FORBIT: u8 = 2;
pub const SIFT_CCN_DELTA: u8 = 4;
pub const SIFT_CCN_RLE: u8 = 5;
pub const SIFT_CCN_ALP: u8 = 7;
pub const SIFT_CCN_WRAP: u8 = 8;

pub const SIFT_CC_INT: i32 = 0;
pub const SIFT_CC_F4: i32 = 1;
pub const SIFT_CC_F8: i32 = 2;

pub const SVAR_JSONB_SCALAR: u8 = 0;
pub const SVAR_JSONB_DOC: u8 = 2;

pub const SIFT_KP_ARRAY16: u16 = 1;
pub const SIFT_KP_NEG_ARRAY16: u16 = 2;
pub const SIFT_KP_BITMAP: u16 = 3;

pub const SIFT_ALP_RD_DICT: usize = 8;
pub const SIFT_ALP_RD_MIN_LEFT: i32 = 8;
pub const SIFT_ALP_RD_MAX_LEFT: i32 = 16;
pub const SIFT_ALPRD_HAS_EXC: u8 = 1;
pub const SIFT_ALPRD_MAX_TZ: u32 = 48;

pub const SIFT_CFILT_ALL_FALSE: c_int = 0;
pub const SIFT_CFILT_ALL_TRUE: c_int = 1;
pub const SIFT_CFILT_BITS: c_int = 2;
pub const SIFT_CFILT_UNSUPPORTED: c_int = 3;
pub const SIFT_CFILT_WORDS: usize = SIFT_GRANULE_ROWS / 64;
pub const SIFT_CFILT_DENSE_WORDS: usize = SIFT_CFILT_WORDS + 8;

pub const SIFT_CF_FALSE: c_int = 0;
pub const SIFT_CF_TRUE: c_int = 1;
pub const SIFT_CFT_SET: c_int = 4;
pub const SIFT_CFT_MEMBER: c_int = 6;

pub const SIFT_CT_NONE: c_int = 0;
pub const SIFT_CT_NONNULL: c_int = 1;
pub const SIFT_CT_RANGE: c_int = 2;
pub const SIFT_CT_NRANGE: c_int = 3;
pub const SIFT_CT_SET: c_int = 7;
pub const SIFT_CT_NSET: c_int = 8;

pub const SIFT_LIKE_YES: c_int = 1;
pub const SIFT_LIKE_MAYBE: c_int = 2;

pub const SIFT_VEC_ALIGN: usize = 64;
pub const SIFT_VEC_PAD: usize = 64;
pub const SIFT_SEL_SLACK: usize = 8;

pub const SIFT_MASK_ALL_ZERO: c_int = 0;
pub const SIFT_MASK_ALL_ONE: c_int = 1;
pub const SIFT_MASK_BITS: c_int = 2;

pub const SIFT_STR_MEMO_MAX: usize = 8;

pub const SIFT_CFSTAT_PACKED_PASSES: c_int = 0;
pub const SIFT_CFSTAT_FULL_DECODED_ARRAYS: c_int = 1;
pub const SIFT_CFSTAT_BLOCKS_TOUCHED: c_int = 2;
pub const SIFT_CFSTAT_BLOCKS_DECODED: c_int = 3;
pub const SIFT_CFSTAT_BLOCKS_SKIPPED: c_int = 4;
pub const SIFT_CFSTAT_EMPTY_MASK_EVALS: c_int = 5;
pub const SIFT_CFSTAT_DICT_RECHECK_EMITTED: c_int = 6;

#[inline]
pub fn tier_is_cold(tier: c_int) -> bool {
    tier >= SIFT_TIER_WARM_L1
}

#[inline]
pub fn cc_cap32(n: u32) -> usize {
    (n as usize).div_ceil(32) * 32 + 16
}

#[inline]
pub fn vec_cell_size(t: c_int) -> usize {
    match t as u32 {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
        SVEC_NUM256 => 32,
        _ => 16,
    }
}

#[inline]
pub fn exc_kind(tag: u8) -> u8 {
    if tag == SIFT_COLTAG_OBJECT || tag == SIFT_COLTAG_ARRAY || tag == SIFT_COLTAG_NONE {
        SVAR_JSONB_DOC
    } else {
        SVAR_JSONB_SCALAR
    }
}

#[inline]
pub fn exc_mask_bytes(flags: u16) -> usize {
    if (flags & 1) != 0 {
        SIFT_EXC_MASK_WORDS * 8
    } else {
        0
    }
}

#[inline]
pub fn exc_block_len(h: &CExcHeader) -> u64 {
    let hdr = core::mem::size_of::<CExcHeader>() as u64;
    if (h.flags & 2) != 0 {
        hdr + crate::r3_f2_gp_ffi::maxalign_u64(h.payload_bytes as u64)
    } else {
        hdr + exc_mask_bytes(h.flags) as u64
            + (h.n_entries as u64 + 1) * core::mem::size_of::<CVariantExcEntry>() as u64
            + crate::r3_f2_gp_ffi::maxalign_u64(h.payload_bytes as u64)
    }
}

/// C-ABI mirror of `SiftCcInfo` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCcInfo {
    pub n: u32,
    pub _pad0: u32,
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub tag: u8,
    pub inner: u8,
    pub _pad1: u16,
    pub bytes: u32,
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftVariantExcEntry` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVariantExcEntry {
    pub row_idx: u16,
    pub kind: u8,
    pub reserved: u8,
    pub payload_off: u32,
}

/// C-ABI mirror of `SiftVariantExcStream` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVariantExcStream {
    pub n_entries: u16,
    pub pad: u16,
    pub payload_bytes: u32,
    pub exc_mask: *const u64,
    pub entries: *const CVariantExcEntry,
    pub payload_buf: *const u8,
}

/// C-ABI mirror of `SiftKeyPresentHdr` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CKeyPresentHdr {
    pub mode: u16,
    pub count: u16,
    pub npresent: u32,
}

/// C-ABI mirror of `SiftAlpRd` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAlpRd {
    pub codes: *const u8,
    pub rights: *const u8,
    pub exc: *const u8,
    pub clen: u64,
    pub rlen: u64,
    pub nn: u32,
    pub n_exc: u32,
    pub nd: c_int,
    pub rb: c_int,
    pub tz: c_int,
    pub dict: [u16; SIFT_ALP_RD_DICT],
    pub _pad: u32,
}

impl Default for CAlpRd {
    fn default() -> Self {
        Self {
            codes: core::ptr::null(),
            rights: core::ptr::null(),
            exc: core::ptr::null(),
            clen: 0,
            rlen: 0,
            nn: 0,
            n_exc: 0,
            nd: 0,
            rb: 0,
            tz: 0,
            dict: [0; SIFT_ALP_RD_DICT],
            _pad: 0,
        }
    }
}

/// C-ABI mirror of `SiftStrOwn` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrOwn {
    pub a: [*mut c_void; 3],
}

impl Default for CStrOwn {
    fn default() -> Self {
        Self {
            a: [core::ptr::null_mut(); 3],
        }
    }
}

/// C-ABI mirror of `SiftChunkSplice` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CChunkSplice {
    pub at: u32,
    pub len: u32,
    pub p: *const c_char,
}

/// C-ABI mirror of `SiftChunkSplices` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CChunkSplices {
    pub v: *mut CChunkSplice,
    pub n: c_int,
    pub _pad: c_int,
    pub bytes: u64,
}

/// C-ABI mirror of `SiftGranVecCursor` (272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranVecCursor {
    pub chunk: CChunk,
    pub vtype: c_int,
    pub _pad0: c_int,
    pub cx: *mut c_void,
    pub open: bool,
    pub prepared: bool,
    pub windowed: bool,
    pub keyp_const: u8,
    pub rank_word: c_int,
    pub rank_sum: c_int,
    pub keyp_idx: u32,
    pub cc: *mut c_void,
    pub dict: CGranuleDict,
    pub dict_ready: bool,
    pub _pad1: [u8; 7],
    pub dict_codes: *mut u32,
    pub alp_all: *mut f64,
    pub str_p: *mut *const c_char,
    pub str_len: *mut u32,
    pub str_own: CStrOwn,
    pub exc: *mut CVariantExcStream,
    pub exc_mask_own: *mut u64,
    pub num: *mut c_void,
    pub batch_p: *mut *const c_char,
    pub batch_len: *mut u32,
}

/// C-ABI mirror of `SiftVec` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVec {
    pub data: *mut c_void,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub vtype: c_int,
    pub scale: i16,
    pub _pad0: [u8; 6],
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
    pub _pad1: u8,
}

/// C-ABI mirror of `SiftArrayLayout` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CArrayLayout {
    pub n_parents: u32,
    pub n_elems: u32,
    pub block_elem_off: *const u32,
    pub lengths: *const u32,
    pub offsets: *const u32,
}

/// C-ABI mirror of `SiftFsstNeedle` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsstNeedle {
    pub enc: *mut u8,
    pub elen: u32,
    pub raw: u32,
}

/// C-ABI mirror of `SiftFsstHashSlot` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CFsstHashSlot {
    pub hash: u32,
    pub idx: u32,
}

/// C-ABI mirror of `SiftFsstPredCache` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsstPredCache {
    pub fsst: *const c_void,
    pub n: c_int,
    pub _pad0: c_int,
    pub needles: *mut CFsstNeedle,
    pub min_elen: u32,
    pub max_elen: u32,
    pub len_mask: u64,
    pub has_long: bool,
    pub _pad1: [u8; 7],
    pub ht: *mut CFsstHashSlot,
    pub ht_mask: u32,
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftCTest` (144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCTest {
    pub kind: c_int,
    pub _pad0: c_int,
    pub lo: i64,
    pub hi: i64,
    pub set: *const i64,
    pub nset: u32,
    pub chain: bool,
    pub _pad1: [u8; 3],
    pub chain_c: u64,
    pub chain_flip: u64,
    pub chain_bmin: u64,
    pub chain_bmax: u64,
    pub lut: *const u64,
    pub lutbits: u32,
    pub _pad2: u32,
    pub fold: [u64; 4],
    pub fold_valid: bool,
    pub _pad3: [u8; 7],
    pub pred: *const CColPred,
    pub strset: *const c_void,
}

/// C-ABI mirror of `SiftCfiltPred` (192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCfiltPred {
    pub def: *const CR3ColDef,
    pub pred: *const CColPred,
    pub nulltest: bool,
    pub key_exists: bool,
    pub numeric: bool,
    pub _pad0: [u8; 5],
    pub ct: CCTest,
    pub str_flag: bool,
    pub utf8_ic: bool,
    pub _pad1: [u8; 6],
    pub part: *const CR3DictPredCache,
    pub fsst_part: *const CFsstPredCache,
}

/// C-ABI mirror of `SiftCfTest` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCfTest {
    pub kind: c_int,
    pub _pad0: c_int,
    pub lo: i64,
    pub hi: i64,
    pub set: *const i64,
    pub nset: u32,
    pub _pad1: u32,
    pub member: *const u64,
    pub nmember: u32,
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftStrMemoEnt` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrMemoEnt {
    pub rec: *const c_char,
    pub col: c_int,
    pub _pad0: c_int,
    pub offs: *const u32,
    pub bytes: *const c_char,
    pub live: *const u64,
}

/// C-ABI mirror of `SiftStrMemo` (336 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrMemo {
    pub cx: *mut c_void,
    pub n: c_int,
    pub _pad0: c_int,
    pub e: [CStrMemoEnt; SIFT_STR_MEMO_MAX],
}

/// C-ABI mirror of `SiftArena` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CArena {
    pub base: *mut u8,
    pub cap: usize,
    pub used: usize,
    pub high_water: usize,
}

/// C-ABI mirror of `SiftErr` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CArenaErr {
    pub code: c_int,
    pub arg0: u32,
    pub arg1: u32,
    pub _pad0: u32,
    pub hint: *const c_char,
    pub msg: [c_char; 96],
}

/// C-ABI mirror of `SiftScope` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CArenaScope {
    pub arena: *mut CArena,
    pub err: *mut CArenaErr,
    pub prev: *mut CArenaScope,
    pub jmp: *mut c_void,
}

pub use crate::f2d_storage_ffi::stor_pg::sift_r3_cf_cc_note;
unsafe extern "C" {

    pub fn sift_r3_arena_scoped() -> bool;
    pub fn sift_r3_arena_enter(sc: *mut CArenaScope, a: *mut CArena, err: *mut CArenaErr);
    pub fn sift_r3_arena_leave(sc: *mut CArenaScope);
    pub fn sift_r3_arena_fill_err(err: *mut CArenaErr, st: SiftStatus, eb: *const SiftErrBuf);
    pub fn sift_r3_sb_char(s: *mut CStringInfoData, ch: c_char, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn sift_r3_part_buf_append(
        b: *mut CPartBuf,
        data: *const c_void,
        len: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_alloc_aligned(bytes: usize, align: usize, err: *mut SiftErrBuf) -> *mut c_void;
    pub fn sift_r3_memo_owns(m: *const CStrMemo, p: *const c_void) -> bool;
    pub fn sift_r3_mask_to_sel16(out: *mut u16, words: *const u64, n: u16) -> u16;
    pub fn sift_r3_bytes_to_bits(flags: *const u8, n: u32, invert: bool, out: *mut u8);
    pub fn sift_r3_count_nonzero_u8(flags: *const u8, n: u32) -> u32;
    pub fn sift_r3_cc_open_rows_try(
        blob: *const u8,
        len: usize,
        nrows: u32,
        out_cc: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_cc_decode_strs_dict_try(
        blob: *const u8,
        len: usize,
        n: u32,
        ddict: *const c_void,
        off: *mut *mut u32,
        bytes: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_granule_part_dict_try(
        v: *const CGranuleView,
        col: c_int,
        kind: c_int,
        out_pd: *mut *const CGranulePartDict,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_ctype_is_c(collid: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_f2_icontains_utf8_try(
        collid: u32,
        nd: *const SiftLikeNeedle,
        s: *const c_char,
        len: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_f2_str_verdict_try(
        p: *const CColPred,
        s: *const c_char,
        len: u32,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_f2_str_pred_try(
        p: *const CColPred,
        s: *const c_char,
        len: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_f2_iin_dict_try(
        p: *const CColPred,
        n: u32,
        off: *const u32,
        bytes: *const u8,
        bits: *mut u64,
        maybe_bits: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_ctest_make_try(
        def: *const CR3ColDef,
        p: *const CColPred,
        out: *mut CCTest,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_cfilt_stat_add(id: c_int, delta: u64);
    pub fn sift_r3_cfilt_shm_ensure();
    pub fn sift_r3_alp_put_try(
        s: *mut CStringInfoData,
        blob: *const CStringInfoData,
        vals: *const f64,
        keys: *const i64,
        nn: c_int,
        npatch: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_fsst_put_table_try(
        s: *mut CStringInfoData,
        t: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_cfstr_memo_active"]
    fn sift_cfstr_memo_active_raw() -> *const c_void;
    pub fn sift_r3_col_put_unwrapped_inline_hook(
        s: *mut CStringInfoData,
        sp: *mut CChunkSplices,
        col: *const CColIn,
        n: c_int,
        ref_out: *mut CChunkRef,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub use crate::core_runtime::codec_bridge_ffi::{sift_cc_close, sift_cc_rs_handle};

/// Typed wrapper over `sift_cfstr_memo_active` matching `f2d_storage_ffi`'s `*const c_void` extern.
///
/// # Safety
/// Must be called on the PostgreSQL backend thread.
#[inline]
pub unsafe fn sift_cfstr_memo_active() -> *mut CStrMemo {
    unsafe { sift_cfstr_memo_active_raw().cast::<CStrMemo>().cast_mut() }
}

pub use crate::codec_policy::sift_cc_policy_default;
pub use crate::flip3_f2_storage::granule_float_ffi::{sift_alp_npatch, sift_f8_est_alp};

/// # Safety
/// Caller upholds `sift_colz_decompress` invariants.
#[inline]
pub unsafe fn sift_colz_decompress(
    alg: c_int,
    src: *const c_void,
    src_len: usize,
    dst: *mut c_void,
    dst_len: usize,
) -> bool {
    unsafe {
        crate::r3_col_ffi::compress::sift_colz_decompress(
            alg,
            src.cast(),
            src_len,
            dst.cast(),
            dst_len,
        )
    }
}

/// # Safety
/// Caller upholds `sift_f2_undecided` invariants.
#[inline]
pub unsafe fn sift_f2_undecided(def: *const CR3ColDef, p: *const CColPred) -> bool {
    unsafe { crate::f2e_f2agg_ffi::pred::eval::sift_f2_undecided(def.cast(), p.cast()) }
}

/// # Safety
/// Caller upholds `sift_fsst_train` invariants.
#[inline]
pub unsafe fn sift_fsst_train(
    t: *mut c_void,
    p: *const *const c_char,
    len: *const u32,
    nn: c_int,
    permille: *mut u32,
) {
    unsafe { crate::codec::sift_fsst_train(t.cast(), p, len, nn as u32, permille) }
}

/// # Safety
/// Caller upholds `sift_fsst_encode` invariants.
#[inline]
pub unsafe fn sift_fsst_encode(t: *const c_void, s: *const c_char, len: u32, out: *mut u8) -> u32 {
    unsafe { crate::codec::sift_fsst_encode(t.cast(), s.cast(), len, out) }
}

/// # Safety
/// Caller upholds `sift_fsst_encode_safe_prefix` invariants.
#[inline]
pub unsafe fn sift_fsst_encode_safe_prefix(
    t: *const c_void,
    s: *const c_char,
    len: u32,
    out: *mut u8,
    raw_out: *mut u32,
) -> u32 {
    unsafe { crate::codec::sift_fsst_encode_safe_prefix(t.cast(), s.cast(), len, out, raw_out) }
}

/// # Safety
/// Caller upholds `sift_fsst_decode` invariants.
#[inline]
pub unsafe fn sift_fsst_decode(t: *const c_void, coded: *const u8, len: u32, out: *mut u8) -> u32 {
    unsafe { crate::codec::sift_fsst_decode(t.cast(), coded, len, out) }
}

/// Bridges `sift_r3_mcxt_current` through the canonical `r3_f1_bm_ffi::abi` declaration.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn sift_r3_mcxt_current() -> *mut c_void {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_current().cast() }
}

/// Bridges `sift_r3_mcxt_switch` through the canonical `r3_f1_bm_ffi::abi` declaration.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn sift_r3_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(cx.cast()).cast() }
}

/// Constructs an inline/pointer `SiftStrView` matching `sift_vstr_make`.
#[inline]
pub fn vstr_make(p: *const c_char, len: u32) -> SiftStrView {
    let mut prefix = [0u8; 4];
    let u = if len > 12 {
        if !p.is_null() {
            // SAFETY: caller guarantees `p` has at least `len > 12` readable bytes.
            let pfx = unsafe { core::slice::from_raw_parts(p.cast::<u8>(), 4) };
            prefix.copy_from_slice(pfx);
        }
        (p as usize) as u64
    } else if len > 0 && !p.is_null() {
        let mut inline_bytes = [0u8; 12];
        // SAFETY: caller guarantees `p` has `len <= 12` readable bytes.
        let src = unsafe { core::slice::from_raw_parts(p.cast::<u8>(), len as usize) };
        inline_bytes[..len as usize].copy_from_slice(src);
        prefix.copy_from_slice(&inline_bytes[0..4]);
        let mut tail = [0u8; 8];
        tail.copy_from_slice(&inline_bytes[4..12]);
        u64::from_ne_bytes(tail)
    } else {
        0
    };
    SiftStrView { len, prefix, u }
}

/// Compresses `src[..src_len]` into `dst[..dst_cap]` via `sift_host_{lz4,zstd}_compress`,
/// returning the compressed byte length or `0` on failure / unavailable codec.
///
/// # Safety
/// `src` must be readable for `src_len` bytes and `dst` writable for `dst_cap` bytes.
#[inline]
pub unsafe fn host_colz_compress(
    alg: c_int,
    level: c_int,
    src: *const c_void,
    src_len: usize,
    dst: *mut c_void,
    dst_cap: usize,
) -> usize {
    let mut out_len = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    let st = match alg as u8 {
        SIFT_CC_ALG_LZ4 => {
            // SAFETY: caller guarantees valid non-overlapping `src` and `dst` buffers.
            unsafe {
                crate::c_host::sift_host_lz4_compress(
                    src.cast(),
                    src_len,
                    dst.cast(),
                    dst_cap,
                    &mut out_len,
                    &mut eb,
                )
            }
        }
        SIFT_CC_ALG_ZSTD => {
            // SAFETY: caller guarantees valid non-overlapping `src` and `dst` buffers.
            unsafe {
                crate::c_host::sift_host_zstd_compress(
                    src.cast(),
                    src_len,
                    level,
                    dst.cast(),
                    dst_cap,
                    &mut out_len,
                    &mut eb,
                )
            }
        }
        _ => return 0,
    };
    if st.is_ok() { out_len } else { 0 }
}
