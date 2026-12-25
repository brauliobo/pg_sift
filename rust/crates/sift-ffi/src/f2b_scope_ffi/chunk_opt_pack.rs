//! Route and optional-directory sub-chunk packing (`src/col/f2/scope/chunk_part_pack.c`).

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_DIR_BLK, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use super::chunk_part_pack::{
    CScopeOptSubEntry, sift_f2b_hook_ctree_route_opt_info, sift_f2b_hook_write_mark,
    sift_rs_f2b_opt_read_old_ents,
};
use super::chunk_part_plan::CSiftScopeSecEntry;
use super::chunk_planes_io::{
    sift_f2b_hook_ctree_has_cow, sift_f2b_hook_scpool_same_source, sift_f2b_hook_write_add_len,
    sift_f2b_hook_write_mark_reused,
};
use super::{CSiftScopeSection, SEC_SCOPE_COW_CHUNK, SIFT_SCOPE_SECTIONS_CAP};
use crate::c_host::{
    sift_host_check_interrupts, sift_host_colz_available, sift_host_colz_bound,
    sift_host_zstd_compress,
};
use crate::ffi_guard;
use crate::r3_col_ffi::compress::sift_colz_compress;

use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

pub(crate) fn push_opt_blocks(
    ents: &mut Vec<CScopeOptSubEntry>,
    mut off: u64,
    end: u64,
    blk_sz: u64,
) {
    while off < end {
        let len = (end - off).min(blk_sz) as u32;
        ents.push(CScopeOptSubEntry {
            raw_off: off,
            blob_off: 0,
            raw_len: len,
            comp_len: 0,
            crc: 0,
            pad: 0,
        });
        off += u64::from(len);
    }
}

fn load_old_opt_ents(
    old_ctree: *mut c_void,
    old_blob_off: u64,
    old_blob_len: u64,
) -> Result<Vec<CScopeOptSubEntry>, SiftError> {
    let mut old_cnt = 0u32;
    let mut old_ptr: *mut CScopeOptSubEntry = ptr::null_mut();
    super::call_eb(|eb| {
        // SAFETY: reads old entries via our own function.
        unsafe {
            sift_rs_f2b_opt_read_old_ents(
                old_ctree,
                old_blob_off,
                old_blob_len,
                &mut old_cnt,
                &mut old_ptr,
                eb,
            )
        }
    })?;
    let mut vec = Vec::new();
    if !old_ptr.is_null() && old_cnt > 0 {
        // SAFETY: `old_ptr` holds `old_cnt` entries and was PG-allocated.
        unsafe {
            vec.extend_from_slice(slice::from_raw_parts(old_ptr, old_cnt as usize));
            super::host_pfree(old_ptr.cast());
        }
    }
    Ok(vec)
}

fn try_mark_opt_reused(
    out: *mut c_void,
    old_blob_off: u64,
    old_blob_len: u64,
    oe: &CScopeOptSubEntry,
    ent: &mut CScopeOptSubEntry,
) -> Result<bool, SiftError> {
    let clen = oe.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
    if clen == 0 || oe.blob_off + u64::from(clen) > old_blob_len {
        return Ok(false);
    }
    let mut ok = false;
    super::call_eb(|eb| {
        // SAFETY: guarded `mark_reused`.
        unsafe {
            sift_f2b_hook_write_mark_reused(
                out,
                old_blob_off + oe.blob_off,
                u64::from(clen),
                SEC_SCOPE_COW_CHUNK,
                &mut ok,
                eb,
            )
        }
    })?;
    if ok {
        ent.comp_len = oe.comp_len;
        // SAFETY: advances `out->len`.
        unsafe { sift_f2b_hook_write_add_len(out, u64::from(clen)) };
    }
    Ok(ok)
}

fn write_opt_block_payload(
    out: *mut c_void,
    raw: &[u8],
    comp: Option<&[u8]>,
    ent: &mut CScopeOptSubEntry,
) -> Result<(), SiftError> {
    if let Some(c) = comp
        && !c.is_empty()
        && c.len() < raw.len()
    {
        super::scope_write_bytes(out, c)?;
        ent.comp_len = c.len() as u32;
    } else {
        super::scope_write_bytes(out, raw)?;
        ent.comp_len = (raw.len() as u32) | SIFT_SCOPE_OPT_RAW_BIT;
    }
    Ok(())
}

pub(crate) fn mark_opt_sub_range(
    out: *mut c_void,
    base_off: u64,
    blob_off: u64,
) -> Result<(), SiftError> {
    let (after_len, has_mark, _, _) = super::scope_write_meta(out);
    if has_mark && after_len > base_off + blob_off {
        super::call_eb(|eb| {
            // SAFETY: guarded mark callback.
            unsafe {
                sift_f2b_hook_write_mark(
                    out,
                    base_off + blob_off,
                    after_len - (base_off + blob_off),
                    SEC_SCOPE_COW_CHUNK,
                    eb,
                )
            }
        })?;
    }
    Ok(())
}

pub(crate) fn finish_opt_entries(
    out: *mut c_void,
    ents: &[CScopeOptSubEntry],
    cnt: u32,
) -> Result<(), SiftError> {
    super::scope_write_slice(out, ents)?;
    super::scope_write_bytes(out, &cnt.to_le_bytes())
}

/// Replaces `sift_scope_pack_route_subs` (`src/col/f2/scope/chunk_part_pack.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_pack_route_subs(
    raw_obj: *const CSiftScopeSection,
    dir_ptr: *const CSiftScopeSecEntry,
    nsec: u32,
    route_start: u64,
    route_raw_len: u64,
    level: i32,
    out: *mut c_void,
    old_ctree: *mut c_void,
    out_off: *mut u64,
    bytes_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (base_off, _, has_mark_reused, _) = super::scope_write_meta(out);
        // SAFETY: initializes output pointers.
        unsafe {
            *out_off = base_off;
            *bytes_out = 0;
        }
        if route_raw_len == 0 {
            return Ok(());
        }
        // SAFETY: `dir_ptr` holds `nsec` entries when non-null.
        let dir = unsafe { super::c_slice(dir_ptr, nsec) };
        let route_end = route_start + route_raw_len;
        let mut secs: Vec<CSiftScopeSecEntry> = Vec::with_capacity(SIFT_SCOPE_SECTIONS_CAP);
        for &e in dir {
            if secs.len() >= SIFT_SCOPE_SECTIONS_CAP {
                break;
            }
            if e.len > 0 && e.off >= route_start && e.off < route_end {
                secs.push(e);
            }
        }
        secs.sort_by_key(|s| s.off);
        let mut ents: Vec<CScopeOptSubEntry> = Vec::new();
        let mut pos = 0u64;
        for s in &secs {
            let lo = s.off - route_start;
            let hi = route_raw_len.min(lo + s.len);
            if lo > pos {
                push_opt_blocks(&mut ents, pos, lo, SIFT_SCOPE_CHUNK_BYTES as u64);
            }
            if hi > lo {
                push_opt_blocks(&mut ents, lo, hi, SIFT_SCOPE_CHUNK_BYTES as u64);
            }
            pos = pos.max(hi);
        }
        if pos < route_raw_len {
            push_opt_blocks(&mut ents, pos, route_raw_len, SIFT_SCOPE_CHUNK_BYTES as u64);
        }

        let (mut old_route_start, mut old_blob_off, mut old_blob_len, mut _oo, mut _ol) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut old_has_cow = false;
        let old_ents_vec = if !old_ctree.is_null() {
            // SAFETY: reads `old_ctree` route metadata.
            unsafe {
                sift_f2b_hook_ctree_route_opt_info(
                    old_ctree,
                    &mut old_route_start,
                    &mut old_blob_off,
                    &mut old_blob_len,
                    &mut _oo,
                    &mut _ol,
                );
                old_has_cow = sift_f2b_hook_ctree_has_cow(old_ctree);
            }
            load_old_opt_ents(old_ctree, old_blob_off, old_blob_len)?
        } else {
            Vec::new()
        };

        super::scope_write_bytes(out, &SIFT_SCOPE_OPT_VAR_BIT.to_le_bytes())?;

        let mut raw_buf: Vec<u8> = Vec::new();
        let mut comp_buf: Vec<u8> = Vec::new();
        let mut eb = SiftErrBuf::zeroed();
        for ent in &mut ents {
            super::call_eb(|e| {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(e) }
            })?;
            let rlen = ent.raw_len;
            let mut reused = false;
            if has_mark_reused && old_has_cow && !old_ents_vec.is_empty() {
                for oe in &old_ents_vec {
                    let clen = oe.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
                    if oe.raw_len == rlen
                        && clen > 0
                        && oe.blob_off + u64::from(clen) <= old_blob_len
                    {
                        let mut same = false;
                        super::call_eb(|e| {
                            // SAFETY: guarded source equality check.
                            unsafe {
                                sift_f2b_hook_scpool_same_source(
                                    raw_obj,
                                    route_start + ent.raw_off,
                                    u64::from(rlen),
                                    old_ctree,
                                    old_route_start + oe.raw_off,
                                    &mut same,
                                    e,
                                )
                            }
                        })?;
                        if same {
                            let cur_len = super::scope_write_meta(out).0;
                            if try_mark_opt_reused(out, old_blob_off, old_blob_len, oe, ent)? {
                                ent.crc = oe.crc;
                                ent.blob_off = cur_len - base_off;
                                reused = true;
                                break;
                            }
                        }
                    }
                }
            }
            if reused {
                continue;
            }
            if raw_buf.len() < rlen as usize {
                raw_buf.resize(rlen as usize, 0);
            }
            super::section_read_bytes(
                raw_obj,
                route_start + ent.raw_off,
                &mut raw_buf[..rlen as usize],
                true,
            )?;
            let crc = crc32c(&raw_buf[..rlen as usize]);
            ent.crc = crc;
            ent.blob_off = super::scope_write_meta(out).0 - base_off;
            if has_mark_reused && !old_ents_vec.is_empty() {
                for oe in &old_ents_vec {
                    if oe.raw_len == rlen
                        && oe.crc == crc
                        && try_mark_opt_reused(out, old_blob_off, old_blob_len, oe, ent)?
                    {
                        reused = true;
                        break;
                    }
                }
            }
            if !reused {
                // SAFETY: pure bound calculation.
                let bound = unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, rlen as usize) }
                    .max(rlen as usize);
                if comp_buf.len() < bound {
                    comp_buf.resize(bound, 0);
                }
                let mut clen = 0usize;
                // SAFETY: `raw_buf` and `comp_buf` have valid sizes.
                let zst = unsafe {
                    sift_host_zstd_compress(
                        raw_buf.as_ptr(),
                        rlen as usize,
                        level,
                        comp_buf.as_mut_ptr(),
                        bound,
                        &mut clen,
                        &mut eb,
                    )
                };
                let comp = (zst == SiftStatus::Ok).then_some(&comp_buf[..clen]);
                write_opt_block_payload(out, &raw_buf[..rlen as usize], comp, ent)?;
                mark_opt_sub_range(out, base_off, ent.blob_off)?;
            }
        }
        finish_opt_entries(out, &ents, ents.len() as u32)?;
        let final_len = super::scope_write_meta(out).0;
        // SAFETY: writes `bytes_out`.
        unsafe { *bytes_out = final_len - base_off };
        Ok(())
    })
}

/// Replaces `sift_scope_pack_opt_dir` (`src/col/f2/scope/chunk_part_pack.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_pack_opt_dir(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    out: *mut c_void,
    old_ctree: *mut c_void,
    new_blob_off: *mut u64,
    bytes_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (base_off, _, has_mark_reused, _) = super::scope_write_meta(out);
        // SAFETY: initializes output pointers.
        unsafe {
            *new_blob_off = base_off;
            *bytes_out = 0;
        }
        if raw_len == 0 {
            return Ok(());
        }
        let blk_u64 = SIFT_SCOPE_OPT_DIR_BLK as u64;
        let nblk = raw_len.div_ceil(blk_u64) as u32;
        let (mut _rs, mut _r0, mut _r1, mut old_blob_off, mut old_blob_len) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let old_ents_vec = if !old_ctree.is_null() {
            // SAFETY: reads `old_ctree->opt_dir`.
            unsafe {
                sift_f2b_hook_ctree_route_opt_info(
                    old_ctree,
                    &mut _rs,
                    &mut _r0,
                    &mut _r1,
                    &mut old_blob_off,
                    &mut old_blob_len,
                );
            }
            load_old_opt_ents(old_ctree, old_blob_off, old_blob_len)?
        } else {
            Vec::new()
        };
        super::scope_write_bytes(out, &SIFT_SCOPE_OPT_VAR_BIT.to_le_bytes())?;

        let mut ents = vec![CScopeOptSubEntry::default(); nblk as usize];
        let mut raw_buf = vec![0u8; SIFT_SCOPE_OPT_DIR_BLK];
        // SAFETY: pure availability check.
        let has_lz4 = unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) };
        let lz4_cap = if has_lz4 {
            // SAFETY: pure bound calculation.
            unsafe { sift_host_colz_bound(SIFT_CC_ALG_LZ4, SIFT_SCOPE_OPT_DIR_BLK) }
                .max(SIFT_SCOPE_OPT_DIR_BLK)
        } else {
            SIFT_SCOPE_OPT_DIR_BLK
        };
        let mut comp_buf = vec![0u8; lz4_cap];
        let mut copy_buf: *mut u8 = ptr::null_mut();
        let mut copy_cap = 0usize;

        for (i, ent) in ents.iter_mut().enumerate() {
            super::call_eb(|e| {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(e) }
            })?;
            let roff = (i as u64) * blk_u64;
            let rlen = blk_u64.min(raw_len - roff) as u32;
            super::section_read_bytes(raw_obj, start + roff, &mut raw_buf[..rlen as usize], true)?;
            let crc = crc32c(&raw_buf[..rlen as usize]);
            ent.raw_off = roff;
            ent.raw_len = rlen;
            ent.crc = crc;
            ent.blob_off = super::scope_write_meta(out).0 - base_off;
            let mut reused = false;
            if let Some(oe) = old_ents_vec.get(i)
                && oe.raw_len == rlen
                && oe.crc == crc
            {
                if has_mark_reused && try_mark_opt_reused(out, old_blob_off, old_blob_len, oe, ent)?
                {
                    continue;
                }
                let mut copied = false;
                super::call_eb(|e| {
                    // SAFETY: direct Rust call to `sift_rs_f2b_opt_copy_old_sub`.
                    unsafe {
                        super::pack_par_opt::sift_rs_f2b_opt_copy_old_sub(
                            old_ctree.cast(),
                            out,
                            ent,
                            oe,
                            old_blob_off,
                            old_blob_len,
                            &mut copy_buf,
                            &mut copy_cap,
                            &mut copied,
                            e,
                        )
                    }
                })?;
                reused = copied;
            }
            if !reused {
                let clen = if has_lz4 {
                    // SAFETY: `raw_buf` and `comp_buf` have valid sizes; matches `sift_scope_pack_opt_dir` HC level 9.
                    unsafe {
                        sift_colz_compress(
                            i32::from(SIFT_CC_ALG_LZ4),
                            9,
                            raw_buf.as_ptr().cast(),
                            rlen as usize,
                            comp_buf.as_mut_ptr().cast(),
                            comp_buf.len(),
                        )
                    }
                } else {
                    0
                };
                let comp = (clen > 0).then_some(&comp_buf[..clen]);
                write_opt_block_payload(out, &raw_buf[..rlen as usize], comp, ent)?;
            }
            mark_opt_sub_range(out, base_off, ent.blob_off)?;
        }
        if !copy_buf.is_null() {
            // SAFETY: `copy_buf` was PG-allocated by `sift_scope_opt_copy_old_sub`.
            unsafe { super::host_pfree(copy_buf.cast()) };
        }
        finish_opt_entries(out, &ents, nblk)?;
        let final_len = super::scope_write_meta(out).0;
        // SAFETY: writes `bytes_out`.
        unsafe { *bytes_out = final_len - base_off };
        Ok(())
    })
}
