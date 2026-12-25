use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_manifest::wire::SiftColDeltaAnchor;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SiftPageType};

use crate::c_host::sift_host_check_interrupts;
use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftColDeltaBatch, SIFT_CDPG_LEAVES, SIFT_COL_DELTA_MAX_REC_BYTES,
};
use crate::ffi_guard;

use super::super::{
    INVALID_BLOCK_NUMBER, err_from_buf, internal_err, page_get_used, page_init_part,
    page_layout_ok, page_opaque_flags, page_opaque_type, page_seal, page_set_used, page_sum_ok,
    r3_alloc, r3_realloc, sift_r3_current_mcxt, sift_r3_pfree,
};
use super::*;

///
/// # Safety
/// `b` must be valid writable; `rec` must point to a valid record; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_batch_add(
    b: *mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid `b` and `rec`.
        let batch = unsafe { &mut *b };
        let mut h = SiftColDeltaEntryHdr::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                rec,
                (&raw mut h).cast::<u8>(),
                size_of::<SiftColDeltaEntryHdr>(),
            );
        }
        if batch.nbytes + u32::from(h.rec_bytes) > batch.cap {
            batch.cap = (batch.cap * 2).max(SIFT_COL_DELTA_MAX_REC_BYTES as u32);
            batch.bytes = if batch.bytes.is_null() {
                // SAFETY: allocates in CurrentMemoryContext via SIFT_HOST_TRY.
                unsafe { r3_alloc(sift_r3_current_mcxt(), batch.cap as usize, false, false)? }
            } else {
                // SAFETY: reallocates existing PG chunk via SIFT_HOST_TRY.
                unsafe { r3_realloc(batch.bytes.cast(), batch.cap as usize, false)? }
            };
        }
        // SAFETY: `batch.bytes` has room for `h.rec_bytes` at `batch.nbytes`.
        unsafe {
            ptr::copy_nonoverlapping(
                rec,
                batch.bytes.add(batch.nbytes as usize),
                h.rec_bytes as usize,
            );
            batch_note_record(batch, next, rec, &h)?;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_delta_batch_split`.
///
/// # Safety
/// `b` and `head` must be valid writable pointers; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_batch_split(
    b: *mut CSiftColDeltaBatch,
    room: u32,
    next: u64,
    head: *mut CSiftColDeltaBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid writable `b` and `head`.
        let batch = unsafe { &mut *b };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let head_ref = unsafe { &mut *head };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut prefix = unsafe { batch_slice(batch, 0, room, next)? };
        *head_ref = empty_batch();
        if prefix.nbytes == 0 {
            return Ok(());
        }
        // SAFETY: allocates prefix copy in CurrentMemoryContext.
        let copy =
            unsafe { r3_alloc(sift_r3_current_mcxt(), prefix.nbytes as usize, false, false)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(prefix.bytes, copy, prefix.nbytes as usize);
        }
        prefix.bytes = copy;
        prefix.cap = prefix.nbytes;
        *head_ref = prefix;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut rest = unsafe { batch_slice(batch, head_ref.nbytes, batch.nbytes, next)? };
        if rest.nbytes > 0 {
            // SAFETY: `rest.bytes` is a suffix inside `batch.bytes`.
            unsafe {
                ptr::copy(rest.bytes, batch.bytes, rest.nbytes as usize);
            }
        }
        rest.bytes = batch.bytes;
        rest.cap = batch.cap;
        *batch = rest;
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_col_delta_batch_free`.
///
/// # Safety
/// `b` must be a valid writable `CSiftColDeltaBatch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_batch_free(b: *mut CSiftColDeltaBatch) {
    // SAFETY: `b` is valid.
    let batch = unsafe { &mut *b };
    if !batch.bytes.is_null() {
        // SAFETY: `batch.bytes` was allocated via palloc.
        unsafe { sift_r3_pfree(batch.bytes.cast()) };
    }
    *batch = empty_batch();
}

/// Direct C-ABI export replacing `sift_col_delta_page_init`.
///
/// # Safety
/// `page` must point to a writable `BLCKSZ`-byte buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_page_init(
    page: *mut u8,
    pgen: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
) {
    // SAFETY: caller provides a writable `BLCKSZ` page buffer.
    let buf = unsafe { &mut *page.cast::<[u8; BLCKSZ]>() };
    let hdr = sift_f2_manifest::col_delta::SiftColDeltaPageData {
        magic: SIFT_COL_DELTA_MAGIC,
        flags: 0,
        nentries: 0,
        crc32c: 0,
        prev_blk,
        version: SIFT_COL_DELTA_VERSION,
        chain_pages,
        chain_mask: 0,
        min_xid: 0,
        max_xid: 0,
        part_gen_bloom: 0,
        attnum_bloom: 0,
        tid_bloom: 0,
    };
    page_init_part(buf, SiftPageType::ColDelta as u16, pgen, part_id);
    let _ = hdr.encode(
        &mut buf[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>()],
    );
    page_set_used(buf, size_of::<CSiftColDeltaPageData>() as u32);
    page_seal(buf);
}

fn decode_cd_page_hdr(page: &[u8; BLCKSZ]) -> CSiftColDeltaPageData {
    let d =
        sift_f2_manifest::col_delta::SiftColDeltaPageData::decode(&page[SIFT_PAGE_DATA_OFFSET..])
            .unwrap_or_default();
    CSiftColDeltaPageData {
        magic: d.magic,
        flags: d.flags,
        nentries: d.nentries,
        crc32c: d.crc32c,
        prev_blk: d.prev_blk,
        version: d.version,
        chain_pages: d.chain_pages,
        chain_mask: d.chain_mask,
        min_xid: d.min_xid,
        max_xid: d.max_xid,
        part_gen_bloom: d.part_gen_bloom,
        attnum_bloom: d.attnum_bloom,
        tid_bloom: d.tid_bloom,
    }
}

fn encode_cd_page_hdr(page: &mut [u8; BLCKSZ], h: &CSiftColDeltaPageData) {
    let d = sift_f2_manifest::col_delta::SiftColDeltaPageData {
        magic: h.magic,
        flags: h.flags,
        nentries: h.nentries,
        crc32c: h.crc32c,
        prev_blk: h.prev_blk,
        version: h.version,
        chain_pages: h.chain_pages,
        chain_mask: h.chain_mask,
        min_xid: h.min_xid,
        max_xid: h.max_xid,
        part_gen_bloom: h.part_gen_bloom,
        attnum_bloom: h.attnum_bloom,
        tid_bloom: h.tid_bloom,
    };
    let _ = d.encode(
        &mut page
            [SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>()],
    );
}

/// Direct C-ABI export replacing `sift_col_delta_page_append`.
///
/// # Safety
/// `page` must point to a writable `BLCKSZ`-byte page; `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_page_append(
    page: *mut u8,
    b: *const CSiftColDeltaBatch,
) -> bool {
    // SAFETY: caller provides valid writable `page` and readable `batch` (with `batch.bytes[0..nbytes]`).
    let (buf, batch, payload) = unsafe {
        let buf = &mut *page.cast::<[u8; BLCKSZ]>();
        let batch = &*b;
        let payload = if batch.nbytes == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(batch.bytes, batch.nbytes as usize)
        };
        (buf, batch, payload)
    };
    let used = page_get_used(buf) as usize;
    let mut h = decode_cd_page_hdr(buf);
    if (h.flags & SIFT_CDPG_SEALED) != 0 || used + payload.len() > SIFT_PAGE_PAYLOAD {
        return false;
    }
    if !payload.is_empty() {
        buf[SIFT_PAGE_DATA_OFFSET + used..SIFT_PAGE_DATA_OFFSET + used + payload.len()]
            .copy_from_slice(payload);
    }
    h.nentries = h.nentries.wrapping_add(batch.nentries);
    h.chain_mask = cd_prefix(&h) | cd_chain_mask(batch.attnum_bloom);
    h.flags |= batch.page_flags | SIFT_CDPG_CHAIN_MASK;
    h.part_gen_bloom |= batch.part_gen_bloom;
    h.attnum_bloom |= batch.attnum_bloom;
    h.tid_bloom |= batch.tid_bloom;
    if batch.nentries > 0 {
        widen_xids(&mut h.min_xid, &mut h.max_xid, batch.min_xid);
        widen_xids(&mut h.min_xid, &mut h.max_xid, batch.max_xid);
    }
    encode_cd_page_hdr(buf, &h);
    page_set_used(buf, (used + payload.len()) as u32);
    page_seal(buf);
    true
}

unsafe fn check_records(page: &[u8; BLCKSZ], h: &CSiftColDeltaPageData) -> *const c_char {
    let mut seen = empty_batch();
    let used = page_get_used(page) as usize;
    let mut off = SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>();
    let end_off = SIFT_PAGE_DATA_OFFSET + used;
    let mut n: c_int = 0;
    while off < end_off {
        let slice = &page[off..end_off];
        // SAFETY: `slice` bounds one or more whole records inside `page`.
        let why = unsafe { record_check(slice.as_ptr(), slice.len() as u32, &mut seen) };
        if !why.is_null() {
            return why;
        }
        let Ok(rh) = SiftColDeltaEntryHdr::decode(slice) else {
            return c"a record of a page is truncated".as_ptr();
        };
        // SAFETY: `record_check` validated record header and length inside `slice`.
        n += unsafe { sift_col_delta_rec_rows(slice.as_ptr()) } as c_int;
        off += rh.rec_bytes as usize;
    }
    if n != c_int::from(h.nentries) {
        return c"the records of a page are not as many as its header says".as_ptr();
    }
    if (seen.part_gen_bloom & !h.part_gen_bloom) != 0
        || (seen.attnum_bloom & !h.attnum_bloom) != 0
        || (seen.tid_bloom & !h.tid_bloom) != 0
    {
        return c"a bloom filter of a page misses a record it holds".as_ptr();
    }
    if (cd_chain_mask(seen.attnum_bloom) & !cd_prefix(h)) != 0 {
        return c"the column delta chain mask misses a record".as_ptr();
    }
    if (seen.page_flags & !h.flags) != 0 {
        return c"a record patches a time column that its page does not say".as_ptr();
    }
    if n > 0 && (h.min_xid == 0 || h.max_xid == 0 || h.min_xid > h.max_xid) {
        return c"the writers of a page are not a range".as_ptr();
    }
    ptr::null()
}

/// FFI entrypoint for `sift_col_delta_page_summary`.
///
/// # Safety
/// `page` must be a readable `BLCKSZ` page; `seen` writable; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_delta_page_summary(
    page: *const u8,
    seen: *mut CSiftColDeltaBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid `page` and writable `seen`.
        let (buf, out) = unsafe { (&*page.cast::<[u8; BLCKSZ]>(), &mut *seen) };
        *out = empty_batch();
        let used = page_get_used(buf) as usize;
        let mut off = SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>();
        let end_off = SIFT_PAGE_DATA_OFFSET + used;
        while off < end_off {
            let slice = &buf[off..end_off];
            let rh = SiftColDeltaEntryHdr::decode(slice)?;
            // SAFETY: validated record fits within `slice`.
            unsafe {
                bloom_of_record(out, &rh, slice.as_ptr())?;
                out.nentries = out
                    .nentries
                    .wrapping_add(sift_col_delta_rec_rows(slice.as_ptr()) as u16);
            }
            off += rh.rec_bytes as usize;
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_col_delta_page_check`.
///
/// # Safety
/// `page` must point to a readable `BLCKSZ`-byte page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_page_check(page: *const u8) -> *const c_char {
    // SAFETY: caller provides a readable `BLCKSZ` page buffer.
    let buf = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
    if !page_layout_ok(buf) {
        return c"a page of the chain is not laid out as a page of the index".as_ptr();
    }
    if page_opaque_type(buf) != SiftPageType::ColDelta as u16 || page_opaque_flags(buf) != 0 {
        return c"a page of the chain is not a column delta page".as_ptr();
    }
    if (page_get_used(buf) as usize) < size_of::<CSiftColDeltaPageData>() || !page_sum_ok(buf) {
        return c"a page of the chain does not match its checksum".as_ptr();
    }
    let h = decode_cd_page_hdr(buf);
    if h.magic != SIFT_COL_DELTA_MAGIC
        || h.version != SIFT_COL_DELTA_VERSION
        || ((h.flags & SIFT_CDPG_CHAIN_MASK) == 0 && h.chain_mask != 0)
        || (h.flags & !SIFT_CDPG_KNOWN) != 0
        || h.chain_pages < 1
    {
        return c"a page of the chain has a header this format does not have".as_ptr();
    }
    // SAFETY: header validated.
    unsafe { check_records(buf, &h) }
}

/// Direct C-ABI export replacing `sift_col_delta_batch_pages`.
///
/// # Safety
/// `b` must be valid.
pub(crate) unsafe fn sift_col_delta_batch_pages(b: *const CSiftColDeltaBatch) -> u32 {
    // SAFETY: caller provides valid batch with `bytes[0..nbytes]`.
    let bytes = unsafe {
        let batch = &*b;
        if batch.nbytes == 0 {
            return 0;
        }
        core::slice::from_raw_parts(batch.bytes, batch.nbytes as usize)
    };
    let mut pages = 0u32;
    let mut room = 0u32;
    let mut off = 0usize;
    while off < bytes.len() {
        let Ok(h) = SiftColDeltaEntryHdr::decode(&bytes[off..]) else {
            break;
        };
        let rec_b = u32::from(h.rec_bytes);
        if pages == 0 || room < rec_b {
            pages += 1;
            room = SIFT_COL_DELTA_PAGE_ROOM as u32;
        }
        room -= rec_b;
        off += rec_b as usize;
    }
    pages
}

/// FFI entrypoint for `sift_col_delta_chain_append`.
///
/// # Safety
/// All pointers must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_chain_append(
    w: *const c_void,
    a: *mut SiftColDeltaAnchor,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    max_pages: u32,
    out_remaining: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid anchor and batch pointers.
        let anchor = unsafe { &mut *a };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let batch = unsafe { &mut *b };
        let fresh = !anchor_has_chain(anchor);
        let leaves = (batch.page_flags & SIFT_CDPG_LEAVES) != 0;
        let mut indexed = (anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0;
        let mut flags = anchor.flags | anchor_flags_of(batch.page_flags);
        let bmin = batch.min_xid;
        let bmax = batch.max_xid;

        if u32::from(anchor.npages) > max_pages || (fresh && max_pages == 0) {
            // SAFETY: `out_remaining` is writable.
            unsafe { *out_remaining = u32::from(batch.nentries) };
            return Ok(());
        }
        let mut data_head = if fresh || !indexed {
            anchor.delta_head_blkno
        } else {
            let mut dh = INVALID_BLOCK_NUMBER;
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                unsafe {
                    sift_r3_cd_writer_dir_data_head_try(w, anchor.delta_head_blkno, &mut dh, eb)
                }
            })?;
            dh
        };
        if fresh || leaves {
            flags = if leaves {
                flags & !SIFT_CDLA_TID_ONLY
            } else {
                flags | SIFT_CDLA_TID_ONLY
            };
        }
        if flags != anchor.flags {
            anchor.flags = flags;
            if !fresh {
                crate::guard::host_try(|eb| {
                    // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                    unsafe { sift_r3_cd_writer_commit_anchor_try(w, anchor, eb) }
                })?;
            }
        }
        if !fresh {
            let mut ok = false;
            let dir_head = if indexed {
                anchor.delta_head_blkno
            } else {
                INVALID_BLOCK_NUMBER
            };
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                unsafe {
                    sift_r3_cd_writer_append_head_try(
                        w, data_head, dir_head, batch, next, &mut ok, eb,
                    )
                }
            })?;
            if ok {
                anchor.max_xid = fxid_max(anchor.max_xid, bmax);
            }
        }
        let mut remaining = u32::from(batch.nentries);
        // SAFETY: `batch` is valid.
        let mut npages = unsafe { sift_col_delta_batch_pages(batch) };
        npages = npages.min(max_pages - u32::from(anchor.npages));
        if u32::from(anchor.npages) + npages > u32::from(u16::MAX) {
            return Err(internal_err(format!(
                "column delta chain page count {} + {} overflows uint16",
                anchor.npages, npages
            )));
        }
        let mut pgen = 0u64;
        let mut blks: Vec<u32> = Vec::new();
        let mut added: Vec<CSiftColDeltaBatch> = Vec::new();
        if npages > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                unsafe { sift_r3_cd_writer_reserve_gens_try(w, npages, &mut pgen, eb) }
            })?;
            blks.reserve(npages as usize);
            added.reserve(npages as usize);
        }
        let mut off = 0u32;
        while off < batch.nbytes && u32::from(anchor.npages) < max_pages {
            // SAFETY: `batch` is valid.
            let mut part =
                unsafe { batch_slice(batch, off, SIFT_COL_DELTA_PAGE_ROOM as u32, next)? };
            off += part.nbytes;
            remaining -= u32::from(part.nentries);
            if !indexed && anchor.npages >= SIFT_CDDIR_FLAT_PAGES {
                let mut new_dir = INVALID_BLOCK_NUMBER;
                crate::guard::host_try(|eb| {
                    // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                    unsafe {
                        sift_r3_cd_writer_dir_promote_try(
                            w,
                            data_head,
                            c_int::from(anchor.npages),
                            &mut new_dir,
                            eb,
                        )
                    }
                })?;
                anchor.delta_head_blkno = new_dir;
                anchor.flags |= SIFT_CDLA_INDEXED_DIR;
                indexed = true;
            }
            let mut new_blk = INVALID_BLOCK_NUMBER;
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                unsafe {
                    sift_r3_cd_writer_new_page_try(
                        w,
                        &part,
                        data_head,
                        anchor.npages + 1,
                        pgen,
                        &mut new_blk,
                        eb,
                    )
                }
            })?;
            pgen += 1;
            data_head = new_blk;
            if indexed {
                blks.push(data_head);
                part.bytes = ptr::null_mut();
                added.push(part);
            } else {
                anchor.delta_head_blkno = data_head;
            }
            anchor.npages += 1;
            anchor.min_xid = fxid_min(anchor.min_xid, bmin);
            anchor.max_xid = fxid_max(anchor.max_xid, bmax);
        }
        if !added.is_empty() {
            let mut new_dir = INVALID_BLOCK_NUMBER;
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                unsafe {
                    sift_r3_cd_writer_dir_add_try(
                        w,
                        anchor.delta_head_blkno,
                        blks.as_ptr(),
                        added.as_ptr(),
                        added.len() as c_int,
                        &mut new_dir,
                        eb,
                    )
                }
            })?;
            anchor.delta_head_blkno = new_dir;
        }
        if npages > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
                unsafe { sift_r3_cd_writer_commit_anchor_try(w, anchor, eb) }
            })?;
        }
        // SAFETY: `batch` is valid.
        unsafe { sift_col_delta_batch_free(batch) };
        // SAFETY: `out_remaining` is writable.
        unsafe { *out_remaining = remaining };
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_col_delta_check_link`.
///
/// # Safety
/// `page` must point to a readable `BLCKSZ`-byte page.
pub unsafe extern "C" fn sift_col_delta_check_link(
    page: *const u8,
    depth: c_int,
    prev: u32,
) -> *const c_char {
    // SAFETY: caller provides a readable `BLCKSZ` page.
    let buf = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
    let h = decode_cd_page_hdr(buf);
    if c_int::from(h.chain_pages) != depth {
        return c"a page of the chain is not as deep as the chain says".as_ptr();
    }
    if h.prev_blk != prev {
        return c"the chain is not as long as its anchor says".as_ptr();
    }
    ptr::null()
}

/// FFI entrypoint for `sift_col_delta_chain_read_pruned`.
///
/// # Safety
/// `anchor`, `reader`, `out`, `out_why` must be valid; `prune` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_chain_read_pruned(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
    out_why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let anc = unsafe { &*anchor };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let chain = unsafe { &mut *out };
        *chain = CSiftColDeltaChain {
            npages: 0,
            arena: ptr::null_mut(),
            blks: ptr::null_mut(),
            ndir: 0,
            dir_blks: ptr::null_mut(),
            nchain: 0,
        };
        if !anchor_sane(anc) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_why = c"the anchor of a chain is not one of this format".as_ptr() };
            return Ok(());
        }
        if !anchor_has_chain(anc) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_why = ptr::null() };
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let why: *const c_char = if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            let mut w: *const c_char = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded C helper.
                unsafe { sift_r3_cddir_chain_read_try(anchor, reader, prune, out, &mut w, eb) }
            })?;
            w
        } else {
            let n = usize::from(anc.npages);
            // SAFETY: allocates in CurrentMemoryContext.
            let cx = unsafe { sift_r3_current_mcxt() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            chain.arena = unsafe { r3_alloc(cx, n * BLCKSZ, false, false)? };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            chain.blks = unsafe { r3_alloc(cx, n * size_of::<u32>(), false, false)?.cast() };
            let mut blk = anc.delta_head_blkno;
            let mut w: *const c_char = ptr::null();
            let mut i = n;
            while i > 0 && w.is_null() {
                i -= 1;
                // SAFETY: checks PG interrupts safely via SIFT_HOST_TRY.
                let ist = unsafe { sift_host_check_interrupts(&mut eb) };
                if ist != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_col_delta_chain_free(chain) };
                    return Err(err_from_buf(ist, &eb));
                }
                // SAFETY: `i < n`.
                unsafe { *chain.blks.add(i) = blk };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let dst = unsafe { chain.arena.add(i * BLCKSZ) };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let st = unsafe { sift_r3_cd_reader_read_try(reader, blk, dst, &mut w, &mut eb) };
                if st != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_col_delta_chain_free(chain) };
                    return Err(err_from_buf(st, &eb));
                }
                if w.is_null() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    w = unsafe { sift_col_delta_page_check(dst) };
                }
                // SAFETY: `dst` points to a readable `BLCKSZ` page buffer.
                let prev = decode_cd_page_hdr(unsafe { &*dst.cast::<[u8; BLCKSZ]>() }).prev_blk;
                if w.is_null() {
                    let expect_prev = if i == 0 { INVALID_BLOCK_NUMBER } else { prev };
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    w = unsafe { sift_col_delta_check_link(dst, (i + 1) as c_int, expect_prev) };
                }
                blk = prev;
            }
            chain.npages = n as c_int;
            chain.nchain = n as c_int;
            w
        };
        if !why.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_col_delta_chain_free(chain) };
        }
        // SAFETY: `out_why` is writable.
        unsafe { *out_why = why };
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_col_delta_chain_free`.
///
/// # Safety
/// `c` must be a valid writable `CSiftColDeltaChain`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_free(c: *mut CSiftColDeltaChain) {
    // SAFETY: `c` is valid.
    let ch = unsafe { &mut *c };
    if !ch.arena.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(ch.arena.cast()) };
    }
    if !ch.blks.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(ch.blks.cast()) };
    }
    if !ch.dir_blks.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(ch.dir_blks.cast()) };
    }
    *ch = CSiftColDeltaChain {
        npages: 0,
        arena: ptr::null_mut(),
        blks: ptr::null_mut(),
        ndir: 0,
        dir_blks: ptr::null_mut(),
        nchain: 0,
    };
}

/// FFI entrypoint for `sift_col_delta_judge`.
///
/// # Safety
/// `last`, `ops`, `out` must be valid; `loc` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_judge(
    loc: *const c_void,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
    ops: *const c_void,
    out: *mut CSiftColDeltaVerdict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let l = unsafe { &*last };
        let mut v = CSiftColDeltaVerdict {
            result: TM_OK,
            xmax: 0,
            cmax: 0,
            acked: false,
        };
        if !l.found {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = v };
            return Ok(());
        }
        let mut is_current = false;
        let mut in_progress = false;
        let mut visible = false;
        let mut acked = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `SIFT_HOST_TRY`-guarded C callback wrapper.
            unsafe {
                sift_r3_cd_ops_judge_try(
                    loc,
                    tid,
                    cid,
                    last,
                    ops,
                    &mut is_current,
                    &mut in_progress,
                    &mut visible,
                    &mut acked,
                    eb,
                )
            }
        })?;
        if is_current {
            if l.cid >= cid {
                v.result = TM_SELF_MODIFIED;
            }
        } else if in_progress {
            v.result = TM_BEING_MODIFIED;
        } else if !visible {
            if acked {
                v.acked = true;
            } else {
                v.result = TM_UPDATED;
            }
        }
        if v.result != TM_OK {
            v.xmax = l.xid;
            v.cmax = l.cid;
        }
        // SAFETY: `out` is writable.
        unsafe { *out = v };
        Ok(())
    })
}
