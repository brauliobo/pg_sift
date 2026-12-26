#[cfg(feature = "host-pg")]
use super::{CChunk, CColPred};
#[cfg(feature = "host-pg")]
use crate::abi::sift_types::SiftGranuleDict as CGranuleDict;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftArena` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CArena {
    pub base: *mut u8,
    pub cap: usize,
    pub used: usize,
    pub high_water: usize,
}

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftScope` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CArenaScope {
    pub arena: *mut CArena,
    pub err: *mut CArenaErr,
    pub prev: *mut CArenaScope,
    pub jmp: *mut c_void,
}

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct SiftVec {
    pub data: *mut c_void,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub vtype: i32,
    pub scale: i16,
    pub _pad0: [u8; 6],
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
    pub _pad1: u8,
}

#[cfg(feature = "host-pg")]
pub use SiftVec as CSiftVec;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftStrMemo` (336 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrMemo {
    pub cx: *mut c_void,
    pub n: c_int,
    pub _pad0: c_int,
    pub e: [CStrMemoEnt; SIFT_STR_MEMO_MAX],
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftStrOwn` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrOwn {
    pub a: [*mut c_void; 3],
}

#[cfg(feature = "host-pg")]
impl Default for CStrOwn {
    fn default() -> Self {
        Self {
            a: [core::ptr::null_mut(); 3],
        }
    }
}

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftVariantExcEntry` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVariantExcEntry {
    pub row_idx: u16,
    pub kind: u8,
    pub reserved: u8,
    pub payload_off: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftFsstHashSlot` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CFsstHashSlot {
    pub hash: u32,
    pub idx: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftFsstNeedle` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsstNeedle {
    pub enc: *mut u8,
    pub elen: u32,
    pub raw: u32,
}

#[cfg(feature = "host-pg")]
pub const SIFT_STR_MEMO_MAX: usize = 8;

#[cfg(feature = "host-pg")]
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
