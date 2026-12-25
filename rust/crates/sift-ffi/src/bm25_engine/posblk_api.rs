//! Direct C-ABI entrypoints for `SiftPosBuf` and `SiftPosBlk` encoding/streaming
//! (replaces `src/bm25/bridge/posblk.c`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::pg::BLCKSZ;
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_bm25::posting::posblk_stream::PosStreamBits;

use crate::bm25_engine::posblk::{
    sift_rs_posblk_encode, sift_rs_posblk_record_vec, sift_rs_vec_u8_free,
};
use crate::bm25_engine::query_api::{check_bm25, check_r3};
use crate::bm25_engine::{SIFT_POS_EVERY, SiftPosBlk, SiftPosBuf, SiftPosBytes};
use crate::c_host::{sift_host_buffile_read_exact, sift_host_buffile_seek};
use crate::flip1_bm25::pos_phrase::{
    sift_rs_posblk_bits_free, sift_rs_posblk_bits_gap, sift_rs_posblk_bits_new,
    sift_rs_posblk_bits_preamble, sift_rs_posblk_bits_take, sift_rs_posblk_stream_plan,
};
use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_current, r3_host_pfree, r3_host_repalloc,
    r3_host_spool_write, set_err,
};

const BLK_RAW: u8 = 0x80;
const SEEK_SET: i32 = 0;

/// Grows `out->v` to hold at least `n` `u32` positions (`sift_posbuf_grow`).
///
/// # Safety
/// `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_posbuf_grow(out: *mut SiftPosBuf, n: u32) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `out` is valid per caller contract.
    let st = unsafe {
        let cap = n.max(64).max((*out).cap.saturating_mul(2));
        let bytes = (cap as usize) * core::mem::size_of::<u32>();
        let mut nb: *mut c_void = ptr::null_mut();
        let ast = if (*out).v.is_null() {
            let cx = if (*out).mcxt.is_null() {
                r3_host_mcxt_current()
            } else {
                (*out).mcxt.cast::<c_void>()
            };
            r3_host_alloc(cx, bytes, false, false, &mut nb, &mut eb)
        } else {
            r3_host_repalloc((*out).v.cast(), bytes, false, &mut nb, &mut eb)
        };
        if ast == SiftStatus::Ok {
            (*out).v = nb.cast::<u32>();
            (*out).cap = cap;
        }
        ast
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

unsafe fn posbytes_grow(b: *mut SiftPosBytes, need: usize, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `b` is valid.
    unsafe {
        if need <= (*b).cap {
            return SiftStatus::Ok;
        }
        let want = if (*b).cap > usize::MAX / 2 {
            usize::MAX
        } else {
            need.max(1024).max((*b).cap * 2)
        };
        let mut nb: *mut c_void = ptr::null_mut();
        let st = if (*b).data.is_null() {
            let cx = if (*b).mcxt.is_null() {
                r3_host_mcxt_current()
            } else {
                (*b).mcxt.cast::<c_void>()
            };
            r3_host_alloc(cx, want, false, true, &mut nb, eb)
        } else {
            r3_host_repalloc((*b).data.cast(), want, true, &mut nb, eb)
        };
        if st == SiftStatus::Ok {
            (*b).data = nb.cast::<u8>();
            (*b).cap = want;
        }
        st
    }
}

unsafe fn append_vec_to_posbytes(
    out: *mut SiftPosBytes,
    vec: *mut u8,
    vlen: usize,
    vcap: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: grows `out`, copies bytes, and frees temporary Rust `Vec<u8>`.
    unsafe {
        let gst = posbytes_grow(out, (*out).len + vlen, eb);
        if gst == SiftStatus::Ok {
            if vlen > 0 {
                ptr::copy_nonoverlapping(vec, (*out).data.add((*out).len), vlen);
            }
            (*out).len += vlen;
        }
        sift_rs_vec_u8_free(vec, vlen, vcap);
        gst
    }
}

/// Encodes a raw position block into `out` (`sift_posblk_put`).
///
/// # Safety
/// `p[..len]` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_posblk_put(p: *const u8, len: usize, k: u32, out: *mut SiftPosBytes) {
    let mut vec: *mut u8 = ptr::null_mut();
    let mut vlen: usize = 0;
    let mut vcap: usize = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: encodes into a Rust `Vec<u8>`.
    let st = unsafe { sift_rs_posblk_encode(p, len, k, &mut vec, &mut vlen, &mut vcap, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    // SAFETY: grows `out`, copies encoded bytes, and frees temporary Rust `Vec<u8>`.
    let gst = unsafe { append_vec_to_posbytes(out, vec, vlen, vcap, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(gst, &eb) };
}

/// Decodes posting `i` of `bk` into `out` (`sift_posblk_record`).
///
/// # Safety
/// `bk` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_posblk_record(
    bk: *mut SiftPosBlk,
    i: u32,
    out: *mut SiftPosBytes,
) -> bool {
    let mut vec: *mut u8 = ptr::null_mut();
    let mut vlen: usize = 0;
    let mut vcap: usize = 0;
    // SAFETY: decodes one record into a temporary Rust `Vec<u8>`.
    let ok = unsafe { sift_rs_posblk_record_vec(bk, i, &mut vec, &mut vlen, &mut vcap) };
    if !ok {
        return false;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: grows `out`, copies decoded bytes, and frees temporary Rust `Vec<u8>`.
    let gst = unsafe { append_vec_to_posbytes(out, vec, vlen, vcap, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(gst, &eb) };
    true
}

/// Decodes all `k` records of a position block into `out` with end offsets in `lend` (`sift_posblk_leb`).
///
/// # Safety
/// `b[..len]`, `out`, and `lend[..k]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_posblk_leb(
    b: *const u8,
    len: u32,
    k: u32,
    out: *mut SiftPosBytes,
    lend: *mut usize,
) -> bool {
    let mut bk = core::mem::MaybeUninit::<SiftPosBlk>::zeroed();
    // SAFETY: opens `bk` over `b[..len]`.
    if unsafe { !crate::bm25_engine::posblk::sift_posblk_open(bk.as_mut_ptr(), b, len, k) } {
        return false;
    }
    // SAFETY: `bk` was initialized by `sift_posblk_open`.
    let bk = unsafe { bk.assume_init_mut() };
    for i in 0..k {
        // SAFETY: `bk`, `out`, and `lend[i]` are valid.
        unsafe {
            if !sift_posblk_record(bk, i, out) {
                return false;
            }
            *lend.add(i as usize) = (*out).len;
        }
    }
    true
}

unsafe fn pos_bits_flush(
    w: *mut PosStreamBits,
    dst: *mut c_void,
    pad: bool,
    flushed: &mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut vec: *mut u8 = ptr::null_mut();
    let mut vlen: usize = 0;
    let mut vcap: usize = 0;
    // SAFETY: drains bitwriter chunk and writes to spool.
    unsafe {
        sift_rs_posblk_bits_take(w, pad, &mut vec, &mut vlen, &mut vcap);
        let st = if vlen > 0 {
            r3_host_spool_write(dst, vec.cast(), vlen, eb)
        } else {
            SiftStatus::Ok
        };
        sift_rs_vec_u8_free(vec, vlen, vcap);
        *flushed = vlen as u64;
        st
    }
}

unsafe fn pos_file_leb(file: *mut HostBufFile, out_v: &mut u32, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut v: u32 = 0;
    let mut bits = 0u32;
    loop {
        let mut byte: u8 = 0;
        // SAFETY: reads 1 byte from `BufFile`.
        let st = unsafe { sift_host_buffile_read_exact(file, &mut byte, 1, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        if bits >= 35 {
            return set_err(
                eb,
                SiftStatus::ErrInvariant,
                "sift: invalid spooled position varint",
            );
        }
        v |= u32::from(byte & 0x7F) << bits;
        if (byte & 0x80) == 0 {
            *out_v = v;
            return SiftStatus::Ok;
        }
        bits += 7;
    }
}

unsafe fn pos_file_first_and_gaps(
    file: *mut HostBufFile,
    first_out: &mut u32,
    gaps_out: &mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut f = 0u32;
    // SAFETY: reads LEB128 header from `file`.
    let st = unsafe { pos_file_leb(file, &mut f, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let g = if (f & 1) != 0 {
        let mut gv = 0u32;
        // SAFETY: reads gap count LEB128 from `file`.
        let gst = unsafe { pos_file_leb(file, &mut gv, eb) };
        if gst != SiftStatus::Ok {
            return gst;
        }
        gv + 1
    } else {
        0
    };
    *first_out = f >> 1;
    *gaps_out = g;
    SiftStatus::Ok
}

unsafe fn pos_stream_gaps(
    src: *mut HostBufFile,
    k: u32,
    w: *mut PosStreamBits,
    dst: *mut c_void,
    kr: i32,
    upper: bool,
    flushed_out: &mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut flushed = 0u64;
    for _ in 0..k {
        let mut first = 0u32;
        let mut gaps = 0u32;
        // SAFETY: reads `(first, gaps)` header from `src`.
        let st = unsafe { pos_file_first_and_gaps(src, &mut first, &mut gaps, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        for j in 0..gaps {
            let mut gap = 0u32;
            // SAFETY: reads LEB128 gap from `src`.
            let gst = unsafe { pos_file_leb(src, &mut gap, eb) };
            if gst != SiftStatus::Ok {
                return gst;
            }
            // SAFETY: appends gap bits to bitwriter `w`.
            if unsafe { sift_rs_posblk_bits_gap(w, gap, kr, upper) } >= BLCKSZ {
                let mut f = 0u64;
                // SAFETY: flushes buffered bits to `dst`.
                let fst = unsafe { pos_bits_flush(w, dst, false, &mut f, eb) };
                if fst != SiftStatus::Ok {
                    return fst;
                }
                flushed += f;
            }
            if (j & 8191) == 0
                && let Err(ist) = check_interrupts(eb)
            {
                return ist;
            }
        }
    }
    *flushed_out = flushed;
    SiftStatus::Ok
}

pub(crate) unsafe fn posblk_stream_status(
    src: *mut c_void,
    dst: *mut c_void,
    len: usize,
    k: u32,
    written_out: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let file = src.cast::<HostBufFile>();
    // SAFETY: seeks `src` to start.
    let st = unsafe { sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if len <= 1024 * 1024 {
        let mut raw_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: allocates temporary buffer in `CurrentMemoryContext`.
        let ast = unsafe {
            r3_host_alloc(
                r3_host_mcxt_current(),
                len.max(1),
                false,
                false,
                &mut raw_ptr,
                eb,
            )
        };
        if ast != SiftStatus::Ok {
            return ast;
        }
        let raw = raw_ptr.cast::<u8>();
        if len > 0 {
            // SAFETY: reads raw block from `BufFile`.
            let rst = unsafe { sift_host_buffile_read_exact(file, raw, len, eb) };
            if rst != SiftStatus::Ok {
                // SAFETY: frees temp buffer.
                unsafe { r3_host_pfree(raw_ptr) };
                return rst;
            }
        }
        let mut vec: *mut u8 = ptr::null_mut();
        let mut vlen: usize = 0;
        let mut vcap: usize = 0;
        // SAFETY: encodes raw block in Rust.
        let est = unsafe { sift_rs_posblk_encode(raw, len, k, &mut vec, &mut vlen, &mut vcap, eb) };
        // SAFETY: frees temp buffer.
        unsafe { r3_host_pfree(raw_ptr) };
        if est != SiftStatus::Ok {
            return est;
        }
        // SAFETY: writes encoded block to `dst` and frees temp Rust `Vec<u8>`.
        let wst = unsafe {
            let wst = r3_host_spool_write(dst, vec.cast(), vlen, eb);
            sift_rs_vec_u8_free(vec, vlen, vcap);
            wst
        };
        if wst == SiftStatus::Ok {
            // SAFETY: writes output length.
            unsafe { *written_out = vlen };
        }
        return wst;
    }

    let mut first = [0u32; SIFT_POS_EVERY];
    let mut count = [0u32; SIFT_POS_EVERY];
    let mut ngaps: u32 = 0;
    let mut sum: u64 = 0;
    for i in 0..(k as usize) {
        let mut f = 0u32;
        let mut g = 0u32;
        // SAFETY: reads `(first, gaps)` header from `file`.
        let fst = unsafe { pos_file_first_and_gaps(file, &mut f, &mut g, eb) };
        if fst != SiftStatus::Ok {
            return fst;
        }
        first[i] = f;
        count[i] = g;
        ngaps += g;
        for j in 0..g {
            let mut gap = 0u32;
            // SAFETY: reads gap LEB128.
            let gst = unsafe { pos_file_leb(file, &mut gap, eb) };
            if gst != SiftStatus::Ok {
                return gst;
            }
            sum += u64::from(gap);
            if (j & 8191) == 0
                && let Err(ist) = check_interrupts(eb)
            {
                return ist;
            }
        }
    }

    let mut header: u8 = 0;
    let mut width: u32 = 0;
    let mut multi: u32 = 0;
    let mut kr: i32 = 0;
    // SAFETY: computes streaming bit-packing plan.
    let pack = unsafe {
        sift_rs_posblk_stream_plan(
            first.as_ptr(),
            count.as_ptr(),
            k,
            ngaps,
            sum,
            len,
            &mut header,
            &mut width,
            &mut multi,
            &mut kr,
        )
    };
    if !pack {
        // SAFETY: rewinds `file` and copies raw bytes to `dst`.
        let rst = unsafe { sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb) };
        if rst != SiftStatus::Ok {
            return rst;
        }
        let raw_hdr = BLK_RAW;
        // SAFETY: writes raw header byte.
        let hst = unsafe { r3_host_spool_write(dst, (&raw const raw_hdr).cast(), 1, eb) };
        if hst != SiftStatus::Ok {
            return hst;
        }
        let mut buf = [0u8; BLCKSZ];
        let mut left = len;
        while left > 0 {
            if let Err(ist) = check_interrupts(eb) {
                return ist;
            }
            let take = left.min(BLCKSZ);
            // SAFETY: copies chunk from `file` to `dst`.
            let cst = unsafe {
                let st1 = sift_host_buffile_read_exact(file, buf.as_mut_ptr(), take, eb);
                if st1 != SiftStatus::Ok {
                    st1
                } else {
                    r3_host_spool_write(dst, buf.as_ptr().cast(), take, eb)
                }
            };
            if cst != SiftStatus::Ok {
                return cst;
            }
            left -= take;
        }
        // SAFETY: writes output length.
        unsafe { *written_out = len + 1 };
        return SiftStatus::Ok;
    }

    // SAFETY: writes packed header byte to `dst`.
    let hst = unsafe { r3_host_spool_write(dst, (&raw const header).cast(), 1, eb) };
    if hst != SiftStatus::Ok {
        return hst;
    }
    let w = sift_rs_posblk_bits_new();
    // SAFETY: writes preamble into bitwriter `w`.
    unsafe {
        sift_rs_posblk_bits_preamble(
            w,
            header,
            width,
            multi,
            kr,
            first.as_ptr(),
            count.as_ptr(),
            k,
        );
    }
    let mut written: u64 = 0;
    if multi != 0 {
        if kr != 0 {
            // SAFETY: rewinds `file` for low-bits pass.
            let st1 = unsafe { sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb) };
            if st1 != SiftStatus::Ok {
                // SAFETY: frees bitwriter.
                unsafe { sift_rs_posblk_bits_free(w) };
                return st1;
            }
            let mut f = 0u64;
            // SAFETY: streams low bits of gaps.
            let st2 = unsafe { pos_stream_gaps(file, k, w, dst, kr, false, &mut f, eb) };
            if st2 != SiftStatus::Ok {
                // SAFETY: frees bitwriter.
                unsafe { sift_rs_posblk_bits_free(w) };
                return st2;
            }
            written += f;
        }
        // SAFETY: rewinds `file` for unary upper-bits pass.
        let st1 = unsafe { sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb) };
        if st1 != SiftStatus::Ok {
            // SAFETY: frees bitwriter.
            unsafe { sift_rs_posblk_bits_free(w) };
            return st1;
        }
        let mut f = 0u64;
        // SAFETY: streams upper unary bits of gaps.
        let st2 = unsafe { pos_stream_gaps(file, k, w, dst, kr, true, &mut f, eb) };
        if st2 != SiftStatus::Ok {
            // SAFETY: frees bitwriter.
            unsafe { sift_rs_posblk_bits_free(w) };
            return st2;
        }
        written += f;
    }
    let mut f = 0u64;
    // SAFETY: flushes final padded bytes and frees bitwriter.
    let fst = unsafe {
        let fst = pos_bits_flush(w, dst, true, &mut f, eb);
        sift_rs_posblk_bits_free(w);
        fst
    };
    if fst != SiftStatus::Ok {
        return fst;
    }
    written += f;
    // SAFETY: writes total output byte length.
    unsafe { *written_out = (1 + written) as usize };
    SiftStatus::Ok
}

/// Streams a `BufFile`-spooled raw position block into `dst` (`sift_posblk_stream`).
///
/// # Safety
/// `src` and `dst` must be valid `BufFile` and `SiftSpool` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_posblk_stream(
    src: *mut c_void,
    dst: *mut c_void,
    len: usize,
    k: u32,
) -> usize {
    let mut written: usize = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to zero-Drop-on-exit inner helper.
    let st = unsafe { posblk_stream_status(src, dst, len, k, &mut written, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    written
}
