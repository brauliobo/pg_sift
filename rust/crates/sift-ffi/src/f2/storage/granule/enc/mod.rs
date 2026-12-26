//! Live C-ABI cutover replacing `src/col/granule/enc.c`.

pub mod f8;
#[allow(unused_imports)]
pub use f8::*;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_colz_available, sift_host_colz_bound, sift_host_stringinfo_reset};
use crate::codec_policy::SiftCcPolicy;
use crate::f2d_storage_ffi::abi::CColIn;
use crate::f2d_storage_ffi::granule_abi::{
    CChunkOpts, CChunkRef, CExcHeader, CStringInfoData, SIFT_FRAME_ROWS,
    sift_f2d_gran_bss_encode_f8, sift_f2d_gran_sb_append, sift_f2d_gran_sb_init,
    sift_f2d_gran_sb_pad8,
};
use crate::f2d_storage_ffi::granule_frame_ffi::{sift_rs_frame_f8_put, sift_rs_frames_put};
use crate::f2d_storage_ffi::granule_promo_ffi::sift_rs_chunk_put_promo;
use crate::flip3_f2_storage::codec_ffi::{sift_rs_cc_buf_free, sift_rs_cc_encode};
use crate::r3_f2_gp_ffi::granule_abi::{
    CCcInfo, CChunkSplices, CKeyPresentHdr, CVariantExcEntry, SIFT_ALP_RD_DICT,
    SIFT_ALP_RD_MAX_LEFT, SIFT_ALP_RD_MIN_LEFT, SIFT_ALPRD_HAS_EXC, SIFT_ALPRD_MAX_TZ,
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD, SIFT_CC_F4, SIFT_CC_F8, SIFT_CC_INT,
    SIFT_CCM_LAYER, SIFT_CCN_ALP, SIFT_CCN_CONST, SIFT_CCN_DELTA, SIFT_CCN_FORBIT, SIFT_CCN_RLE,
    SIFT_CCN_WRAP, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CENC_ALL_NULL, SIFT_CENC_ALP,
    SIFT_CENC_ALP_RD, SIFT_CENC_BOOL_BITS, SIFT_CENC_FLOAT_BSS, SIFT_CENC_FLOAT_RAW,
    SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR, SIFT_CENC_INTERVAL16,
    SIFT_CENC_KEY_PRESENT, SIFT_CENC_LIST_LEN, SIFT_CENC_NUM64, SIFT_CENC_NUM128, SIFT_CENC_RLE,
    SIFT_CENC_STR_INLINE, SIFT_CENC_STR_VIEW, SIFT_CENC_UUID16, SIFT_CHINT_BOOL,
    SIFT_CHINT_DOC_PRESENT, SIFT_CHINT_F4, SIFT_CHINT_KEY_PRESENT, SIFT_CHINT_LIST,
    SIFT_CHINT_NUM64, SIFT_CHINT_UUID, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID,
    SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW, SIFT_CHUNK_RAW_MAX,
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_UNKNOWN, SIFT_ENC_FRAMED,
    SIFT_ENC_KEY_ALL_ABSENT, SIFT_ENC_KEY_ALL_PRESENT, SIFT_ENC_KEY_EQ_VALID,
    SIFT_ENC_KEY_HAS_MASK, SIFT_ENC_MASK, SIFT_ENC_NONNULL_SPARSE, SIFT_ENC_NULL_SPARSE,
    SIFT_EXC_MASK_MIN_ROWS, SIFT_EXC_MASK_WORDS, SIFT_EXC_SPARSE_MAX, SIFT_GRANULE_ROWS,
    SIFT_KP_ARRAY16, SIFT_KP_BITMAP, SIFT_KP_NEG_ARRAY16, SIFT_NULL_SPARSE_MAX_DIV,
    SIFT_TIER_COLD_L2, SIFT_TIER_WARM_L1, col_in_key_leaf, col_in_promo, col_in_xpay,
    exc_block_len, exc_kind, host_colz_compress, sift_alp_npatch, sift_cc_policy_default,
    sift_f8_est_alp, sift_r3_alp_put_try, sift_r3_bytes_to_bits, sift_r3_count_nonzero_u8,
    tier_is_cold,
};
use crate::r3_f2_gp_ffi::granule_enc_str_ffi::{
    chunk_bytes_impl, chunk_pad8_impl, chunk_put_inline_impl, chunk_put_str_impl,
    chunk_str_wide_impl, xp_len,
};
use crate::r3_f2_gp_ffi::{
    MAX_ALLOC_SIZE, col_f8_key, err_from_buf, invalid_err, limit_err, maxalign, maxalign_u64,
    scope_alloc, scope_alloc_t, scope_free,
};

const SIFT_WRAP_MIN: c_int = 512;
const SIFT_WRAP_HOT_MIN: c_int = 2048;

const SIFT_F8_SAMPLE_WINS: usize = 4;
const SIFT_F8_SAMPLE_WIN: usize = 32;
const SIFT_F8_SAMPLE: usize = SIFT_F8_SAMPLE_WINS * SIFT_F8_SAMPLE_WIN;
const SIFT_F8_BSS_WIN: usize = 64;
const SIFT_F8_BSS_SAMPLE: usize = SIFT_F8_SAMPLE_WINS * SIFT_F8_BSS_WIN;
const SIFT_F8_BSS_FRAME: usize = 18;

#[inline]
pub(crate) fn sb_init(s: &mut CStringInfoData) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_f2d_gran_sb_init` is arena-safe and never longjmps.
        unsafe { sift_f2d_gran_sb_init(s, eb) }
    })?;
    Ok(())
}

#[inline]
pub(crate) fn sb_append(s: &mut CStringInfoData, data: &[u8]) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_f2d_gran_sb_append` is arena-safe and never longjmps.
        unsafe { sift_f2d_gran_sb_append(s, data.as_ptr(), data.len(), eb) }
    })?;
    Ok(())
}

#[inline]
pub(crate) fn sb_append_raw(
    s: &mut CStringInfoData,
    data: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    if len == 0 {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: caller guarantees `data` has `len` readable bytes.
        unsafe { sift_f2d_gran_sb_append(s, data, len, eb) }
    })?;
    Ok(())
}

#[inline]
pub(crate) fn sb_pad8(s: &mut CStringInfoData) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_f2d_gran_sb_pad8` is arena-safe and never longjmps.
        unsafe { sift_f2d_gran_sb_pad8(s, eb) }
    })?;
    Ok(())
}

#[inline]
pub(crate) fn sb_free(s: &mut CStringInfoData) {
    if !s.data.is_null() {
        // SAFETY: `s.data` was allocated by `sift_sb_init`.
        unsafe { scope_free(s.data.cast()) };
        s.data = ptr::null_mut();
    }
}

#[inline]
pub(crate) fn cc_policy_tier_impl(pol: &mut SiftCcPolicy, tier: c_int, alg: c_int) {
    // SAFETY: `sift_cc_policy_default` never longjmps.
    unsafe { sift_cc_policy_default(pol) };
    if !tier_is_cold(tier) {
        pol.explicit_encs = 1;
        pol.encs = (1u16 << SIFT_CCN_FORBIT)
            | (1u16 << SIFT_CCN_DELTA)
            | (1u16 << SIFT_CCN_RLE)
            | (1u16 << SIFT_CCN_ALP);
        pol.alg = SIFT_CC_ALG_NONE;
    } else if alg < 0 {
        pol.alg = SIFT_CC_ALG_NONE;
    } else if alg > 0 || tier == SIFT_TIER_COLD_L2 {
        pol.mode = SIFT_CCM_LAYER;
        pol.alg = if alg > 0 { alg as u8 } else { SIFT_CC_ALG_ZSTD };
    } else {
        pol.fast_decode = u8::from(tier == SIFT_TIER_WARM_L1);
    }
}

pub(crate) fn cc_blob_put_impl(
    s: &mut CStringInfoData,
    blob: &CStringInfoData,
) -> Result<u32, SiftError> {
    let start = s.len as u32;
    let hdr: [u32; 2] = [blob.len as u32, 0];
    // SAFETY: `hdr` is 8 initialized bytes.
    sb_append_raw(s, hdr.as_ptr().cast::<u8>(), 8)?;
    if blob.len > 0 {
        sb_append_raw(s, blob.data.cast::<u8>(), blob.len as usize)?;
    }
    sb_pad8(s)?;
    Ok(s.len as u32 - start)
}

pub(crate) fn cc_encode_to_sb(
    out: &mut CStringInfoData,
    kind: c_int,
    keys: *const i64,
    n: u32,
    pol: &SiftCcPolicy,
    info: Option<&mut CCcInfo>,
) -> Result<(), SiftError> {
    let mut ptr_out: *mut u8 = ptr::null_mut();
    let mut len_out: usize = 0;
    let mut cap_out: usize = 0;
    let mut eb = SiftErrBuf::zeroed();
    let info_ptr = match info {
        Some(i) => (i as *mut CCcInfo).cast(),
        None => ptr::null_mut(),
    };
    // SAFETY: `sift_rs_cc_encode` is a pure Rust FFI function; `keys` has `n` values.
    let st = unsafe {
        sift_rs_cc_encode(
            kind,
            keys,
            n,
            ptr::null(),
            pol,
            info_ptr,
            &mut ptr_out,
            &mut len_out,
            &mut cap_out,
            &mut eb,
        )
    };
    // SAFETY: appends encoded buffer and frees `ptr_out`.
    unsafe { finish_cc_encode_buf(out, st, ptr_out, len_out, cap_out, &eb) }
}

#[inline]
pub(crate) fn sb_zeroed() -> CStringInfoData {
    CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    }
}

pub(crate) unsafe fn finish_cc_encode_buf(
    out: &mut CStringInfoData,
    st: SiftStatus,
    ptr_out: *mut u8,
    len_out: usize,
    cap_out: usize,
    eb: &SiftErrBuf,
) -> Result<(), SiftError> {
    if st != SiftStatus::Ok {
        if !ptr_out.is_null() {
            // SAFETY: `ptr_out` came from `sift_rs_cc_encode*`.
            unsafe { sift_rs_cc_buf_free(ptr_out, len_out, cap_out) };
        }
        return Err(err_from_buf(st, eb));
    }
    let r = sb_append_raw(out, ptr_out, len_out);
    // SAFETY: `ptr_out` came from `sift_rs_cc_encode*`.
    unsafe { sift_rs_cc_buf_free(ptr_out, len_out, cap_out) };
    r
}

pub(crate) unsafe fn pack_nonnull_col<T: Copy>(
    src: *const T,
    isnull: *const bool,
    n: c_int,
    nn: c_int,
) -> Result<*mut T, SiftError> {
    let vals = scope_alloc_t::<T>(nn.max(1) as usize, false)?;
    let mut k = 0usize;
    for i in 0..n as usize {
        // SAFETY: caller guarantees `src` and `isnull` cover `n` rows.
        if isnull.is_null() || !unsafe { *isnull.add(i) } {
            if k >= nn as usize {
                // SAFETY: `vals` was allocated by `scope_alloc_t`.
                unsafe { scope_free(vals.cast()) };
                return Err(invalid_err(
                    "a column holds as many values as the rows it says have one",
                ));
            }
            // SAFETY: `src` has `n` entries and `k < nn`.
            unsafe { *vals.add(k) = *src.add(i) };
            k += 1;
        }
    }
    Ok(vals)
}

pub(crate) fn put_cc_ints_impl(
    s: &mut CStringInfoData,
    vals: *const i64,
    n: c_int,
    opt: &CChunkOpts,
) -> Result<c_int, SiftError> {
    let mut pol = SiftCcPolicy {
        mode: 0,
        alg: 0,
        level: 0,
        explicit_encs: 0,
        encs: 0,
        fast_decode: 0,
    };
    cc_policy_tier_impl(&mut pol, opt.tier, opt.alg);
    let mut info = CCcInfo::default();
    let mut blob = sb_zeroed();
    sb_init(&mut blob)?;
    let r: Result<(), SiftError> = (|| {
        cc_encode_to_sb(
            &mut blob,
            SIFT_CC_INT,
            vals,
            n as u32,
            &pol,
            Some(&mut info),
        )?;
        let _ = cc_blob_put_impl(s, &blob)?;
        Ok(())
    })();
    sb_free(&mut blob);
    r?;
    let tag = if info.tag == SIFT_CCN_WRAP {
        info.inner
    } else {
        info.tag
    };
    let enc = match tag {
        SIFT_CCN_CONST => SIFT_CENC_INT_CONST,
        SIFT_CCN_DELTA => SIFT_CENC_INT_DELTA,
        SIFT_CCN_RLE => SIFT_CENC_RLE,
        _ => SIFT_CENC_INT_FOR,
    };
    Ok(enc as c_int)
}

fn put_row_list(
    s: &mut CStringInfoData,
    isnull: *const bool,
    n: c_int,
    want_null: bool,
    cnt: u16,
) -> Result<(), SiftError> {
    sb_append(s, &cnt.to_ne_bytes())?;
    for i in 0..n as usize {
        // SAFETY: `isnull` is non-null with `n` entries.
        if unsafe { *isnull.add(i) } == want_null {
            let idx = i as u16;
            sb_append(s, &idx.to_ne_bytes())?;
        }
    }
    sb_pad8(s)
}

fn put_flags_bitmap(
    s: &mut CStringInfoData,
    flags: *const u8,
    n: c_int,
    invert: bool,
    pad8: bool,
) -> Result<(), SiftError> {
    let nbytes = ((n + 7) / 8) as usize;
    let bm = scope_alloc(nbytes.max(1), false)?.cast::<u8>();
    // SAFETY: `flags` has `n` bytes and `bm` has `nbytes.max(1)` bytes.
    unsafe { sift_r3_bytes_to_bits(flags, n as u32, invert, bm) };
    let r = (|| {
        sb_append_raw(s, bm, nbytes)?;
        if pad8 {
            sb_pad8(s)?;
        }
        Ok(())
    })();
    // SAFETY: `bm` was allocated by `scope_alloc`.
    unsafe { scope_free(bm.cast()) };
    r
}

fn put_validity(
    s: &mut CStringInfoData,
    isnull: *const bool,
    n: c_int,
    rf: &mut CChunkRef,
) -> Result<c_int, SiftError> {
    let nn = if isnull.is_null() {
        n
    } else {
        // SAFETY: `isnull` has `n` bool bytes.
        n - unsafe { sift_r3_count_nonzero_u8(isnull.cast::<u8>(), n as u32) as c_int }
    };
    rf.nnonnull = nn as u32;
    if nn == n {
        rf.flags |= SIFT_CHUNK_ALL_VALID;
    } else if nn == 0 {
        rf.flags |= SIFT_CHUNK_ALL_NULL;
    } else if n - nn <= n / SIFT_NULL_SPARSE_MAX_DIV {
        put_row_list(s, isnull, n, true, (n - nn) as u16)?;
        rf.enc |= SIFT_ENC_NULL_SPARSE;
    } else if nn <= n / SIFT_NULL_SPARSE_MAX_DIV {
        put_row_list(s, isnull, n, false, nn as u16)?;
        rf.enc |= SIFT_ENC_NONNULL_SPARSE;
    } else {
        put_flags_bitmap(s, isnull.cast::<u8>(), n, true, true)?;
    }
    Ok(nn)
}

fn put_packed_kinds(
    s: &mut CStringInfoData,
    tag: *const u8,
    n: c_int,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    let kinds = scope_alloc_t::<i64>(n.max(1) as usize, false)?;
    for i in 0..n as usize {
        // SAFETY: `tag` has `n` bytes, `kinds` has `n` `i64`s.
        unsafe { *kinds.add(i) = *tag.add(i) as i64 };
    }
    let r = put_cc_ints_impl(s, kinds, n, opt);
    // SAFETY: `kinds` was allocated by `scope_alloc_t`.
    unsafe { scope_free(kinds.cast()) };
    r.map(|_| ())
}

fn put_exceptions(
    s: &mut CStringInfoData,
    sp: *mut CChunkSplices,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    let mut h = CExcHeader {
        n_entries: 0,
        flags: 0,
        payload_bytes: 0,
    };
    let tag = col.tag;
    let mut pay: u64 = 0;
    for i in 0..n as usize {
        // SAFETY: `tag` is non-null with `n` bytes.
        let t = unsafe { *tag.add(i) };
        if t != 0 {
            h.n_entries += 1;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let not_null = col.isnull.is_null() || !unsafe { *col.isnull.add(i) };
            rf.flags |= if t == SIFT_COLTAG_JNULL || not_null {
                SIFT_CHUNK_HAS_KINDS
            } else {
                SIFT_CHUNK_HAS_OVERFLOW
            };
            pay += xp_len(col, i) as u64;
        }
    }
    if pay > u32::MAX as u64 {
        return Err(limit_err(
            format!("sift: the payloads of a chunk take {pay} bytes, past 4 GiB"),
            "Keep fewer or smaller values per row.",
        ));
    }
    h.payload_bytes = pay as u32;
    if (h.n_entries as u32) > SIFT_EXC_SPARSE_MAX && n >= SIFT_EXC_MASK_MIN_ROWS {
        h.flags |= 1; // SIFT_EXC_MASKED
    }
    if pay == 0 {
        let mut kinds = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        sb_init(&mut kinds)?;
        let r = put_packed_kinds(&mut kinds, tag, n, opt);
        if let Err(e) = r {
            sb_free(&mut kinds);
            return Err(e);
        }
        if (kinds.len as u64) < exc_block_len(&h) {
            h.flags = 2; // SIFT_EXC_KINDS_PACKED
            h.payload_bytes = kinds.len as u32;
            let r2 = (|| {
                sb_append_raw(
                    s,
                    (&h as *const CExcHeader).cast::<u8>(),
                    core::mem::size_of::<CExcHeader>(),
                )?;
                sb_append_raw(s, kinds.data.cast::<u8>(), kinds.len as usize)?;
                sb_pad8(s)
            })();
            sb_free(&mut kinds);
            return r2;
        }
        sb_free(&mut kinds);
    }
    sb_append_raw(
        s,
        (&h as *const CExcHeader).cast::<u8>(),
        core::mem::size_of::<CExcHeader>(),
    )?;
    if (h.flags & 1) != 0 {
        let mut mask = [0u64; SIFT_EXC_MASK_WORDS];
        for i in 0..n as usize {
            // SAFETY: `tag` has `n` bytes.
            if unsafe { *tag.add(i) } != 0 {
                mask[i >> 6] |= 1u64 << (i & 63);
            }
        }
        sb_append_raw(s, mask.as_ptr().cast::<u8>(), SIFT_EXC_MASK_WORDS * 8)?;
    }
    let mut off: u32 = 0;
    for i in 0..n as usize {
        // SAFETY: `tag` has `n` bytes.
        let t = unsafe { *tag.add(i) };
        if t != 0 {
            let e = CVariantExcEntry {
                row_idx: i as u16,
                kind: exc_kind(t),
                reserved: t,
                payload_off: off,
            };
            sb_append_raw(
                s,
                (&e as *const CVariantExcEntry).cast::<u8>(),
                core::mem::size_of::<CVariantExcEntry>(),
            )?;
            off += xp_len(col, i);
        }
    }
    let sentinel = CVariantExcEntry {
        row_idx: 0,
        kind: 0,
        reserved: 0,
        payload_off: pay as u32,
    };
    sb_append_raw(
        s,
        (&sentinel as *const CVariantExcEntry).cast::<u8>(),
        core::mem::size_of::<CVariantExcEntry>(),
    )?;
    for i in 0..n as usize {
        // SAFETY: `tag` has `n` bytes; `xpay` is valid when `xp_len > 0`.
        if unsafe { *tag.add(i) } != 0 {
            let xl = xp_len(col, i);
            if xl > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let xp = unsafe { *col_in_xpay(col).add(i) };
                chunk_bytes_impl(s, sp, xp, xl)?;
            }
        }
    }
    chunk_pad8_impl(s, sp)
}

fn has_tags(col: &CColIn, n: c_int) -> bool {
    if col.tag.is_null() {
        return false;
    }
    for i in 0..n as usize {
        // SAFETY: `col.tag` has `n` bytes.
        if unsafe { *col.tag.add(i) } != 0 {
            return true;
        }
    }
    false
}

fn put_bits(s: &mut CStringInfoData, vals: *const i64, nn: c_int) -> Result<(), SiftError> {
    let flags = scope_alloc(nn.max(1) as usize, false)?.cast::<u8>();
    for i in 0..nn as usize {
        // SAFETY: `vals` has `nn` `i64`s and `flags` has `nn` bytes.
        unsafe { *flags.add(i) = u8::from(*vals.add(i) != 0) };
    }
    let r = put_flags_bitmap(s, flags, nn, false, true);
    // SAFETY: `flags` was allocated by `scope_alloc`.
    unsafe { scope_free(flags.cast()) };
    r
}

#[repr(C)]
struct IntFrameArg {
    vals: *const i64,
    opt: *const CChunkOpts,
}

unsafe extern "C" fn put_int_frame_cb(
    s: *mut CStringInfoData,
    off: c_int,
    count: c_int,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to `IntFrameArg` on caller stack; `s` is a valid StringInfo.
    let a = unsafe { &*arg.cast::<IntFrameArg>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let opt = unsafe { &*a.opt };
    let _ = put_cc_ints_impl(
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *s },
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { a.vals.add(off as usize) },
        count,
        opt,
    );
}

pub(crate) fn chunk_put_int_impl(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    nn: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    // SAFETY: `col.i` and `col.isnull` cover `n` rows.
    let vals = unsafe { pack_nonnull_col(col.i, col.isnull, n, nn)? };
    // SAFETY: `nn >= 1`.
    let mut min_v = unsafe { *vals };
    let mut max_v = min_v;
    for i in 1..nn as usize {
        // SAFETY: `i < nn`.
        let v = unsafe { *vals.add(i) };
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
    }
    let res: Result<(), SiftError> = (|| {
        if col.hint == SIFT_CHINT_NUM64 {
            let scale = col.scale as i64;
            sb_append(s, &scale.to_ne_bytes())?;
            let _ = put_cc_ints_impl(s, vals, nn, opt)?;
            rf.enc |= SIFT_CENC_NUM64;
        } else if (col.hint == SIFT_CHINT_BOOL || col.hint == SIFT_CHINT_DOC_PRESENT)
            && min_v != max_v
        {
            put_bits(s, vals, nn)?;
            rf.enc |= SIFT_CENC_BOOL_BITS;
        } else if col.hint == SIFT_CHINT_LIST {
            let nb = ((n + 63) / 64 + 1) as usize;
            let boff = scope_alloc_t::<u32>(nb, true)?;
            let mut total: u32 = 0;
            let mut vi = 0usize;
            for i in 0..n as usize {
                if i % 64 == 0 {
                    // SAFETY: `i / 64 < nb`.
                    unsafe { *boff.add(i / 64) = total };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
                    // SAFETY: `vi < nn`.
                    total = total.wrapping_add(unsafe { *vals.add(vi) as u32 });
                    vi += 1;
                }
            }
            // SAFETY: `nb - 1` is last slot.
            unsafe { *boff.add(nb - 1) = total };
            let hdr: [u32; 2] = [n as u32, total];
            let r2: Result<(), SiftError> = (|| {
                sb_append_raw(s, hdr.as_ptr().cast::<u8>(), 8)?;
                sb_append_raw(s, boff.cast::<u8>(), nb * 4)?;
                sb_pad8(s)?;
                let _ = put_cc_ints_impl(s, vals, nn, opt)?;
                rf.enc |= SIFT_CENC_LIST_LEN;
                Ok(())
            })();
            // SAFETY: `boff` was allocated by `scope_alloc_t`.
            unsafe { scope_free(boff.cast()) };
            r2?;
        } else if min_v == max_v {
            sb_append(s, &min_v.to_ne_bytes())?;
            rf.enc |= SIFT_CENC_INT_CONST;
        } else if (opt.framed || opt.framed_large) && nn >= (SIFT_FRAME_ROWS * 2) as c_int {
            let mut plain = sb_zeroed();
            sb_init(&mut plain)?;
            let enc_r = put_cc_ints_impl(&mut plain, vals, nn, opt);
            let enc = match enc_r {
                Ok(e) => e as u16,
                Err(e) => {
                    sb_free(&mut plain);
                    return Err(e);
                }
            };
            let r2 = if plain.len >= 16384 {
                let mut arg = IntFrameArg { vals, opt };
                let mut framed = sb_zeroed();
                sb_init(&mut framed)?;
                let st_res = crate::guard::host_try(|eb| {
                    // SAFETY: `sift_rs_frames_put` calls `put_int_frame_cb`.
                    unsafe {
                        sift_rs_frames_put(
                            &mut framed,
                            nn,
                            put_int_frame_cb,
                            (&mut arg as *mut IntFrameArg).cast(),
                            eb,
                        )
                    }
                });
                let fr = if let Err(e) = st_res {
                    Err(e)
                } else if opt.framed || (framed.len as u64) * 100 <= (plain.len as u64) * 115 {
                    rf.enc |= SIFT_CENC_INT_FOR | SIFT_ENC_FRAMED;
                    sb_append_raw(s, framed.data.cast::<u8>(), framed.len as usize)
                } else {
                    rf.enc |= enc;
                    sb_append_raw(s, plain.data.cast::<u8>(), plain.len as usize)
                };
                sb_free(&mut framed);
                fr
            } else {
                rf.enc |= enc;
                sb_append_raw(s, plain.data.cast::<u8>(), plain.len as usize)
            };
            sb_free(&mut plain);
            r2?;
        } else {
            rf.enc |= put_cc_ints_impl(s, vals, nn, opt)? as u16;
        }
        Ok(())
    })();
    // SAFETY: `vals` was allocated by `scope_alloc_t`.
    unsafe { scope_free(vals.cast()) };
    res
}
