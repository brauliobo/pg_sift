//! Live Rust FFI implementation replacing `src/col/f2/scope/delta_journal.c`,
//! wired into `sift_f2_scope_store::delta_journal` and `sift_f2_wire::crc`.

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_journal::{
    SIFT_SCOPE_DELTA_MAGIC, SIFT_SCOPE_DELTA_VER, SIFT_SCOPE_DJ_INLINE_CAP, SIFT_SCOPE_DJ_LZ4,
    SIFT_SCOPE_DJ_ZSTD,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::c::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_lz4_decompress,
    sift_host_zstd_compress, sift_host_zstd_decompress,
};
use crate::host::sift_colz_compress;
use crate::scope::store::CScopeDeltaJournalHdr;
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::MAX_ALLOC_SIZE;
use crate::scope::store::host_palloc;
use crate::scope::store::host_pfree;
use crate::scope::store::status_to_err;

use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};

use crate::scope::store::dj_rt::sift_f2b_hook_dj_corrupt;
use crate::scope::store::dj_rt::sift_f2b_hook_dj_open_attach;
use crate::scope::store::dj_rt::sift_f2b_hook_dj_read_sec;
use crate::scope::store::dj_rt::sift_f2b_hook_dj_sec_info;
use crate::scope::store::dj_rt::sift_f2b_hook_dj_verify_finish;
use crate::scope::store::dj_rt::sift_f2b_hook_dj_write_base_info;
use crate::scope::store::dj_rt::sift_f2b_hook_dj_write_commit;

fn read_dj_hdr_inner(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: &mut CScopeDeltaJournalHdr,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut sec_len = 0u64;
        let mut has_sec = false;
        sift_f2b_hook_dj_sec_info(part, &mut sec_len, &mut has_sec);
        if !has_sec || sec_len < size_of::<CScopeDeltaJournalHdr>() as u64 {
            return Ok(false);
        }

        host_result!(sift_f2b_hook_dj_read_sec(
            rel,
            part,
            0,
            size_of::<CScopeDeltaJournalHdr>() as u64,
            core::ptr::from_mut(out).cast::<c_void>()
        ))?;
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
}

fn decode_dj_payload_palloc(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    hdr: &CScopeDeltaJournalHdr,
) -> Result<*mut u8, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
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
            let st = sift_f2b_hook_dj_read_sec(
                rel,
                part,
                hdr_sz,
                u64::from(hdr.comp_len),
                comp.as_mut_ptr().cast::<c_void>(),
                &mut eb,
            );
            if let Err(e) = status_to_err(st, &eb) {
                host_pfree(raw_ptr);
                return Err(e);
            }
            let rst = crate::scope::store::chunk::tree_read::sift_f2b_hook_colz_require(
                alg,
                c"scope delta journal".as_ptr(),
                &mut eb,
            );
            if let Err(e) = status_to_err(rst, &eb) {
                host_pfree(raw_ptr);
                return Err(e);
            }
            let dst_st = if is_zstd {
                sift_host_zstd_decompress(
                    comp.as_ptr(),
                    hdr.comp_len as usize,
                    raw_ptr,
                    raw_len,
                    &mut eb,
                )
            } else {
                sift_host_lz4_decompress(
                    comp.as_ptr(),
                    hdr.comp_len as usize,
                    raw_ptr,
                    raw_len,
                    &mut eb,
                )
            };
            if dst_st != SiftStatus::Ok {
                host_pfree(raw_ptr);
                return Ok(ptr::null_mut());
            }
        } else {
            if hdr.comp_len != hdr.raw_len {
                host_pfree(raw_ptr);
                return Ok(ptr::null_mut());
            }
            let st = sift_f2b_hook_dj_read_sec(
                rel,
                part,
                hdr_sz,
                u64::from(hdr.raw_len),
                raw_ptr.cast::<c_void>(),
                &mut eb,
            );
            if let Err(e) = status_to_err(st, &eb) {
                host_pfree(raw_ptr);
                return Err(e);
            }
        }
        let raw_slice = slice::from_raw_parts(raw_ptr, raw_len);
        if crc32c(raw_slice) != hdr.crc32c {
            host_pfree(raw_ptr);
            return Ok(ptr::null_mut());
        }
        Ok(raw_ptr)
    }
}

/// Replaces `sift_scope_dj_read_hdr` (`src/col/f2/scope/delta_journal.c`).
///
/// # Safety
/// `rel`, `part`, `out`, `ok_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_dj_read_hdr(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: *mut CScopeDeltaJournalHdr,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `out` is a writable `ScopeDeltaJournalHdr *`.
    let out_ref = unsafe { &mut *out };
    let ok = read_dj_hdr_inner(rel, part, out_ref)?;
    *ok_out = ok;
    Ok(())
}

/// Replaces `sift_scope_dj_open` (`src/col/f2/scope/delta_journal.c`).
///
/// # Safety
/// `rel`, `part`, `m`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_dj_open(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut c_void,
    flags: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut hdr = CScopeDeltaJournalHdr::default();
    if !read_dj_hdr_inner(rel, part, &mut hdr)? {
        *ok_out = false;
        return Ok(());
    }
    let raw = decode_dj_payload_palloc(rel, part, &hdr)?;
    if raw.is_null() {
        *ok_out = false;
        return Ok(());
    }
    let ok = sift_pg_base::guard::host_out(false, |output, eb| {
        // SAFETY: `sift_f2b_hook_dj_open_attach` opens base ctree + overlay inside `SIFT_HOST_TRY`.
        unsafe { sift_f2b_hook_dj_open_attach(rel, &raw const hdr, raw, m, flags, output, eb) }
    })?;
    *ok_out = ok;
    Ok(())
}

/// Replaces `sift_scope_dj_verify` (`src/col/f2/scope/delta_journal.c`).
///
/// # Safety
/// `rel`, `part`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_dj_verify(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut hdr = CScopeDeltaJournalHdr::default();
        if !read_dj_hdr_inner(rel, part, &mut hdr)? {
            return sift_pg_base::host_result!(sift_f2b_hook_dj_corrupt(
                rel,
                part.cast(),
                c"Invalid scope delta journal header.".as_ptr()
            ));
        }
        let raw = decode_dj_payload_palloc(rel, part, &hdr)?;
        if raw.is_null() {
            return sift_pg_base::host_result!(sift_f2b_hook_dj_corrupt(
                rel,
                part.cast(),
                c"Damaged scope delta journal payload.".as_ptr()
            ));
        }

        sift_pg_base::host_result!(sift_f2b_hook_dj_verify_finish(
            rel,
            part.cast(),
            &raw const hdr,
            raw
        ))
    }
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
    wrote_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if raw.is_null() || raw_len == 0 {
            *wrote_out = false;
            return Ok(());
        }
        let mut base_gen = 0u64;
        let mut base_blk = INVALID_BLOCK_NUMBER;
        let mut base_nbytes = 0u32;
        let mut ok = false;

        sift_f2b_hook_dj_write_base_info(
            old.cast(),
            &mut base_gen,
            &mut base_blk,
            &mut base_nbytes,
            &mut ok,
        );

        if !ok || base_blk == INVALID_BLOCK_NUMBER || base_gen == 0 {
            *wrote_out = false;
            return Ok(());
        }

        let raw_slice = slice::from_raw_parts(raw, raw_len as usize);
        let mut comp_vec: Vec<u8> = Vec::new();
        let mut comp_flag = 0u16;
        let mut eb = SiftErrBuf::zeroed();
        let has_zstd = sift_host_colz_available(SIFT_CC_ALG_ZSTD);
        let has_lz4 = !has_zstd && sift_host_colz_available(SIFT_CC_ALG_LZ4);
        if has_zstd || has_lz4 {
            let (alg, flag) = if has_zstd {
                (SIFT_CC_ALG_ZSTD, SIFT_SCOPE_DJ_ZSTD)
            } else {
                (SIFT_CC_ALG_LZ4, SIFT_SCOPE_DJ_LZ4)
            };
            let cap = sift_host_colz_bound(alg, raw_slice.len());
            let mut tmp = vec![0u8; cap.max(1)];
            let mut clen = 0usize;
            let ok = if has_zstd {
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
            *wrote_out = false;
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
        let hdr_bytes = slice::from_raw_parts(
            (&raw const hdr).cast::<u8>(),
            size_of::<CScopeDeltaJournalHdr>(),
        );
        buf.extend_from_slice(hdr_bytes);
        buf.extend_from_slice(payload);

        host_result!(sift_f2b_hook_dj_write_commit(
            storage.cast(),
            ord,
            buf.as_ptr(),
            sec_len,
            part_gen,
            total_nkeys,
            ref_out.cast(),
            summary.cast(),
            started
        ))?;
        *wrote_out = true;
        Ok(())
    }
}
