//! C-ABI FFI exports for Format 1 column chunks (`src/col/f1/enc/enc.h`),
//! replacing `src/col/f1/chunk.c`.

use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLTAG_BOOLEAN;
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::col::SIFT_COLTAG_MAX;
use sift_abi::col::SIFT_COLTAG_NUMBER;
use sift_abi::col::SIFT_COLTAG_OVF_MAX;
use sift_abi::col::SIFT_COLTAG_STRING;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::{CcChunk, decode_strs};
pub(crate) use sift_f1_store::chunk_codec::{
    bitmap_count_words, decode_for_i64 as decode_for_i64_safe, decode_for_sel_i64, istr_split_slice,
};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::{SiftCDictC, sift_cdict_create, sift_rs_cdict_intern};
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::f1::core::{
    SIFT_COL_PAD, SIFT_COLC_KINDS, SIFT_COLC_NULLS, SIFT_COLC_OVF, SIFT_COLC_TAGS, SIFT_COLENC_CC,
    SIFT_COLENC_CONST, SIFT_COLENC_FOR, SIFT_COLENC_ISTR, SIFT_COLENC_STRS, SiftCChunkC, bit_test,
    codec_paylen, codec_valid, swar_popcount64, tags_bytes, words_of,
};

const CHUNK_HEAD: usize = 16;
const CHUNK_MAX_N: u32 = 1u32 << 28;
const KINDS_ALLOWED: u64 = (1u64 << SIFT_COLTAG_STRING)
    | (1u64 << SIFT_COLTAG_NUMBER)
    | (1u64 << SIFT_COLTAG_BOOLEAN)
    | (1u64 << SIFT_COLTAG_JNULL);

#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}

/// Splits an inline string chunk payload into prefix codec blob and string list (`istr_split`).
///
/// # Safety
/// `c` must point to a valid `SiftCChunkC`; output pointers must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn istr_split(
    c: *const SiftCChunkC,
    pre: *mut *const u8,
    prelen: *mut u32,
    strs: *mut *const u8,
    strslen: *mut u32,
) -> bool {
    if c.is_null() || pre.is_null() || prelen.is_null() || strs.is_null() || strslen.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    if cr.payload.is_null() {
        return false;
    }
    // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
    let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
    let Some((p, s)) = istr_split_slice(pl) else {
        return false;
    };
    // SAFETY: caller guarantees valid writable output pointers.
    unsafe {
        *pre = p.as_ptr();
        *prelen = p.len() as u32;
        *strs = s.as_ptr();
        *strslen = s.len() as u32;
    }
    true
}

/// Counts set bits in the first `n` bits of `bits` (`bitmap_count`).
///
/// # Safety
/// `bits` must be readable for `words_of(n)` words when `n > 0`.
pub unsafe fn bitmap_count(bits: *const u64, n: u32) -> u32 {
    if bits.is_null() || n == 0 {
        return 0;
    }
    let nw = words_of(n);
    // SAFETY: caller guarantees `bits` has `nw` readable words.
    let s = unsafe { slice::from_raw_parts(bits, nw) };
    bitmap_count_words(s, n)
}

#[inline]
fn tag_nibble(tags: &[u8], k: usize) -> u8 {
    (tags[k / 2] >> ((k % 2) * 4)) & 0xF
}

fn decode_for_i64(payload: &[u8], bits: u8, base: i64, n: usize, dst: &mut [i64]) {
    decode_for_i64_safe(payload, bits, base, &mut dst[..n]);
}

#[inline]
pub(crate) fn unpack_lsb_at(payload: &[u8], bits: u32, idx: usize) -> u32 {
    let bitpos = (idx as u64) * u64::from(bits);
    let byte_at = (bitpos >> 3) as usize;
    let shift = (bitpos & 7) as u32;
    let mask = (1u64 << bits) - 1;
    let w = if byte_at + 8 <= payload.len() {
        let b = &payload[byte_at..byte_at + 8];
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    } else {
        let mut acc = 0u64;
        for (k, &byte) in payload[byte_at..].iter().enumerate() {
            acc |= u64::from(byte) << (8 * k);
        }
        acc
    };
    ((w >> shift) & mask) as u32
}

pub(crate) fn decode_strs_inner(cr: &SiftCChunkC) -> Result<(Vec<u32>, Vec<u8>), SiftError> {
    if cr.enc != SIFT_COLENC_STRS && cr.enc != SIFT_COLENC_ISTR {
        return Err(corrupt_data(format!(
            "invalid column chunk: encoding {} holds no strings",
            cr.enc
        )));
    }
    if cr.payload.is_null() {
        return Err(corrupt_data("invalid column chunk: null string payload"));
    }
    // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
    let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
    let str_blob = if cr.enc == SIFT_COLENC_ISTR {
        let Some((_, s)) = istr_split_slice(pl) else {
            return Err(corrupt_data(
                "invalid column chunk: the inline text payload is malformed",
            ));
        };
        s
    } else {
        pl
    };
    decode_strs(str_blob, cr.n, &CAbiHost)
}

pub(crate) fn decode_chunk_i64_inner(cr: &SiftCChunkC, dst: &mut [i64]) -> Result<(), SiftError> {
    let n = cr.n as usize;
    match cr.enc {
        SIFT_COLENC_STRS | SIFT_COLENC_ISTR => {
            let (off, _) = decode_strs_inner(cr)?;
            for i in 0..n {
                dst[i] = i64::from(off[i + 1] - off[i]);
            }
        }
        SIFT_COLENC_CC => {
            // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
            let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
            let cc = CcChunk::open_rows(pl, false, cr.n, &CAbiHost)?;
            cc.decode(&mut dst[..n])?;
        }
        SIFT_COLENC_CONST => {
            dst[..n].fill(cr.base);
        }
        SIFT_COLENC_FOR => {
            // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
            let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
            decode_for_i64(pl, cr.bits, cr.base, n, dst);
        }
        _ => {
            // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
            let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
            let bits = u32::from(cr.bits);
            for (i, slot) in dst[..n].iter_mut().enumerate() {
                let u = unpack_lsb_at(pl, bits, i);
                *slot = cr.base.wrapping_add(i64::from(u));
            }
        }
    }
    // SAFETY: `cr.nulls` is null or covers `cr.n` lanes of `dst`.
    unsafe { super::zero_null_lanes(cr.nulls, cr.n, dst, 0i64) };
    Ok(())
}

/// Rust backend for `sift_cchunk_strs` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` must be valid; `mcxt` must be null or valid `MemoryContext`; `off_out` and `bytes_out`
/// must be writable; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cchunk_strs(
    c: *const SiftCChunkC,
    mcxt: *mut HostMemCtx,
    off_out: *mut *mut u32,
    bytes_out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if c.is_null() || off_out.is_null() || bytes_out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_cchunk_strs: null pointer".to_owned(),
            });
        }
        // SAFETY: caller guarantees valid `c`.
        let cr = unsafe { &*c };
        let (off, bytes) = decode_strs_inner(cr)?;
        // SAFETY: allocates offset array in `mcxt`.
        let off_ptr =
            unsafe { host_alloc(mcxt, off.len() * size_of::<u32>(), 4, false) }.cast::<u32>();
        if off_ptr.is_null() {
            return Err(SiftError::Oom {
                msg: "out of memory allocating string offsets".to_owned(),
                hint: String::new(),
            });
        }
        // SAFETY: `off_ptr` has `off.len()` writable u32s.
        unsafe { ptr::copy_nonoverlapping(off.as_ptr(), off_ptr, off.len()) };
        // SAFETY: allocates byte buffer in `mcxt` (+1 for trailing NUL parity).
        let bytes_ptr = unsafe { host_alloc(mcxt, bytes.len() + 1, 1, false) }.cast::<u8>();
        if bytes_ptr.is_null() {
            return Err(SiftError::Oom {
                msg: "out of memory allocating string bytes".to_owned(),
                hint: String::new(),
            });
        }
        if !bytes.is_empty() {
            // SAFETY: `bytes_ptr` has `bytes.len() + 1` writable bytes.
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), bytes_ptr, bytes.len()) };
        }
        // SAFETY: index `bytes.len()` is within allocated capacity.
        unsafe {
            *bytes_ptr.add(bytes.len()) = 0;
            *off_out = off_ptr;
            *bytes_out = bytes_ptr.cast::<c_char>();
        }
        Ok(())
    })
}

/// Rust backend for `sift_cchunk_istr_codes` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c`, `dict_out`, `out`, `hit_out` must be valid; `idx` must hold `m` entries when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cchunk_istr_codes(
    c: *const SiftCChunkC,
    mcxt: *mut HostMemCtx,
    idx: *const u32,
    m: u32,
    dict_out: *mut *mut SiftCDictC,
    out: *mut SiftCChunkC,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if c.is_null() || dict_out.is_null() || out.is_null() || hit_out.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `c`, `dict_out`, `out`, `hit_out`.
        let cr = unsafe { &*c };
        // SAFETY: writable output pointers.
        unsafe {
            *out = *cr;
            *dict_out = ptr::null_mut();
            *hit_out = false;
        }
        if cr.enc != SIFT_COLENC_ISTR {
            return Ok(());
        }
        let (off, bytes) = decode_strs_inner(cr)?;
        // SAFETY: `mcxt` is valid or null.
        let dict = unsafe { sift_cdict_create(mcxt) };
        if dict.is_null() {
            return Err(SiftError::Oom {
                msg: "out of memory creating inline dictionary".to_owned(),
                hint: String::new(),
            });
        }
        let n = cr.n as usize;
        // SAFETY: allocates zeroed codes buffer in `mcxt`.
        let codes_ptr =
            unsafe { host_alloc(mcxt, n * size_of::<u32>() + SIFT_COL_PAD, 8, true) }.cast::<u32>();
        if codes_ptr.is_null() {
            return Err(SiftError::Oom {
                msg: "out of memory allocating inline codes".to_owned(),
                hint: String::new(),
            });
        }
        // SAFETY: `codes_ptr` has `n` writable u32s.
        let codes = unsafe { slice::from_raw_parts_mut(codes_ptr, n) };
        let count = if !idx.is_null() { m as usize } else { n };
        for k in 0..count {
            let i = if !idx.is_null() {
                // SAFETY: `idx` has `m` entries when non-null.
                unsafe { *idx.add(k) }
            } else {
                k as u32
            };
            // SAFETY: `cr.nulls` covers `cr.n` bits when non-null.
            if !unsafe { bit_test(cr.nulls, i) } {
                let s0 = off[i as usize] as usize;
                let s1 = off[i as usize + 1] as usize;
                let mut ieb = SiftErrBuf::zeroed();
                // SAFETY: `dict` is valid and `bytes[s0..s1]` is readable.
                let code = unsafe {
                    sift_rs_cdict_intern(
                        dict,
                        bytes.as_ptr().add(s0).cast::<c_char>(),
                        (s1 - s0) as u32,
                        &mut ieb,
                    )
                };
                if code == u32::MAX && ieb.status != SiftStatus::Ok as u32 {
                    return Err(SiftError::from_err_buf(
                        SiftStatus::from_u32(ieb.status),
                        &ieb,
                    ));
                }
                codes[i as usize] = code;
            }
        }
        // SAFETY: `dict_out`, `out`, `hit_out` are writable.
        unsafe {
            *dict_out = dict;
            (*out).enc = SIFT_COLENC_FOR;
            (*out).bits = 32;
            (*out).base = 0;
            (*out).payload = codes_ptr.cast::<u8>();
            (*out).paylen = cr.n * (size_of::<u32>() as u32);
            *hit_out = true;
        }
        Ok(())
    })
}

/// Validates and parses a Format 1 chunk view (`sift_cchunk_parse`).
///
/// # Safety
/// `p` must be readable for `len` bytes; `c` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cchunk_parse(p: *const u8, len: u32, c: *mut SiftCChunkC) -> bool {
    if p.is_null() || c.is_null() || (len as usize) < CHUNK_HEAD || ((p as usize) & 7) != 0 {
        return false;
    }
    // SAFETY: caller guarantees `p` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(p, len as usize) };
    let mut chunk = SiftCChunkC {
        enc: raw[0],
        bits: raw[1],
        flags: raw[2],
        n: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
        base: i64::from_le_bytes([
            raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
        ]),
        ..SiftCChunkC::zeroed()
    };
    let all_flags = SIFT_COLC_NULLS | SIFT_COLC_OVF | SIFT_COLC_TAGS | SIFT_COLC_KINDS;
    if (chunk.flags & !all_flags) != 0
        || ((chunk.flags & SIFT_COLC_OVF) != 0 && (chunk.flags & SIFT_COLC_NULLS) == 0)
        || ((chunk.flags & SIFT_COLC_TAGS) != 0 && (chunk.flags & SIFT_COLC_OVF) == 0)
        || !codec_valid(chunk.enc, chunk.bits)
        || chunk.n > CHUNK_MAX_N
    {
        return false;
    }
    let words = words_of(chunk.n);
    let mut pos = CHUNK_HEAD;
    let bm_bytes = words * 8;
    for (flag, slot) in [
        (SIFT_COLC_NULLS, &mut chunk.nulls),
        (SIFT_COLC_OVF, &mut chunk.ovf),
    ] {
        if (chunk.flags & flag) != 0 {
            if pos + bm_bytes > raw.len() {
                return false;
            }
            // SAFETY: `p` is 8-byte aligned and `pos` is a multiple of 8.
            *slot = unsafe { p.add(pos) }.cast::<u64>();
            pos += bm_bytes;
        }
    }
    if (chunk.flags & SIFT_COLC_TAGS) != 0 {
        if pos > raw.len() {
            return false;
        }
        // SAFETY: `chunk.ovf` was bounds-checked above.
        let nov = unsafe { bitmap_count(chunk.ovf, chunk.n) };
        let tb = tags_bytes(nov);
        if pos + tb > raw.len() {
            return false;
        }
        // SAFETY: `pos <= raw.len()`.
        chunk.tags = unsafe { p.add(pos) };
        pos += tb;
    }
    if (chunk.flags & SIFT_COLC_KINDS) != 0 {
        if pos + 8 > raw.len() {
            return false;
        }
        let head = u64::from_le_bytes([
            raw[pos],
            raw[pos + 1],
            raw[pos + 2],
            raw[pos + 3],
            raw[pos + 4],
            raw[pos + 5],
            raw[pos + 6],
            raw[pos + 7],
        ]);
        pos += 8;
        chunk.kmask = head as u8;
        if head != u64::from(chunk.kmask) || head == 0 || (head & !KINDS_ALLOWED) != 0 {
            return false;
        }
        for tag in 1..=(SIFT_COLTAG_MAX as usize) {
            if ((chunk.kmask >> tag) & 1) != 0 {
                if pos + words * 8 > raw.len() {
                    return false;
                }
                // SAFETY: `pos` is 8-byte aligned and bounds-checked.
                chunk.kind[tag] = unsafe { p.add(pos) }.cast::<u64>();
                pos += words * 8;
            }
        }
    }
    let whole = matches!(
        chunk.enc,
        SIFT_COLENC_CC | SIFT_COLENC_STRS | SIFT_COLENC_ISTR
    );
    let paylen_u64 = if whole {
        if pos <= raw.len() {
            (raw.len() - pos) as u64
        } else {
            0
        }
    } else {
        codec_paylen(chunk.enc, chunk.bits, chunk.n)
    };
    if (pos as u64) + paylen_u64 > (raw.len() as u64)
        || (whole && (paylen_u64 == 0 || !paylen_u64.is_multiple_of(8) || chunk.n == 0))
    {
        return false;
    }
    chunk.paylen = paylen_u64 as u32;
    // SAFETY: `pos <= raw.len()`.
    chunk.payload = unsafe { p.add(pos) };
    if chunk.enc == SIFT_COLENC_ISTR
        && istr_split_slice(&raw[pos..pos + (chunk.paylen as usize)]).is_none()
    {
        return false;
    }
    if !chunk.n.is_multiple_of(64) {
        let tail = !0u64 << (chunk.n % 64);
        if !chunk.nulls.is_null() {
            // SAFETY: `chunk.nulls` has `words` words.
            let last = unsafe { *chunk.nulls.add(words - 1) };
            if (last & tail) != 0 {
                return false;
            }
        }
        if !chunk.ovf.is_null() {
            // SAFETY: `chunk.ovf` has `words` words.
            let last = unsafe { *chunk.ovf.add(words - 1) };
            if (last & tail) != 0 {
                return false;
            }
        }
    }
    if !chunk.ovf.is_null() {
        // SAFETY: `chunk.ovf` and `chunk.nulls` each have `words` words.
        let ovf_s = unsafe { slice::from_raw_parts(chunk.ovf, words) };
        // SAFETY: `chunk.nulls` is non-null whenever `chunk.ovf` is non-null.
        let nul_s = unsafe { slice::from_raw_parts(chunk.nulls, words) };
        for w in 0..words {
            if (ovf_s[w] & !nul_s[w]) != 0 {
                return false;
            }
        }
    }
    if !chunk.tags.is_null() {
        // SAFETY: `chunk.ovf` is non-null when `chunk.tags` is non-null.
        let nov = unsafe { bitmap_count(chunk.ovf, chunk.n) } as usize;
        let tb = tags_bytes(nov as u32);
        // SAFETY: `chunk.tags` has `tb` readable bytes.
        let tslice = unsafe { slice::from_raw_parts(chunk.tags, tb) };
        for k in 0..nov {
            if tag_nibble(tslice, k) > SIFT_COLTAG_OVF_MAX {
                return false;
            }
        }
        for k in nov..(tb * 2) {
            if tag_nibble(tslice, k) != 0 {
                return false;
            }
        }
    }
    for tag in 1..=(SIFT_COLTAG_MAX as usize) {
        if chunk.kind[tag].is_null() {
            continue;
        }
        let mut any = 0u64;
        // SAFETY: `chunk.kind[tag]` has `words` words.
        let ks = unsafe { slice::from_raw_parts(chunk.kind[tag], words) };
        for (w, &m) in ks.iter().enumerate() {
            let nul = if !chunk.nulls.is_null() {
                // SAFETY: `chunk.nulls` has `words` words when non-null.
                unsafe { *chunk.nulls.add(w) }
            } else {
                0
            };
            let ovf = if !chunk.ovf.is_null() {
                // SAFETY: `chunk.ovf` has `words` words when non-null.
                unsafe { *chunk.ovf.add(w) }
            } else {
                0
            };
            let bad_tail = w == (chunk.n / 64) as usize
                && !chunk.n.is_multiple_of(64)
                && (m >> (chunk.n % 64)) != 0;
            let bad_null = if tag == (SIFT_COLTAG_JNULL as usize) {
                (m & !nul) != 0
            } else {
                (m & nul) != 0
            };
            if bad_tail || (m & ovf) != 0 || bad_null {
                return false;
            }
            for o in 1..tag {
                if !chunk.kind[o].is_null() {
                    // SAFETY: `chunk.kind[o]` has `words` words.
                    let om = unsafe { *chunk.kind[o].add(w) };
                    if (m & om) != 0 {
                        return false;
                    }
                }
            }
            any |= m;
        }
        if any == 0 {
            return false;
        }
    }
    // SAFETY: caller guarantees `c` is writable.
    unsafe { *c = chunk };
    true
}

/// Returns the JSON type tag of overflow slot `slot` (`sift_cchunk_ovf_tag`).
///
/// # Safety
/// `c` must point to a valid `SiftCChunkC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cchunk_ovf_tag(c: *const SiftCChunkC, slot: u32) -> u8 {
    if c.is_null() {
        return SIFT_COLTAG_UNKNOWN;
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    // SAFETY: `cr.ovf` covers `cr.n` bits when non-null.
    if cr.tags.is_null() || !unsafe { bit_test(cr.ovf, slot) } {
        return SIFT_COLTAG_UNKNOWN;
    }
    let mut k = 0u32;
    let sw = (slot / 64) as usize;
    for w in 0..sw {
        // SAFETY: `w < sw < words_of(cr.n)`.
        k += swar_popcount64(unsafe { *cr.ovf.add(w) });
    }
    // SAFETY: `sw < words_of(cr.n)`.
    let cur = unsafe { *cr.ovf.add(sw) };
    k += swar_popcount64(cur & ((1u64 << (slot % 64)) - 1));
    // SAFETY: `k` is within the overflow tag nibble count.
    let byte = unsafe { *cr.tags.add((k / 2) as usize) };
    (byte >> ((k % 2) * 4)) & 0xF
}

/// Unpacks every slot's tag byte into `dst[0..c.n]` (`sift_cchunk_tags`).
///
/// # Safety
/// `c` must be valid; `dst` must hold `c.n` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cchunk_tags(c: *const SiftCChunkC, dst: *mut u8) -> bool {
    if c.is_null() || dst.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    if cr.tags.is_null() && cr.kmask == 0 {
        return false;
    }
    // SAFETY: caller guarantees `dst` has `cr.n` writable bytes.
    let out = unsafe { slice::from_raw_parts_mut(dst, cr.n as usize) };
    out.fill(0);
    let nw = words_of(cr.n);
    if !cr.tags.is_null() && !cr.ovf.is_null() {
        let mut k = 0usize;
        // SAFETY: `cr.ovf` has `nw` readable words.
        let ovf = unsafe { slice::from_raw_parts(cr.ovf, nw) };
        for (w, &word) in ovf.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let tz = m.trailing_zeros() as usize;
                // SAFETY: `k / 2` is within the tag nibble array.
                let byte = unsafe { *cr.tags.add(k / 2) };
                out[w * 64 + tz] = (byte >> ((k % 2) * 4)) & 0xF;
                k += 1;
                m &= m - 1;
            }
        }
    }
    for tag in 1..=(SIFT_COLTAG_MAX as usize) {
        if cr.kind[tag].is_null() {
            continue;
        }
        // SAFETY: `cr.kind[tag]` has `nw` readable words.
        let ks = unsafe { slice::from_raw_parts(cr.kind[tag], nw) };
        for (w, &word) in ks.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let tz = m.trailing_zeros() as usize;
                out[w * 64 + tz] = tag as u8;
                m &= m - 1;
            }
        }
    }
    true
}

/// Writes the bitmap of slots carrying `tag` into `bits` (`sift_cchunk_tag_bits`).
///
/// # Safety
/// `c` must be valid; `bits` must hold `words_of(c.n)` writable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cchunk_tag_bits(c: *const SiftCChunkC, tag: u8, bits: *mut u64) {
    if c.is_null() || bits.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    let nw = words_of(cr.n);
    // SAFETY: caller guarantees `bits` holds `nw` writable words.
    let out = unsafe { slice::from_raw_parts_mut(bits, nw) };
    out.fill(0);
    if !cr.ovf.is_null() {
        let mut k = 0usize;
        // SAFETY: `cr.ovf` holds `nw` readable words.
        let ovf = unsafe { slice::from_raw_parts(cr.ovf, nw) };
        for (w, &word) in ovf.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let t = if !cr.tags.is_null() {
                    // SAFETY: `k / 2` is within the tag nibble array.
                    let byte = unsafe { *cr.tags.add(k / 2) };
                    (byte >> ((k % 2) * 4)) & 0xF
                } else {
                    SIFT_COLTAG_UNKNOWN
                };
                if t == tag {
                    out[w] |= m & m.wrapping_neg();
                }
                k += 1;
                m &= m - 1;
            }
        }
    }
    let tidx = usize::from(tag);
    if tag != SIFT_COLTAG_UNKNOWN && tidx <= (SIFT_COLTAG_MAX as usize) && !cr.kind[tidx].is_null()
    {
        // SAFETY: `cr.kind[tidx]` holds `nw` readable words.
        let ks = unsafe { slice::from_raw_parts(cr.kind[tidx], nw) };
        for w in 0..nw {
            out[w] |= ks[w];
        }
    }
}
