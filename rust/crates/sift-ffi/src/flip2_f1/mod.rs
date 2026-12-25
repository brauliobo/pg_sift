//! Flip 2 Format 1 live cutover C-ABI bridge (`src/col/f1/**`, `src/col/f1_engine/**`,
//! `src/core/f1/**`, `src/table/f1/**`, `src/col/keystore/**`).
//!
//! All pure codecs, validation, wire parsing/encoding, preaggregates, segment
//! readers/writers, core storage, keystore, and table-f1 engines run in Rust
//! with zero `longjmp` across Rust frames.

use crate::guard::opt_slice;
use core::ffi::{CStr, c_char, c_int, c_void};

use sift_abi::HostMemCtx;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftCDictC;

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    fn sift_r3_f1_limit(name: *const c_char, def: i64) -> i64;
    fn sift_r3_f1_log_string_overflow(id: c_int, attno: c_int, path: *const c_char, budget: i64);
}

#[inline]
pub(crate) fn f1_limit(name: &CStr, def: i64) -> i64 {
    #[cfg(feature = "host-pg")]
    {
        // SAFETY: `name` is a valid NUL-terminated C string.
        unsafe { sift_r3_f1_limit(name.as_ptr(), def) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = name;
        def
    }
}

#[inline]
pub(crate) unsafe fn f1_log_string_overflow(
    id: c_int,
    attno: c_int,
    path: *const c_char,
    budget: i64,
) {
    #[cfg(feature = "host-pg")]
    {
        // SAFETY: caller guarantees valid NUL-terminated `path` (or null).
        unsafe { sift_r3_f1_log_string_overflow(id, attno, path, budget) };
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (id, attno, path, budget);
    }
}

pub mod batch;
pub mod batch_copy;
pub mod batch_dead;
pub mod batch_unit;
pub mod chunk;
pub mod chunk_dec;
pub mod col_kern_scalar;
pub mod ctest;
pub mod ctest_run;
pub mod dirpart;
pub mod enc;
pub mod freelist_profile;
pub mod mirror;
pub mod misc_state;
pub mod order_bound;
pub mod pagg_build;
pub mod pagg_opt;
pub mod pagg_opt_parse;
pub mod pagg_read;
pub mod pagg_rollup_build;
pub mod pagg_rollup_read;
pub mod pagg_super;
pub mod pagg_types;
pub mod reader_preagg;
pub mod rowpack;
pub mod spool;
pub mod src_zone;
pub mod store_card;
pub mod tbl_cost;
pub mod unit;
pub mod unit_find;
pub mod unit_read;
pub mod ver;
pub mod wide;
pub mod xstamp;

#[cfg(feature = "sb-shift-3")]
pub(crate) const SIFT_SB_PAGES: usize = 8;
#[cfg(not(feature = "sb-shift-3"))]
pub(crate) const SIFT_SB_PAGES: usize = 256;

#[cfg(feature = "sb-shift-3")]
pub(crate) const SIFT_PAGEMASK_WORDS: usize = 1;
#[cfg(not(feature = "sb-shift-3"))]
pub(crate) const SIFT_PAGEMASK_WORDS: usize = 4;

pub(crate) const MAX_HEAP_TUPLES_PER_PAGE: u32 = 291;
pub(crate) const MAX_BLOCK_NUMBER: u32 = 0xFFFF_FFFE;
pub(crate) const SIFT_COL_UNIT_MAX_ROWS: u32 = (SIFT_SB_PAGES as u32) * MAX_HEAP_TUPLES_PER_PAGE;
pub(crate) const SIFT_COL_PAD: usize = 64;
pub(crate) const SIFT_COL_DICT_MAX_ENTRY: u32 = 255;
pub(crate) const SIFT_SCAN_INLINE: i32 = 0;

pub(crate) const COLU_MAGIC: u32 = 0x554C_4F43;
pub(crate) const COLK_MAGIC: u32 = 0x4B4C_4F43;
pub(crate) const COLK_TABFIRST: u32 = 1u32 << 24;

pub(crate) const SIFT_COLENC_CONST: u8 = 0;
pub(crate) const SIFT_COLENC_FOR: u8 = 1;
pub(crate) const SIFT_COLENC_PACK: u8 = 2;
pub(crate) const SIFT_COLENC_CC: u8 = 4;
pub(crate) const SIFT_COLENC_STRS: u8 = 5;
pub(crate) const SIFT_COLENC_ISTR: u8 = 6;

pub(crate) const SIFT_COLC_NULLS: u8 = 0x01;
pub(crate) const SIFT_COLC_OVF: u8 = 0x02;
pub(crate) const SIFT_COLC_TAGS: u8 = 0x04;
pub(crate) const SIFT_COLC_KINDS: u8 = 0x08;

pub(crate) const SIFT_COLZ_NOSUM: u32 = 0x01;
pub(crate) const SIFT_COLZ_NAN: u32 = 0x02;
pub(crate) const SIFT_COLZ_CONST: u32 = 0x04;
pub(crate) const SIFT_COLZ_OVERFLOW: u32 = 0x08;
pub(crate) const SIFT_COLZ_INLINE: u32 = 0x10;
pub(crate) const SIFT_COLZ_JNULL: u32 = 0x20;

/// C-ABI mirror of `SiftCVals` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCValsC {
    pub n: u32,
    pub cap: u32,
    pub key: *mut i64,
    pub nulls: *mut u64,
    pub ovf: *mut u64,
    pub otag: *mut u8,
    pub eoff: *mut u32,
    pub voff: *mut u32,
    pub vb: *mut c_char,
    pub vcap: usize,
    pub str_bytes: u64,
    pub str_long: bool,
    pub noted: bool,
}

/// C-ABI mirror of `SiftColImage` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColImageC {
    pub buf: *mut c_char,
    pub off: usize,
    pub len: usize,
    pub zones: *mut SiftCZoneC,
}

/// C-ABI mirror of `SiftColBatch` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColBatchC {
    pub mcxt: *mut HostMemCtx,
    pub schema: *const SiftColSchema,
    pub sb: u32,
    pub nrows: u32,
    pub rowcap: u32,
    pub keys: *mut u64,
    pub keyed: bool,
    pub unsorted: bool,
    pub hasver: bool,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub col: *mut SiftCValsC,
    pub dict: *mut *mut SiftCDictC,
    pub image: *mut SiftColImageC,
    pub dead: *mut u64,
    pub deadrows: u32,
    pub ndead: u32,
}

/// C-ABI mirror of `SiftCZone` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCZoneC {
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub nnull: u32,
    pub nvals: u32,
    pub flags: u32,
    pub pad: u32,
    pub set: [u64; 4],
}

/// C-ABI mirror of `SiftCChunk` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCChunkC {
    pub enc: u8,
    pub bits: u8,
    pub flags: u8,
    pub n: u32,
    pub base: i64,
    pub nulls: *const u64,
    pub ovf: *const u64,
    pub tags: *const u8,
    pub kmask: u8,
    pub kind: [*const u64; 8],
    pub payload: *const u8,
    pub paylen: u32,
}

/// C-ABI mirror of `SiftCUnitView` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCUnitViewC {
    pub rec: *const u8,
    pub len: u32,
    pub schema: *const SiftColSchema,
    pub nrows: u32,
    pub npages: u32,
    pub pagemask: [u64; SIFT_PAGEMASK_WORDS],
    pub page: [u8; SIFT_SB_PAGES],
    pub keyed: bool,
    pub blocks: *const u32,
    pub koff: *mut u16,
    pub kdone: *mut bool,
    pub koff_bits: *const u8,
    pub koff_left: u64,
    pub kdir: *const u8,
    pub kwidths: u32,
    pub kblk0: u32,
    pub kblk1: u32,
    pub kbody_at: u32,
    pub kbody_end: u32,
    pub kbody_here: bool,
    pub fill: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32)>,
    pub fill_seg: *mut c_void,
    pub fill_u: u32,
    pub rowstart: *const u32,
    pub maxoff: *const u16,
    pub sparse: *const u8,
    pub chunk_off: *const u32,
    pub chunk_len: *const u32,
}

/// C-ABI mirror of `SiftCKeyedWalk` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCKeyedWalkC {
    pub dp: *const u8,
    pub cp: *const u8,
    pub op: *const u8,
    pub dleft: u64,
    pub cleft: u64,
    pub oleft: u64,
    pub bwd: u32,
    pub bwc: u32,
    pub bwo: u32,
    pub dbit: u64,
    pub cbit: u64,
    pub q: u32,
    pub np: u32,
    pub nrows: u32,
    pub row: u32,
    pub blk: u32,
    pub last: u32,
}

/// C-ABI mirror of `SiftAddrIdx` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAddrIdxC {
    pub keys: *const u64,
    pub n: u32,
    pub blk0: u32,
    pub blk1: u32,
    pub first: *const u32,
}

#[inline]
pub(crate) const fn words_of(n: u32) -> usize {
    (n as usize).div_ceil(64)
}

#[inline]
pub(crate) const fn tags_bytes(nov: u32) -> usize {
    ((nov as usize).div_ceil(2) + 7) & !7
}

#[inline]
pub(crate) unsafe fn bit_test(bits: *const u64, i: u32) -> bool {
    if bits.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bits` covers bit index `i`.
    let w = unsafe { *bits.add((i >> 6) as usize) };
    ((w >> (i & 63)) & 1) != 0
}

#[inline]
pub(crate) fn str_prefix(s: &[u8]) -> i64 {
    let mut b = 0u64;
    for i in 0..8 {
        b = (b << 8) | u64::from(if i < s.len() { s[i] } else { 0 });
    }
    (b ^ 0x8000_0000_0000_0000) as i64
}

#[inline]
pub(crate) fn swar_popcount64(mut x: u64) -> u32 {
    x -= (x >> 1) & 0x5555_5555_5555_5555;
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    x = (x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    (x.wrapping_mul(0x0101_0101_0101_0101) >> 56) as u32
}

#[inline]
pub(crate) const fn codec_valid(enc: u8, bits: u8) -> bool {
    match enc {
        SIFT_COLENC_CONST | SIFT_COLENC_CC | SIFT_COLENC_STRS | SIFT_COLENC_ISTR => bits == 0,
        SIFT_COLENC_FOR => matches!(bits, 8 | 16 | 32 | 64),
        SIFT_COLENC_PACK => bits >= 1 && bits <= 31 && bits != 8 && bits != 16,
        _ => false,
    }
}

#[inline]
pub(crate) const fn codec_paylen(enc: u8, bits: u8, n: u32) -> u64 {
    if enc == SIFT_COLENC_CONST {
        0
    } else if enc == SIFT_COLENC_FOR {
        (n as u64) * ((bits / 8) as u64)
    } else {
        (words_of(n) as u64) * 8 * (bits as u64)
    }
}

impl SiftCChunkC {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
        Self {
            enc: 0,
            bits: 0,
            flags: 0,
            n: 0,
            base: 0,
            nulls: core::ptr::null(),
            ovf: core::ptr::null(),
            tags: core::ptr::null(),
            kmask: 0,
            kind: [core::ptr::null(); 8],
            payload: core::ptr::null(),
            paylen: 0,
        }
    }
}

#[inline]
pub(crate) unsafe fn zero_null_lanes<T: Copy>(nulls: *const u64, n: u32, dst: &mut [T], zero: T) {
    if nulls.is_null() {
        return;
    }
    let nw = words_of(n);
    // SAFETY: caller guarantees `nulls` has `nw` readable words and bit indices are `< dst.len()`.
    let words = unsafe { core::slice::from_raw_parts(nulls, nw) };
    for (w, &word) in words.iter().enumerate() {
        let mut m = word;
        while m != 0 {
            let tz = m.trailing_zeros() as usize;
            dst[w * 64 + tz] = zero;
            m &= m - 1;
        }
    }
}

#[inline]
pub(crate) unsafe fn reset_cvals_bitmaps(
    v: &mut SiftCValsC,
    count: u32,
    clear_eoff: bool,
    clear_noted: bool,
) {
    if !v.nulls.is_null() {
        // SAFETY: caller guarantees `v.nulls` holds `words_of(count)` words.
        unsafe { core::ptr::write_bytes(v.nulls, 0, words_of(count)) };
    }
    if !v.ovf.is_null() {
        // SAFETY: caller guarantees `v.ovf` holds `words_of(count)` words.
        unsafe { core::ptr::write_bytes(v.ovf, 0, words_of(count)) };
    }
    if !v.otag.is_null() {
        // SAFETY: caller guarantees `v.otag` holds `count` bytes.
        unsafe { core::ptr::write_bytes(v.otag, 0, count as usize) };
    }
    v.n = 0;
    v.str_bytes = 0;
    v.str_long = false;
    if clear_noted {
        v.noted = false;
    }
    if clear_eoff && !v.eoff.is_null() {
        // SAFETY: caller guarantees `v.eoff` has at least 1 entry.
        unsafe { *v.eoff = 0 };
    }
    if !v.voff.is_null() {
        // SAFETY: caller guarantees `v.voff` has at least 1 entry.
        unsafe { *v.voff = 0 };
    }
}

#[inline]
pub(crate) unsafe fn slice_or_empty<'a>(p: *const u8, len: u32) -> &'a [u8] {
    {
        // SAFETY: caller guarantees `p` holds `len` readable bytes.
        unsafe { opt_slice(p, len as usize) }
    }
}
