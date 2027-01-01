pub use crate::abi::sift_types::CSiftStrCell as CStrCell;
pub use crate::abi::sift_types::SiftChunkRef as CChunkRef;
/// C-ABI mirror of `SiftGranuleDict` (40 bytes).
pub use crate::abi::sift_types::SiftGranuleDict as CGranuleDict;
pub use crate::f2::consts::GRANULE_FRAME_ROWS;
pub use crate::f2::consts::SIFT_CFILT_DENSE_WORDS;
pub use crate::f2::consts::{SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD};
use crate::f2::storage::abi::base::{CColIn, CPartBuf};
pub use crate::f2::storage::abi::consts::SIFT_GDESC_ALL_FROZEN;
pub use crate::f2::storage::abi::consts::SIFT_PROMO_NONE;
pub use crate::f2::storage::abi::consts::SIFT_PROMO_PREFIX_INT;
pub use crate::f2::storage::abi::consts::{
    SIFT_CENC_ALL_NULL, SIFT_CENC_DICT_CODE, SIFT_CENC_FIXED16, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST,
    SIFT_CENC_STR_PROMO, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS, SIFT_CHUNK_GROUP_SHIFT,
    SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW, SIFT_DICT_KIND_FSST, SIFT_ENC_FRAMED, SIFT_ENC_MASK,
    SIFT_ENC_PART_DICT,
};
pub use crate::f2::storage::abi::consts::{
    SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED, SIFT_FSST_SIZE,
};
pub use crate::f2::storage::abi::consts::{SIFT_CHUNK_OWN_RAW, SIFT_CHUNK_WIDE_STR_MIN};
pub use crate::f2::storage::abi::consts::{SIFT_COL_TID_IDX, SIFT_GRANULE_MAGIC};
/// C-ABI mirror of `SiftVariantExcEntry` (8 bytes).
pub use crate::f2::storage::abi::granule_gp::CVariantExcEntry;
use core::ffi::{c_char, c_int};
pub use sift_abi::ffi::CStringInfoData;
pub use sift_abi::format::{SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC};
pub use sift_f2_part::promo_codec::{
    SIFT_PROMO_BOOL, SIFT_PROMO_DATE, SIFT_PROMO_FLAG_TS_T_SEP, SIFT_PROMO_FLAG_TS_Z_SUFFIX, SIFT_PROMO_FLOAT64,
    SIFT_PROMO_INT64, SIFT_PROMO_NUM64, SIFT_PROMO_PREFIX_DIGITS, SIFT_PROMO_PREFIX_MAX, SIFT_PROMO_TIMESTAMPTZ,
};
pub use sift_f2_wire::abi_granule_wire_types::{
    COLUMN_PADDING_BYTES, CPromoSpec, SIFT_CHUNK_GROUP_MAX, SIFT_EXC_KINDS_PACKED, SIFT_EXC_MASKED,
    SIFT_FSST_CHECKPOINT_MAGIC, SIFT_FSST_CHECKPOINT_ROWS, SIFT_FSST_SLACK, SIFT_GDESC_HAS_NULLS,
};
pub use sift_pg_col::host::types::{
    CChunk, CChunkOpts, CExcHeader, CExcReader, CFrameRef, CFsstChunk, CGranuleHeader, CGranuleIn, CGranulePartDict,
    CGranuleView, CLoadDictFn, CPartDicts, CPromoPrefix, CZone,
};
const _: () = assert!(core::mem::size_of::<CStringInfoData>() == 24);
const _: () = assert!(core::mem::size_of::<CChunkRef>() == 16);
const _: () = assert!(core::mem::size_of::<CChunk>() == 88);
const _: () = assert!(core::mem::size_of::<CGranuleDict>() == 40);
const _: () = assert!(core::mem::size_of::<CStrCell>() == 16);
const _: () = assert!(core::mem::size_of::<CFrameRef>() == 8);
const _: () = assert!(core::mem::size_of::<CGranuleIn>() == 96);
const _: () = assert!(core::mem::size_of::<CChunkOpts>() == 40);
const _: () = assert!(core::mem::size_of::<CFsstChunk>() == 80);
const _: () = assert!(core::mem::size_of::<CPromoPrefix>() == 34);
const _: () = assert!(core::mem::size_of::<CZone>() == 24);
const _: () = assert!(core::mem::size_of::<CExcReader>() == 128);
#[inline]
pub const fn maxalign64(n: u64) -> u64 {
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
    let b = unsafe { *c.validity.add(r >> 3) };
    ((b >> (r & 7)) & 1) != 0
}
#[inline]
pub(crate) const fn exc_block_len(h: CExcHeader) -> u64 {
    let pay = maxalign64(h.payload_bytes as u64);
    if (h.flags & SIFT_EXC_KINDS_PACKED) != 0 {
        8 + pay
    } else {
        let mask_bytes = if (h.flags & SIFT_EXC_MASKED) != 0 { ((8192 / 64) * 8) as u64 } else { 0 };
        let ent_bytes = ((h.n_entries as u64) + 1) * 8;
        8 + mask_bytes + ent_bytes + pay
    }
}
#[inline]
/// # Safety
/// The header is that of a complete exception block.
pub unsafe fn exc_entries(h: *const CExcHeader) -> *const CVariantExcEntry {
    unsafe {
        let flags = (*h).flags;
        let off = if (flags & SIFT_EXC_MASKED) != 0 { 8 + 1024 } else { 8 };
        h.byte_add(off).cast::<CVariantExcEntry>()
    }
}
pub(crate) use crate::codec::sift_fsst_decode_strs;
pub(crate) use crate::codec::sift_fsst_read_table;
pub(crate) use crate::f2::storage::codec::granule_promo::sift_prefix_format;
pub(crate) use crate::f2::storage::codec::granule_promo::sift_prefix_typed;
#[inline]
pub unsafe fn sift_f2d_gran_chunk_dict_try(
    c: *const CChunk,
    d: *mut CGranuleDict,
    codes: *mut *const c_char,
    codes_len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let found = crate::f2::storage::granule::dec::chunk_dict_impl(&*c, &mut *d)?;
        (*codes, *codes_len) = (found.as_ptr().cast(), found.len() as u32);
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_chunk_f8_try(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::granule::dec::chunk_f8_impl(
            &*c,
            k0,
            k1,
            sift_pg_base::guard::opt_slice_mut(out, (k1 - k0).max(0) as usize),
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_chunk_f8_sel_try(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    let n = m.max(0) as usize;
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::granule::dec::chunk_f8_sel_impl(
                &*c,
                sift_pg_base::guard::opt_slice(idx, n),
                sift_pg_base::guard::opt_slice_mut(out, n),
            )
        })
    }
}
#[inline]
pub fn sift_f2d_gran_chunk_ints_try(
    c: &CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    let dst = unsafe { sift_pg_base::guard::opt_slice_mut(out, (k1 - k0).max(0) as usize) };
    crate::f2::storage::granule::dec::chunk_ints_impl(c, k0, k1, dst)
}
pub use crate::f2::storage::granule::dec::chunk_open_impl as sift_f2d_gran_chunk_open_try;
pub use crate::f2::storage::granule::dec::exports::{
    sift_chunk_close, sift_chunk_rank, sift_chunk_rank_advance, sift_chunk_release_strs,
};
pub use crate::f2::storage::granule::enc_str::dict::sift_chunk_payload;
pub(crate) use crate::f2::storage::root::scope_api::sift_prefix_derive;
pub(crate) use crate::f2::storage::root::scope_api::sift_promo_prefix_infer;
pub(crate) use crate::host::sift_chunk_validity_len;
pub use crate::host::{
    sift_f2d_gran_cc_decode_range_try, sift_f2d_gran_cc_decode_sel_try, sift_f2d_gran_cc_decode_strs_dict_try,
    sift_f2d_gran_cc_decode_strs_into_try, sift_f2d_gran_cc_decode_try, sift_f2d_gran_cc_decode_u32_try,
    sift_f2d_gran_cc_min_max, sift_f2d_gran_cc_strs_bytes_try, sift_f2d_gran_cfilt_blocks_skipped,
    sift_f2d_gran_cfilt_framed_begin, sift_f2d_gran_cfilt_framed_end, sift_f2d_gran_chunk_put_tids_try,
    sift_f2d_gran_chunk_tids_head_try, sift_f2d_gran_col_range_span, sift_f2d_gran_dict_stat_code_u32,
    sift_f2d_gran_double_shortest, sift_f2d_gran_part_buf_pad8, sift_f2d_gran_part_buf_reset,
    sift_f2d_gran_part_buf_zero, sift_f2d_gran_part_desc_crc, sift_f2d_gran_part_dict_load_fn,
    sift_f2d_gran_part_dicts_of, sift_f2d_gran_prefix_get_head_try, sift_f2d_gran_prefix_put_head_try,
    sift_f2d_gran_range_zone_types, sift_f2d_gran_sb_append, sift_f2d_gran_sb_init, sift_f2d_gran_sb_pad8,
    sift_f2d_gran_sb_spaces, sift_f2d_gran_xid_to_fxid, sift_f2d_scope_alloc, sift_f2d_scope_alloc_huge,
    sift_f2d_scope_free,
};
#[inline]
pub unsafe fn sift_f2d_gran_chunk_strs_try(
    c: &CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = (k1 - k0).max(0) as usize;
        let (p, len) = (p.cast(), len.cast());
        crate::f2::storage::granule::dec::chunk_strs_own_impl(
            c,
            k0,
            k1,
            sift_pg_base::guard::opt_slice_mut(p, n),
            sift_pg_base::guard::opt_slice_mut(len, n),
            None,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_chunk_str_one_try(
    c: &CChunk,
    k: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::granule::dec::chunk_str_one_impl(
            c,
            k,
            &mut *p.cast::<core::mem::MaybeUninit<*const c_char>>(),
            &mut *len.cast::<core::mem::MaybeUninit<u32>>(),
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_chunk_fixed16_sel_try(
    c: &CChunk,
    idx: *const u32,
    m: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let cnt = m.max(0) as usize;
    unsafe {
        crate::f2::storage::granule::dec::chunk_fixed16_sel_impl(
            c,
            sift_pg_base::guard::opt_slice(idx, cnt),
            sift_pg_base::guard::opt_slice_mut(p.cast::<core::mem::MaybeUninit<*const c_char>>(), cnt),
            sift_pg_base::guard::opt_slice_mut(len.cast::<core::mem::MaybeUninit<u32>>(), cnt),
        )
    }
}
pub use crate::f2::storage::granule::enc::f8::chunk_put_impl as sift_f2d_gran_chunk_put_try;
pub(crate) use crate::f2::storage::granule::enc::f8::sift_r3_chunk_put_int as sift_f2d_gran_chunk_put_int_try;
#[inline]
pub unsafe fn sift_f2d_gran_chunk_put_spliced_try(
    body: &mut CPartBuf,
    col: &CColIn,
    n: c_int,
    ref_: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), sift_host::SiftError> {
    crate::f2::storage::granule::enc_str::dict::sift_r3_chunk_put_spliced(body, col, n, ref_, opt)
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_blob_ints_try(
    p: *const c_char,
    avail: u32,
    cnt: c_int,
    lo: c_int,
    hi: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    let (raw, dst) = unsafe {
        (
            sift_pg_base::guard::opt_slice(p.cast::<u8>(), avail as usize),
            sift_pg_base::guard::opt_slice_mut(out, (hi - lo).max(0) as usize),
        )
    };
    crate::f2::storage::granule::dec::cc_blob_ints_impl(raw, cnt as u32, lo, hi, dst)
}
