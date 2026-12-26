//! Shared C-ABI mirrors and arena-safe hooks for `src/col/granule/*` cutovers.

use core::ffi::{c_char, c_int, c_void};
pub use sift_abi::format::{SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{CColIn, CDictEnc, CPartBuf};

pub use crate::f2::consts::SIFT_FRAME_ROWS;
pub use crate::f2::storage::abi::consts::{SIFT_COL_TID_IDX, SIFT_GRANULE_MAGIC};
pub const SIFT_FSST_CHECKPOINT_ROWS: u32 = 256;
pub const SIFT_FSST_CHECKPOINT_MAGIC: u32 = 1_179_861_840;
pub const SIFT_FSST_SLACK: u64 = 8;
pub const SIFT_COL_PAD: usize = 64;
pub use crate::f2::storage::abi::consts::{SIFT_ENC_FRAMED, SIFT_ENC_MASK, SIFT_ENC_PART_DICT};

pub use crate::f2::storage::abi::consts::{
    SIFT_CENC_ALL_NULL, SIFT_CENC_DICT_CODE, SIFT_CENC_FIXED16, SIFT_CENC_STR_BLOCK,
    SIFT_CENC_STR_FSST, SIFT_CENC_STR_PROMO,
};

pub use crate::f2::consts::SIFT_DICT_KIND_STR;
pub use crate::f2::storage::abi::consts::SIFT_DICT_KIND_FSST;

pub use crate::f2::consts::SIFT_DICT_KIND_ZSTD;

pub use crate::f2::storage::abi::consts::{
    SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS, SIFT_CHUNK_GROUP_SHIFT,
    SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW,
};
pub const SIFT_CHUNK_GROUP_MAX: c_int = 1023;
pub use crate::f2::storage::abi::consts::{SIFT_CHUNK_OWN_RAW, SIFT_CHUNK_WIDE_STR_MIN};

pub const SIFT_EXC_MASKED: u16 = 1;
pub const SIFT_EXC_KINDS_PACKED: u16 = 2;

pub use crate::f2::storage::abi::consts::SIFT_GDESC_ALL_FROZEN;
pub const SIFT_GDESC_HAS_NULLS: u16 = 4;

pub use crate::f2::storage::abi::consts::SIFT_PROMO_NONE;
pub const SIFT_PROMO_BOOL: u8 = 1;
pub const SIFT_PROMO_INT64: u8 = 2;
pub const SIFT_PROMO_NUM64: u8 = 3;
pub const SIFT_PROMO_DATE: u8 = 5;
pub const SIFT_PROMO_TIMESTAMPTZ: u8 = 6;
pub const SIFT_PROMO_FLOAT64: u8 = 7;
pub use crate::f2::storage::abi::consts::SIFT_PROMO_PREFIX_INT;
pub const SIFT_PROMO_FLAG_TS_Z_SUFFIX: u8 = 8;
pub const SIFT_PROMO_FLAG_TS_T_SEP: u8 = 16;
pub const SIFT_PROMO_PREFIX_MAX: usize = 31;
pub const SIFT_PROMO_PREFIX_DIGITS: usize = 18;

pub use crate::f2::storage::abi::consts::{
    SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED,
};

pub use crate::f2::consts::SIFT_CFILT_DENSE_WORDS;

pub use crate::f2::storage::abi::consts::SIFT_FSST_SIZE;

pub use sift_abi::ffi::CStringInfoData;

pub use crate::abi::sift_types::SiftChunkRef as CChunkRef;

pub use sift_pg_col::host::types::{
    CChunk, CChunkOpts, CExcHeader, CExcReader, CFrameRef, CFsstChunk, CGranuleHeader, CGranuleIn,
    CGranulePartDict, CGranuleView, CLoadDictFn, CPartDicts, CPromoPrefix, CZone,
};

/// C-ABI mirror of `SiftVariantExcEntry` (8 bytes).
pub use crate::f2::storage::abi::granule_gp::CVariantExcEntry;

/// C-ABI mirror of `SiftGranuleDict` (40 bytes).
pub use crate::abi::sift_types::SiftGranuleDict as CGranuleDict;

pub use crate::abi::sift_types::CSiftStrCell as CStrCell;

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

pub use crate::col::gran::host::{
    sift_f2d_gran_bss_decode_f8, sift_f2d_gran_bss_encode_f8, sift_f2d_gran_cc_decode_range_try,
    sift_f2d_gran_cc_decode_sel_try, sift_f2d_gran_cc_decode_strs_dict_try,
    sift_f2d_gran_cc_decode_strs_into_try, sift_f2d_gran_cc_decode_try,
    sift_f2d_gran_cc_decode_u32_try, sift_f2d_gran_cc_min_max, sift_f2d_gran_cc_strs_bytes_try,
    sift_f2d_gran_cfilt_blocks_skipped, sift_f2d_gran_cfilt_framed_begin,
    sift_f2d_gran_cfilt_framed_end, sift_f2d_gran_chunk_put_tids_try,
    sift_f2d_gran_chunk_tids_head_try, sift_f2d_gran_col_range_span,
    sift_f2d_gran_dict_stat_code_u32, sift_f2d_gran_double_shortest, sift_f2d_gran_part_buf_pad8,
    sift_f2d_gran_part_buf_reset, sift_f2d_gran_part_buf_zero, sift_f2d_gran_part_desc_crc,
    sift_f2d_gran_part_dict_load_fn, sift_f2d_gran_part_dicts_of,
    sift_f2d_gran_prefix_get_head_try, sift_f2d_gran_prefix_put_head_try,
    sift_f2d_gran_range_zone_types, sift_f2d_gran_sb_append, sift_f2d_gran_sb_init,
    sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces, sift_f2d_gran_xid_to_fxid,
    sift_f2d_scope_alloc, sift_f2d_scope_alloc_huge, sift_f2d_scope_free,
};

#[inline]
pub unsafe fn sift_chunk_validity_len(ref_: *const CChunkRef, nrows: c_int) -> u32 {
    unsafe { crate::col::gran::tramps_b::sift_chunk_validity_len(ref_.cast(), nrows) }
}

#[inline]
pub unsafe fn sift_prefix_derive(col: *const CColIn, n: c_int, px: *mut CPromoPrefix) -> bool {
    unsafe { crate::f2::storage::root::scope_api::sift_prefix_derive(col.cast(), n, px.cast()) }
}

#[inline]
pub unsafe fn sift_promo_prefix_infer(
    col: *const CColIn,
    n: c_int,
    dict: *const CDictEnc,
    out: *mut CPromoSpec,
) -> bool {
    unsafe {
        crate::f2::storage::root::scope_api::sift_promo_prefix_infer(
            col.cast(),
            n,
            dict,
            out.cast(),
        )
    }
}

pub use crate::sys::runtime::codec_bridge::sift_cc_close;

/// Direct Rust forwarders to `sift-ffi` exports (avoids self-FFI `extern "C"`).
///
/// # Safety
/// Callers uphold the target function's C-ABI pointer invariants.
#[inline]
pub unsafe fn sift_chunk_close(c: *mut CChunk) {
    unsafe { crate::f2::storage::granule::dec::exports::sift_chunk_close(c.cast()) }
}

/// # Safety
/// Caller upholds `sift_chunk_release_strs` invariants.
#[inline]
pub unsafe fn sift_chunk_release_strs(c: *mut CChunk) {
    unsafe { crate::f2::storage::granule::dec::exports::sift_chunk_release_strs(c.cast()) }
}

/// # Safety
/// Caller upholds `sift_chunk_rank` invariants.
#[inline]
pub unsafe fn sift_chunk_rank(c: *const CChunk, row: c_int) -> c_int {
    unsafe { crate::f2::storage::granule::dec::exports::sift_chunk_rank(c.cast(), row) }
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
        crate::f2::storage::granule::dec::exports::sift_chunk_rank_advance(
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
    unsafe { crate::f2::storage::granule::enc_str::dict::sift_chunk_payload(col.cast(), n) }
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
        crate::f2::storage::codec::granule_promo::sift_prefix_typed(px.cast(), s, len, tag, v)
    }
}

/// # Safety
/// Caller upholds `sift_prefix_format` invariants.
#[inline]
pub unsafe fn sift_prefix_format(px: *const CPromoPrefix, v: i64, out: *mut c_char) -> u32 {
    unsafe { crate::f2::storage::codec::granule_promo::sift_prefix_format(px.cast(), v, out) }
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_open(v.cast(), idx, c.cast(), err)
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_dict(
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_ints(c.cast(), k0, k1, out, err)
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_ints_sel(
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_f8(c.cast(), k0, k1, out, err)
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_f8_sel(c.cast(), idx, m, out, err)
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_strs_own(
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_str_one(c.cast(), k, p, len, err)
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
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_fixed16_sel(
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
        crate::f2::storage::granule::enc::f8::sift_r3_chunk_put(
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
        crate::f2::storage::granule::enc::f8::sift_r3_chunk_put_int(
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
        crate::f2::storage::granule::enc_str::dict::sift_r3_chunk_put_spliced(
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
        crate::f2::storage::granule::dec::exports::sift_r3_cc_blob_open(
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
        crate::f2::storage::granule::dec::exports::sift_r3_cc_blob_ints(
            p, avail, cnt as u32, lo, hi, out, err,
        )
    }
}
