//! Live Rust FFI implementation replacing `src/col/f2/scope/delta_journal.c`,
//! wired into `sift_f2_scope_store::delta_journal` and `sift_f2_wire::crc`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_journal::{
    SIFT_SCOPE_DELTA_MAGIC, SIFT_SCOPE_DELTA_VER, SIFT_SCOPE_DJ_INLINE_CAP, SIFT_SCOPE_DJ_LZ4,
    SIFT_SCOPE_DJ_ZSTD,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use super::{
    CScopeDeltaJournalHdr, INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE, host_palloc, host_pfree,
    status_to_err,
};
use crate::c_host::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_lz4_decompress,
    sift_host_zstd_compress, sift_host_zstd_decompress,
};
use crate::ffi_guard;
use crate::r3_col_ffi::compress::sift_colz_compress;

use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

use super::dj_rt::sift_f2b_hook_dj_corrupt;
use super::dj_rt::sift_f2b_hook_dj_open_attach;
use super::dj_rt::sift_f2b_hook_dj_read_sec;
use super::dj_rt::sift_f2b_hook_dj_sec_info;
use super::dj_rt::sift_f2b_hook_dj_verify_finish;
use super::dj_rt::sift_f2b_hook_dj_write_base_info;
use super::dj_rt::sift_f2b_hook_dj_write_commit;

fn read_dj_hdr_inner(
    rel: *mut c_void,
    part: *const c_void,
    out: &mut CScopeDeltaJournalHdr,
) -> Result<bool, SiftError> {
    let mut sec_len = 0u64;
    let mut has_sec = false;
    // SAFETY: pure section lookup on `part`.
    unsafe { sift_f2b_hook_dj_sec_info(part, &mut sec_len, &mut has_sec) };
    if !has_sec || sec_len < size_of::<CScopeDeltaJournalHdr>() as u64 {
        return Ok(false);
    }
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_f2b_hook_dj_read_sec` guards PG section read in `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_dj_read_sec(
                rel,
                part,
                0,
                size_of::<CScopeDeltaJournalHdr>() as u64,
                (out as *mut CScopeDeltaJournalHdr).cast::<c_void>(),
                eb,
            )
        }
    })?;
    let valid = out.magic == SIFT_SCOPE_DELTA_MAGIC
        && out.version == SIFT_SCOPE_DELTA_VER
        && (out.flags & !(SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD)) == 0
        && out.base_header_blk != INVALID_BLOCK_NUMBER
        && out.base_part_gen != 0
        && out.raw_len != 0
        && (out.raw_len as usize) <= MAX_ALLOC_SIZE
        && (size_of::<CScopeDeltaJournalHdr>() as u64) + u64::from(out.comp_len) == sec_len;
    Ok(valid)
}

fn decode_dj_payload_palloc(
    rel: *mut c_void,
    part: *const c_void,
    hdr: &CScopeDeltaJournalHdr,
) -> Result<*mut u8, SiftError> {
    let raw_len = hdr.raw_len as usize;
    let raw_ptr = host_palloc(raw_len, false)?.cast::<u8>();
    let hdr_sz = size_of::<CScopeDeltaJournalHdr>() as u64;
    let mut eb = SiftErrBuf::zeroed();

    if (hdr.flags & (SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD)) != 0 {
        let is_zstd = (hdr.flags & SIFT_SCOPE_DJ_ZSTD) != 0;
        let alg = if is_zstd {
            i32::from(SIFT_CC_ALG_ZSTD)
        } else {
            i32::from(SIFT_CC_ALG_LZ4)
        };
        let mut comp = vec![0u8; (hdr.comp_len as usize).max(1)];
        // SAFETY: guarded section read in `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2b_hook_dj_read_sec(
                rel,
                part,
                hdr_sz,
                u64::from(hdr.comp_len),
                comp.as_mut_ptr().cast::<c_void>(),
                &mut eb,
            )
        };
        if let Err(e) = status_to_err(st, &eb) {
            // SAFETY: `raw_ptr` came from `host_palloc`.
            unsafe { host_pfree(raw_ptr.cast::<c_void>()) };
            return Err(e);
        }
        // SAFETY: guarded codec requirement check in `SIFT_HOST_TRY`.
        let rst = unsafe {
            super::chunk_tree_read::sift_f2b_hook_colz_require(
                alg,
                c"scope delta journal".as_ptr(),
                &mut eb,
            )
        };
        if let Err(e) = status_to_err(rst, &eb) {
            // SAFETY: `raw_ptr` came from `host_palloc`.
            unsafe { host_pfree(raw_ptr.cast::<c_void>()) };
            return Err(e);
        }
        let dst_st = if is_zstd {
            // SAFETY: `comp` and `raw_ptr` have valid lengths.
            unsafe {
                sift_host_zstd_decompress(
                    comp.as_ptr(),
                    hdr.comp_len as usize,
                    raw_ptr,
                    raw_len,
                    &mut eb,
                )
            }
        } else {
            // SAFETY: `comp` and `raw_ptr` have valid lengths.
            unsafe {
                sift_host_lz4_decompress(
                    comp.as_ptr(),
                    hdr.comp_len as usize,
                    raw_ptr,
                    raw_len,
                    &mut eb,
                )
            }
        };
        if dst_st != SiftStatus::Ok {
            // SAFETY: `raw_ptr` came from `host_palloc`.
            unsafe { host_pfree(raw_ptr.cast::<c_void>()) };
            return Ok(ptr::null_mut());
        }
    } else {
        if hdr.comp_len != hdr.raw_len {
            // SAFETY: `raw_ptr` came from `host_palloc`.
            unsafe { host_pfree(raw_ptr.cast::<c_void>()) };
            return Ok(ptr::null_mut());
        }
        // SAFETY: guarded section read in `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2b_hook_dj_read_sec(
                rel,
                part,
                hdr_sz,
                u64::from(hdr.raw_len),
                raw_ptr.cast::<c_void>(),
                &mut eb,
            )
        };
        if let Err(e) = status_to_err(st, &eb) {
            // SAFETY: `raw_ptr` came from `host_palloc`.
            unsafe { host_pfree(raw_ptr.cast::<c_void>()) };
            return Err(e);
        }
    }
    // SAFETY: `raw_ptr` holds `raw_len` initialized bytes.
    let raw_slice = unsafe { slice::from_raw_parts(raw_ptr, raw_len) };
    if crc32c(raw_slice) != hdr.crc32c {
        // SAFETY: `raw_ptr` came from `host_palloc`.
        unsafe { host_pfree(raw_ptr.cast::<c_void>()) };
        return Ok(ptr::null_mut());
    }
    Ok(raw_ptr)
}

/// Replaces `sift_scope_dj_read_hdr` (`src/col/f2/scope/delta_journal.c`).
///
/// # Safety
/// `rel`, `part`, `out`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_dj_read_hdr(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut CScopeDeltaJournalHdr,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out` is a writable `ScopeDeltaJournalHdr *`.
        let out_ref = unsafe { &mut *out };
        let ok = read_dj_hdr_inner(rel, part, out_ref)?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// Replaces `sift_scope_dj_open` (`src/col/f2/scope/delta_journal.c`).
///
/// # Safety
/// `rel`, `part`, `m`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_dj_open(
    rel: *mut c_void,
    part: *const c_void,
    m: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut hdr = CScopeDeltaJournalHdr::default();
        if !read_dj_hdr_inner(rel, part, &mut hdr)? {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let raw = decode_dj_payload_palloc(rel, part, &hdr)?;
        if raw.is_null() {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_dj_open_attach` opens base ctree + overlay inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_dj_open_attach(rel, &raw const hdr, raw, m, flags, &mut ok, eb) }
        })?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// Replaces `sift_scope_dj_verify` (`src/col/f2/scope/delta_journal.c`).
///
/// # Safety
/// `rel`, `part`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_dj_verify(
    rel: *mut c_void,
    part: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut hdr = CScopeDeltaJournalHdr::default();
        if !read_dj_hdr_inner(rel, part, &mut hdr)? {
            return crate::guard::host_try(|eb| {
                // SAFETY: raises `SIFT_SEG_CORRUPT` via `SIFT_HOST_TRY`.
                unsafe {
                    sift_f2b_hook_dj_corrupt(
                        rel,
                        part,
                        c"Invalid scope delta journal header.".as_ptr(),
                        eb,
                    )
                }
            });
        }
        let raw = decode_dj_payload_palloc(rel, part, &hdr)?;
        if raw.is_null() {
            return crate::guard::host_try(|eb| {
                // SAFETY: raises `SIFT_SEG_CORRUPT` via `SIFT_HOST_TRY`.
                unsafe {
                    sift_f2b_hook_dj_corrupt(
                        rel,
                        part,
                        c"Damaged scope delta journal payload.".as_ptr(),
                        eb,
                    )
                }
            });
        }
        crate::guard::host_try(|eb| {
            // SAFETY: validates decoded object and base ctree inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_dj_verify_finish(rel, part, &raw const hdr, raw, eb) }
        })
    })
}

/// Replaces `sift_scope_dj_write` (`src/col/f2/scope/delta_journal.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_dj_write(
    storage: *const c_void,
    ord: i32,
    old: *const c_void,
    raw: *const u8,
    raw_len: u32,
    nkeys: u32,
    part_gen: u64,
    total_nkeys: u32,
    ref_out: *mut c_void,
    summary: *mut c_void,
    started: u64,
    wrote_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if raw.is_null() || raw_len == 0 {
            // SAFETY: `wrote_out` is writable.
            unsafe { *wrote_out = false };
            return Ok(());
        }
        let mut base_gen = 0u64;
        let mut base_blk = INVALID_BLOCK_NUMBER;
        let mut base_nbytes = 0u32;
        let mut ok = false;
        // SAFETY: pure field inspection on `old`.
        unsafe {
            sift_f2b_hook_dj_write_base_info(
                old,
                &mut base_gen,
                &mut base_blk,
                &mut base_nbytes,
                &mut ok,
            );
        }
        if !ok || base_blk == INVALID_BLOCK_NUMBER || base_gen == 0 {
            // SAFETY: `wrote_out` is writable.
            unsafe { *wrote_out = false };
            return Ok(());
        }

        // SAFETY: `raw` points to `raw_len` readable bytes.
        let raw_slice = unsafe { slice::from_raw_parts(raw, raw_len as usize) };
        let mut comp_vec: Vec<u8> = Vec::new();
        let mut comp_flag = 0u16;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_host_colz_available` is a pure availability query.
        let has_zstd = unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) };
        // SAFETY: `sift_host_colz_available` is a pure availability query.
        let has_lz4 = !has_zstd && unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) };
        if has_zstd || has_lz4 {
            let (alg, flag) = if has_zstd {
                (SIFT_CC_ALG_ZSTD, SIFT_SCOPE_DJ_ZSTD)
            } else {
                (SIFT_CC_ALG_LZ4, SIFT_SCOPE_DJ_LZ4)
            };
            // SAFETY: `sift_host_colz_bound` is a pure bound calculation.
            let cap = unsafe { sift_host_colz_bound(alg, raw_slice.len()) };
            let mut tmp = vec![0u8; cap.max(1)];
            let mut clen = 0usize;
            // SAFETY: `tmp` has `cap` writable bytes.
            let ok = unsafe {
                if has_zstd {
                    sift_host_zstd_compress(
                        raw_slice.as_ptr(),
                        raw_slice.len(),
                        3,
                        tmp.as_mut_ptr(),
                        tmp.len(),
                        &mut clen,
                        &mut eb,
                    ) == SiftStatus::Ok
                } else {
                    clen = sift_colz_compress(
                        i32::from(SIFT_CC_ALG_LZ4),
                        9,
                        raw_slice.as_ptr().cast(),
                        raw_slice.len(),
                        tmp.as_mut_ptr().cast(),
                        tmp.len(),
                    );
                    clen > 0
                }
            };
            if ok && clen > 0 && clen < raw_slice.len() {
                tmp.truncate(clen);
                comp_vec = tmp;
                comp_flag = flag;
            }
        }
        let payload: &[u8] = if comp_flag != 0 { &comp_vec } else { raw_slice };
        let pay_len = payload.len() as u32;
        let sec_len = (size_of::<CScopeDeltaJournalHdr>() as u64) + u64::from(pay_len);
        if sec_len > (SIFT_SCOPE_DJ_INLINE_CAP as u64)
            || (base_nbytes > 0 && sec_len * 100 > u64::from(base_nbytes) * 15 && sec_len > 2048)
        {
            // SAFETY: `wrote_out` is writable.
            unsafe { *wrote_out = false };
            return Ok(());
        }

        let hdr = CScopeDeltaJournalHdr {
            magic: SIFT_SCOPE_DELTA_MAGIC,
            version: SIFT_SCOPE_DELTA_VER,
            flags: comp_flag,
            base_part_gen: base_gen,
            base_header_blk: base_blk,
            base_nbytes,
            nkeys,
            raw_len,
            comp_len: pay_len,
            crc32c: crc32c(raw_slice),
            total_delta_bytes: sec_len,
            reserved: [0; 2],
        };
        let mut buf = Vec::with_capacity(sec_len as usize);
        // SAFETY: `CScopeDeltaJournalHdr` is `#[repr(C)]` with no padding holes.
        let hdr_bytes = unsafe {
            slice::from_raw_parts(
                (&raw const hdr).cast::<u8>(),
                size_of::<CScopeDeltaJournalHdr>(),
            )
        };
        buf.extend_from_slice(hdr_bytes);
        buf.extend_from_slice(payload);

        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_dj_write_commit` guards pacing + write in `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_dj_write_commit(
                    storage,
                    ord,
                    buf.as_ptr(),
                    sec_len,
                    part_gen,
                    total_nkeys,
                    ref_out,
                    summary,
                    started,
                    eb,
                )
            }
        })?;
        // SAFETY: `wrote_out` is writable.
        unsafe { *wrote_out = true };
        Ok(())
    })
}
