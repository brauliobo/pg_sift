//! C-ABI exports for `dv_delta`.

use super::dv_delta::*;
use super::*;
use crate::f2d_storage_ffi::abi::{CGranuleDesc, CPartDesc};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_core::dv_read_stream_impl;
use crate::r3_f2_gp_ffi::delvec_ffi::v2_append::dv_v2_dirty_granules_impl;
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_free};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

// ---- Throwing C entrypoints (invoked via R3_DV_CALL) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dvd_gran_union(
    g: *mut CDvGran,
    t: *const CDvGran,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        dvd_gran_union_impl(unsafe { &mut *g }, unsafe { &*t })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dvd_read_granule(
    g: *mut CDvGran,
    e: *const CDvGranuleEntry,
    prev: *const CDvGranuleEntry,
    h: *const CDvHeaderData,
    bytes: *const c_char,
    end: u32,
    granule_rows: *const u16,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let why = dvd_read_granule_impl(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *g },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*e },
            prev,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*h },
            bytes,
            end,
            granule_rows,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_why = why };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dvd_read_tail(
    dv: *mut CDv,
    bytes: *const c_char,
    from: u32,
    len: u32,
    granule_rows: *const u16,
    ngranules: u32,
    ops: *const CDvOps,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let why = dvd_read_tail_impl(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *dv },
            bytes,
            from,
            len,
            granule_rows,
            ngranules,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*ops },
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_why = why };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dvd_deserialize(
    bytes: *const c_char,
    len: u32,
    part_gen: u64,
    dv_gen: u64,
    granule_rows: *const u16,
    ops: *const CDvOps,
    why: *mut *const c_char,
    out: *mut *mut CDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut w = ptr::null();
        let dv = dvd_deserialize_impl(
            bytes,
            len,
            part_gen,
            dv_gen,
            granule_rows,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*ops },
            &mut w,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *why = w;
            *out = dv;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dvd_deserialize_packed(
    bytes: *const c_char,
    len: u64,
    nrows: u64,
    grow: u32,
    dir: *const CGranuleDesc,
    ops: *const CDvOps,
    why: *mut *const c_char,
    out: *mut *mut CDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *why = ERR_PACKED_ROWS.as_ptr();
            *out = ptr::null_mut();
        }
        let hsz = core::mem::size_of::<CDvHeaderData>() as u64;
        if len < hsz {
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { &*bytes.cast::<CDvHeaderData>() };
        let head = (h.stream_len as u64) >= hsz && (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0;
        let tail = if head { (h.ngranules as u64) * 2 } else { 0 };
        let packed = head && len == (h.stream_len as u64) + tail;
        let bare = head && !packed && dir.is_null() && len == h.stream_len as u64;
        if !packed && !bare && !(head && !dir.is_null() && len == h.stream_len as u64) {
            return Ok(());
        }
        let ng = h.ngranules as usize;
        let mut grows = vec![0u16; ng.max(1)];
        if packed {
            if tail > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        bytes.add(h.stream_len as usize).cast::<u8>(),
                        grows.as_mut_ptr().cast::<u8>(),
                        tail as usize,
                    );
                }
            }
        } else if bare && !bare_rows(bytes, h.stream_len, grow, nrows, &mut grows[..ng]) {
            return Ok(());
        }
        let mut rows = 0u64;
        for (g, grow_slot) in grows.iter_mut().enumerate().take(ng) {
            if !packed && !bare {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                *grow_slot = unsafe { *dir.cast::<u8>().add(g * 64 + 12).cast::<u16>() };
            }
            let dir_nr = if !dir.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *dir.cast::<u8>().add(g * 64 + 12).cast::<u16>() }
            } else {
                *grow_slot
            };
            if *grow_slot == 0
                || (*grow_slot as u32) > (SIFT_GRANULE_ROWS as u32)
                || *grow_slot != dir_nr
            {
                return Ok(());
            }
            rows += *grow_slot as u64;
        }
        if rows == nrows {
            let mut w = ptr::null();
            let dv = dvd_deserialize_impl(
                bytes,
                h.stream_len,
                h.part_gen,
                h.dv_gen,
                grows.as_ptr(),
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { &*ops },
                &mut w,
            )?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *why = w;
                *out = dv;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_stamp(
    rel: *mut c_void,
    dv_blk: u32,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = dv_stamp_impl(rel, dv_blk)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = st };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_part_ndead(
    rel: *mut c_void,
    d: *const CPartDesc,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dv_blk = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF) };
        let res = if dv_blk != INVALID_BLOCK_NUMBER {
            dv_stamp_impl(rel, dv_blk)?.count
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *desc_u64_mut(d.cast_mut(), DESC_NDEAD_OFF) }
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = res };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_refresh_desc(
    rel: *mut c_void,
    d: *mut CPartDesc,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dv_blk = unsafe { *desc_u32_mut(d, DESC_DV_BLK_OFF) };
        if dv_blk == INVALID_BLOCK_NUMBER {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_len = 0 };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dv_gen = unsafe { *desc_u64_mut(d, DESC_DV_GEN_OFF) };
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let mut lsn = 0u64;
        let h = dv_head_page(rel, dv_blk, dv_gen, &mut page, &mut lsn)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *desc_u64_mut(d, DESC_NDEAD_OFF) = h.ndead_total;
            *desc_u64_mut(d, DESC_DV_MAX_XID_OFF) = h.xid_max;
            let fl = *desc_u16_mut(d, DESC_FLAGS_OFF);
            *desc_u16_mut(d, DESC_FLAGS_OFF) = (fl & !(SIFT_PART_FLAG_DV_SETTLED as u16))
                | if (h.flags & SIFT_DV_FLAG_ALL_SETTLED) != 0 {
                    SIFT_PART_FLAG_DV_SETTLED as u16
                } else {
                    0
                };
            *out_len = h.stream_len;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_dirty_granules(
    rel: *mut c_void,
    d: *const CPartDesc,
    granule_rows: *const u16,
    ngranules: u32,
    dirty_bits: *mut u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dv_blk = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF) };
        if dv_blk == INVALID_BLOCK_NUMBER {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = 0 };
            return Ok(());
        }
        let mut cov_ndirty = 0u32;
        if dv_v2_dirty_granules_impl(rel, d, ngranules, dirty_bits, &mut cov_ndirty)? {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = cov_ndirty };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dv_gen = unsafe { *desc_u64_mut(d.cast_mut(), DESC_DV_GEN_OFF) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dv_nblocks = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_NBLOCKS_OFF) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let part_gen = unsafe { *desc_u64_mut(d.cast_mut(), DESC_PART_GEN_OFF) };
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let mut lsn = 0u64;
        let h = dv_head_page(rel, dv_blk, dv_gen, &mut page, &mut lsn)?;
        if dirty_bits.is_null() && (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = h.ndirty_granules };
            return Ok(());
        }
        if dv_nblocks > 1 {
            if granule_rows.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = h.ndirty_granules };
                return Ok(());
            }
            let mut slen = 0u32;
            let dv = dv_read_stream_impl(rel, d, granule_rows, &mut slen)?;
            if dv.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = 0 };
                return Ok(());
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let nd = unsafe { (*dv).ndirty };
            for i in 0..nd as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let g = unsafe { &mut *(*dv).gran.add(i) };
                if !dirty_bits.is_null() && g.granule_id < ngranules {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *dirty_bits.add((g.granule_id >> 6) as usize) |=
                            1u64 << (g.granule_id & 63);
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(g.rows.cast()) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(g.xmax.cast()) };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free((*dv).gran.cast()) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(dv.cast()) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = nd as u32 };
            return Ok(());
        }
        let nwords = (ngranules as usize).div_ceil(64);
        let mut owned = Vec::new();
        let bits = if dirty_bits.is_null() {
            owned.resize(nwords.max(1), 0u64);
            owned.as_mut_ptr()
        } else {
            dirty_bits
        };
        let hsz = core::mem::size_of::<CDvHeaderData>() as u64;
        let esz = core::mem::size_of::<CDvGranuleEntry>() as u64;
        let end = h.stream_len;
        let base_end = if (h.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0 {
            h.pad
        } else {
            end
        };
        if (end as u64) > (SIFT_PAGE_PAYLOAD as u64)
            || hsz + (h.ndirty_granules as u64) * esz > base_end as u64
        {
            return Err(corrupt_err(format!(
                "Block {dv_blk}: the deletion vector of part {part_gen} lists more granules than it holds."
            )));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ent = unsafe { page.as_ptr().add(hsz as usize).cast::<CDvGranuleEntry>() };
        for i in 0..h.ndirty_granules as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let gid = unsafe { (*ent.add(i)).granule_id };
            if gid < ngranules {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *bits.add((gid >> 6) as usize) |= 1u64 << (gid & 63) };
            }
        }
        if (h.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0 {
            let mut pos = h.pad;
            while pos < end {
                let mut c = CDvDeltaChunkHdr32::default();
                let mut need = 0u32;
                let mut hbytes = 0usize;
                let w = decode_chunk_hdr(
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { page.as_ptr().add(pos as usize).cast::<c_char>() },
                    end - pos,
                    &mut c,
                    &mut hbytes,
                    &mut need,
                );
                if !w.is_null() || need == 0 || need > end - pos {
                    return Err(corrupt_err(format!(
                        "Block {dv_blk}: a chunk of the delta tail of part {part_gen} is cut off or has no magic."
                    )));
                }
                if c.granule_id < ngranules {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *bits.add((c.granule_id >> 6) as usize) |= 1u64 << (c.granule_id & 63);
                    }
                }
                pos += need;
            }
        }
        let mut total = 0u32;
        for w in 0..nwords {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            total += unsafe { *bits.add(w) }.count_ones();
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = total };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_consolidate(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out_total: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut total = 0;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_dv_consolidate_try(rel, part_id, key_lo, &mut total, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_total = total };
        Ok(())
    })
}
