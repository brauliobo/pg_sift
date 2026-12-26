//! Live C-ABI cutover replacing `src/col/f2/del/delvec_v2.c` and `src/col/f2/del/delvec_append.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::granule::sift_f2d_gran_part_desc_crc;
use crate::f2::storage::common::{
    corrupt_err, err_from_buf, scope_alloc, scope_free, status_from_eb,
};
use crate::f2::storage::l0::delvec::{
    CDvAppend, CDvCoverage, CDvDeltaChunkHdr, CDvDeltaChunkHdr32, CDvHeaderData, CDvMark,
    DESC_DV_BLK_OFF, DESC_DV_GEN_OFF, DESC_DV_NBLOCKS_OFF, INVALID_BLOCK_NUMBER,
    MAX_GENERIC_XLOG_PAGES, SIFT_DV_BITMAP_BYTES, SIFT_DV_DELTA_MAGIC, SIFT_DV_DELTA_MAGIC32,
    SIFT_DV_DELTA_MAX_MARKS, SIFT_DV_DELTA_SETTLED, SIFT_DV_FLAG_ALL_SETTLED,
    SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_FLAG_HAS_XMAX, SIFT_DV_MAGIC, SIFT_FSM_MAX_EXTENT,
    SIFT_PAGE_PAYLOAD, desc_u32_mut, desc_u64_mut, dv_hdr_is_v2, dv_hdr_ver_ok, payload_bytes,
    payload_page, sift_r3_dv_image_header, sift_r3_dv_next_fxid, sift_r3_dv_phase_visit,
    sift_r3_dv_read_page_try, sift_r3_dv_stream_untailed_try, sift_r3_dv_write_delta_try,
    sift_r3_dv_xid_fxid_at,
};
use crate::f2::storage::l0::delvec_wire::sift_dvd_base_crc;
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;

fn read_cov_pages(
    rel: *mut c_void,
    first_blk: u32,
    dv_gen: u64,
    need_bytes: usize,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_dv_phase_visit(0) };
    let mut copied = 0usize;
    let mut page_no = 0u32;
    let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
    while copied < need_bytes {
        let blk = (first_blk as u64 + page_no as u64) as u32;
        let mut used = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_dv_read_page_try(rel, blk, dv_gen, page_buf.as_mut_ptr(), &mut used, eb)
            }
        })?;
        let take = (need_bytes - copied).min(SIFT_PAGE_PAYLOAD);
        if (used as usize) < take {
            return Err(corrupt_err(format!(
                "Block {blk}: truncated v2 deletion vector coverage page."
            )));
        }
        dst[copied..copied + take].copy_from_slice(&page_buf[..take]);
        copied += take;
        page_no += 1;
    }
    Ok(())
}

fn dv_read_coverage_impl(
    rel: *mut c_void,
    d: *const CPartDesc,
    bits_out: *mut *mut u64,
    nwords_out: *mut u32,
    stream_len_out: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_dv_phase_visit(1);
        *bits_out = ptr::null_mut();
        *nwords_out = 0;
        if !stream_len_out.is_null() {
            *stream_len_out = 0;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_blk = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_gen = unsafe { *desc_u64_mut(d.cast_mut(), DESC_DV_GEN_OFF) };
    if dv_blk == INVALID_BLOCK_NUMBER {
        return Ok(false);
    }
    let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
    let mut used = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_dv_read_page_try(rel, dv_blk, dv_gen, page_buf.as_mut_ptr(), &mut used, eb)
        }
    })?;
    let hsz = core::mem::size_of::<CDvHeaderData>();
    let csz = core::mem::size_of::<CDvCoverage>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hcopy = unsafe { ptr::read_unaligned(page_buf.as_ptr().cast::<CDvHeaderData>()) };
    if hcopy.magic != SIFT_DV_MAGIC || !dv_hdr_ver_ok(&hcopy) {
        return Err(corrupt_err(format!(
            "Block {dv_blk}: deletion vector has invalid magic or version."
        )));
    }
    if !dv_hdr_is_v2(&hcopy) {
        return Ok(false);
    }
    let mut data_blk = dv_blk;
    if hcopy.nextents > 1 {
        let esz = core::mem::size_of::<CExtent>();
        if (used as usize) < hsz + esz {
            return Err(corrupt_err(format!(
                "Block {dv_blk}: multi-extent v2 deletion vector directory is truncated."
            )));
        }
        let first_ext =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { ptr::read_unaligned(page_buf.as_ptr().add(hsz).cast::<CExtent>()) };
        data_blk = first_ext.start;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_dv_read_page_try(
                    rel,
                    data_blk,
                    dv_gen,
                    page_buf.as_mut_ptr(),
                    &mut used,
                    eb,
                )
            }
        })?;
    }
    let expect_nwords = (hcopy.ngranules as u64).div_ceil(64);
    let need_bytes = (hsz as u64) + (csz as u64) + expect_nwords * 8;
    let cov: CDvCoverage;
    let bits: *mut u64;
    if need_bytes <= (SIFT_PAGE_PAYLOAD as u64) {
        if (used as u64) < need_bytes {
            return Err(corrupt_err(format!(
                "Block {data_blk}: v2 deletion vector coverage exceeds page used bytes."
            )));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        cov = unsafe { ptr::read_unaligned(page_buf.as_ptr().add(hsz).cast::<CDvCoverage>()) };
        bits = if expect_nwords > 0 {
            let p = scope_alloc((expect_nwords as usize) * 8, false)?.cast::<u64>();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    page_buf.as_ptr().add(hsz + csz),
                    p.cast::<u8>(),
                    (expect_nwords as usize) * 8,
                );
            }
            p
        } else {
            ptr::null_mut()
        };
    } else {
        let mut raw = vec![0u8; need_bytes as usize];
        read_cov_pages(rel, data_blk, dv_gen, need_bytes as usize, &mut raw)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        cov = unsafe { ptr::read_unaligned(raw.as_ptr().add(hsz).cast::<CDvCoverage>()) };
        bits = if expect_nwords > 0 {
            let p = scope_alloc((expect_nwords as usize) * 8, false)?.cast::<u64>();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    raw.as_ptr().add(hsz + csz),
                    p.cast::<u8>(),
                    (expect_nwords as usize) * 8,
                );
            }
            p
        } else {
            ptr::null_mut()
        };
    }
    if cov.coverage_flags != 0
        || cov.nwords as u64 != expect_nwords
        || cov.entries_off as u64 != need_bytes
    {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(bits.cast()) };
        return Err(corrupt_err(format!(
            "Block {data_blk}: v2 deletion vector coverage header mismatch."
        )));
    }
    let crc = if cov.nwords > 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2d_gran_part_desc_crc(bits.cast::<u8>(), (cov.nwords as usize) * 8) }
    } else {
        0
    };
    if crc != cov.bitmap_crc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(bits.cast()) };
        return Err(corrupt_err(format!(
            "Block {data_blk}: v2 deletion vector coverage bitmap checksum mismatch."
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *bits_out = bits;
        *nwords_out = cov.nwords;
        if !stream_len_out.is_null() {
            *stream_len_out = hcopy.stream_len;
        }
    }
    Ok(true)
}

pub(crate) fn dv_v2_dirty_granules_impl(
    rel: *mut c_void,
    d: *const CPartDesc,
    ngranules: u32,
    dirty_bits: *mut u64,
    ndirty_out: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_dv_phase_visit(2) };
    let mut cov_bits: *mut u64 = ptr::null_mut();
    let mut cov_nwords = 0u32;
    if !dv_read_coverage_impl(rel, d, &mut cov_bits, &mut cov_nwords, ptr::null_mut())? {
        return Ok(false);
    }
    let need_w = (ngranules as u64).div_ceil(64) as usize;
    let cw = need_w.min(cov_nwords as usize);
    let mut res = 0u32;
    if !dirty_bits.is_null() && !cov_bits.is_null() && need_w > 0 {
        for w in 0..cw {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *dirty_bits.add(w) |= *cov_bits.add(w) };
        }
        for w in 0..need_w {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            res += unsafe { *dirty_bits.add(w) }.count_ones();
        }
    } else if !cov_bits.is_null() {
        for w in 0..cw {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            res += unsafe { *cov_bits.add(w) }.count_ones();
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        scope_free(cov_bits.cast());
        *ndirty_out = res;
    }
    Ok(true)
}

fn note_xid(h: &mut CDvHeaderData, xid: u32, next: u64) {
    if xid != 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let f = unsafe { sift_r3_dv_xid_fxid_at(next, xid) };
        if h.xid_min == 0 || f < h.xid_min {
            h.xid_min = f;
        }
        if f > h.xid_max {
            h.xid_max = f;
        }
        h.flags = (h.flags | SIFT_DV_FLAG_HAS_XMAX) & !SIFT_DV_FLAG_ALL_SETTLED;
    }
}

fn encode_chunks(
    out: &mut Vec<u8>,
    h: &mut CDvHeaderData,
    marks: &mut [CDvMark],
    room: usize,
) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let next = unsafe { sift_r3_dv_next_fxid() };
    marks.sort_by(|a, b| {
        a.granule
            .cmp(&b.granule)
            .then_with(|| a.xmax.cmp(&b.xmax))
            .then_with(|| a.cmax.cmp(&b.cmax))
            .then_with(|| a.row.cmp(&b.row))
    });
    let mut seen = [0u8; SIFT_DV_BITMAP_BYTES];
    let mut rows = [0u16; SIFT_DV_DELTA_MAX_MARKS];
    let mut granule = u32::MAX;
    let mut from = 0usize;
    while from < marks.len() {
        let m = marks[from];
        if m.granule != granule {
            granule = m.granule;
            seen.fill(0);
        }
        let mut count = 0usize;
        while from < marks.len()
            && count < SIFT_DV_DELTA_MAX_MARKS
            && marks[from].granule == m.granule
            && marks[from].xmax == m.xmax
            && marks[from].cmax == m.cmax
        {
            let row = marks[from].row as usize;
            from += 1;
            let bit = 1u8 << (row & 7);
            if (seen[row >> 3] & bit) != 0 {
                return false;
            }
            seen[row >> 3] |= bit;
            rows[count] = row as u16;
            count += 1;
        }
        let row_bytes = (count * 2 + 3) & !3;
        let bytes = if m.granule > u16::MAX as u32 {
            core::mem::size_of::<CDvDeltaChunkHdr32>() + row_bytes
        } else {
            core::mem::size_of::<CDvDeltaChunkHdr>() + row_bytes
        };
        if out.len() + bytes > room {
            return false;
        }
        let cmax = if m.xmax != 0 { m.cmax } else { 0 };
        let cflags = if m.xmax != 0 {
            0
        } else {
            SIFT_DV_DELTA_SETTLED
        };
        fn push_pod<T>(out: &mut Vec<u8>, v: &T) {
            // SAFETY: `v` is a repr(C) POD header struct with no padding reads past its size.
            let sl = unsafe {
                core::slice::from_raw_parts((v as *const T).cast::<u8>(), core::mem::size_of::<T>())
            };
            out.extend_from_slice(sl);
        }
        if m.granule <= u16::MAX as u32 {
            let c = CDvDeltaChunkHdr {
                magic: SIFT_DV_DELTA_MAGIC,
                granule_id: m.granule as u16,
                nmarks: count as u16,
                chunk_flags: cflags,
                xmax: m.xmax,
                cmax,
            };
            push_pod(out, &c);
        } else {
            let c = CDvDeltaChunkHdr32 {
                magic: SIFT_DV_DELTA_MAGIC32,
                nmarks: count as u16,
                granule_id: m.granule,
                chunk_flags: cflags,
                pad: 0,
                xmax: m.xmax,
                cmax,
            };
            push_pod(out, &c);
        }
        for &r in &rows[..count] {
            out.extend_from_slice(&r.to_ne_bytes());
        }
        if (count & 1) != 0 {
            out.extend_from_slice(&[0u8, 0u8]);
        }
        note_xid(h, m.xmax, next);
    }
    true
}

fn dv_prepare_delta_impl(
    d: *const CPartDesc,
    img: *const c_void,
    marks: *const CDvMark,
    n: c_int,
    cx: *mut c_void,
) -> Result<*mut CDvAppend, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_dv_phase_visit(3) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_blk = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_nblocks = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_NBLOCKS_OFF) };
    if dv_nblocks > SIFT_FSM_MAX_EXTENT as u32 {
        return Ok(ptr::null_mut());
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let base = unsafe { sift_r3_dv_image_header(img) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut h = unsafe { *base };
    let oldlen = h.stream_len;
    let first = 1u64.max(payload_page(oldlen as u64));
    let limit = (u32::MAX as u64).min(payload_bytes(
        (dv_nblocks as u64).min(first + (MAX_GENERIC_XLOG_PAGES as u64) - 1),
    ));
    let pad = (((oldlen as u64 + 3) & !3) - oldlen as u64) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let is_v2 = dv_hdr_is_v2(unsafe { &*base });
    let hsz = core::mem::size_of::<CDvHeaderData>();
    let csz = core::mem::size_of::<CDvCoverage>();
    let mut cov = CDvCoverage::default();
    let mut cov_bytes = 0usize;
    if is_v2 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                base.cast::<u8>().add(hsz),
                (&mut cov as *mut CDvCoverage).cast::<u8>(),
                csz,
            );
        }
        cov_bytes = (cov.nwords as usize) * 8;
        if (hsz + csz + cov_bytes) as u64 > (SIFT_PAGE_PAYLOAD as u64) {
            return Ok(ptr::null_mut());
        }
    }
    if (dv_blk as u64) + (dv_nblocks as u64) > INVALID_BLOCK_NUMBER as u64 {
        return Err(corrupt_err(format!(
            "The deletion vector extent at block {dv_blk} is outside the relation."
        )));
    }
    if (oldlen as u64) + (pad as u64) + (n as u64) * 2 > limit {
        return Ok(ptr::null_mut());
    }
    let mut tail = vec![0u8; pad];
    let mut sorted = vec![CDvMark::default(); n.max(0) as usize];
    if n > 0 {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(marks, sorted.as_mut_ptr(), n as usize) };
    }
    if !encode_chunks(
        &mut tail,
        &mut h,
        &mut sorted,
        (limit - oldlen as u64) as usize,
    ) {
        return Ok(ptr::null_mut());
    }
    let mut dirty = vec![0u8; cov_bytes];
    if is_v2 && cov_bytes > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                base.cast::<u8>().add(hsz + csz),
                dirty.as_mut_ptr(),
                cov_bytes,
            );
        }
        let words = dirty.as_mut_ptr().cast::<u64>();
        for m in &sorted {
            if m.granule < h.ngranules {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *words.add((m.granule >> 6) as usize) |= 1u64 << (m.granule & 63) };
            }
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        cov.bitmap_crc = unsafe { sift_f2d_gran_part_desc_crc(dirty.as_ptr(), cov_bytes) };
    }
    h.ndead_total += n as u64;
    h.stream_len += tail.len() as u32;
    if (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0 {
        let base_pad = oldlen as usize + pad;
        let mut bytes = vec![0u8; base_pad];
        h.flags |= SIFT_DV_FLAG_DELTA_TAIL;
        h.pad = base_pad as u32;
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(base.cast::<u8>(), bytes.as_mut_ptr(), oldlen as usize) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        h.crc32c = unsafe { sift_dvd_base_crc(bytes.as_ptr().cast::<c_char>(), h.pad) };
    }
    let hdr_off = 100usize; // offsetof(SiftDvAppend, data) == 100
    let mut eb = SiftErrBuf::zeroed();
    let app =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_rb_alloc(cx, hdr_off + cov_bytes + tail.len(), false, false, &mut eb) }
            .cast::<CDvAppend>();
    if app.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    let app_hdr = CDvAppend {
        header: h,
        cov,
        oldlen,
        has_cov: is_v2,
        _pad: [0; 3],
        cov_bytes: cov_bytes as u32,
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            (&app_hdr as *const CDvAppend).cast::<u8>(),
            app.cast::<u8>(),
            hdr_off,
        );
        let data = app.cast::<u8>().add(hdr_off);
        if cov_bytes > 0 {
            ptr::copy_nonoverlapping(dirty.as_ptr(), data, cov_bytes);
        }
        if !tail.is_empty() {
            ptr::copy_nonoverlapping(tail.as_ptr(), data.add(cov_bytes), tail.len());
        }
    }
    Ok(app)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_read_coverage`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_read_coverage(
    p_0: *mut c_void,
    p_1: *const CPartDesc,
    p_2: *mut *mut u64,
    p_3: *mut u32,
    p_4: *mut u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_dv_read_coverage(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_dv_read_coverage(
    rel: *mut c_void,
    d: *const CPartDesc,
    bits_out: *mut *mut u64,
    nwords_out: *mut u32,
    stream_len_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ok = dv_read_coverage_impl(rel, d, bits_out, nwords_out, stream_len_out)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_v2_dirty_granules`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_v2_dirty_granules(
    p_0: *mut c_void,
    p_1: *const CPartDesc,
    p_2: u32,
    p_3: *mut u64,
    p_4: *mut u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_dv_v2_dirty_granules(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_dv_v2_dirty_granules(
    rel: *mut c_void,
    d: *const CPartDesc,
    ngranules: u32,
    dirty_bits: *mut u64,
    ndirty_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ok = dv_v2_dirty_granules_impl(rel, d, ngranules, dirty_bits, ndirty_out)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_prepare_delta(
    d: *const CPartDesc,
    img: *const c_void,
    marks: *const CDvMark,
    n: c_int,
    cx: *mut c_void,
    out: *mut *mut CDvAppend,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let app = dv_prepare_delta_impl(d, img, marks, n, cx)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = app };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_write_delta`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_write_delta(
    p_0: *mut c_void,
    p_1: *const CPartDesc,
    p_2: *const CDvAppend,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call(p_0, |eb| sift_r3_dv_write_delta(p_0, p_1, p_2, eb))
    };
}

pub unsafe extern "C" fn sift_r3_dv_write_delta(
    rel: *mut c_void,
    d: *const CPartDesc,
    append: *const CDvAppend,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_dv_write_delta_try(rel, d, append, eb)) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_stream_untailed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_stream_untailed(
    p_0: *mut c_void,
    p_1: u32,
    p_2: *mut u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_dv_stream_untailed(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_dv_stream_untailed(
    rel: *mut c_void,
    dv_blk: u32,
    len_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_dv_stream_untailed_try(rel, dv_blk, len_out, ok_out, eb)
        })
    }
}
