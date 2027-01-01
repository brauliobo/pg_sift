use crate::c::sift_host_check_interrupts;
use crate::f2::manifest::col_delta_types::{CSiftColDeltaBatch, SIFT_CDPG_LEAVES, SIFT_COL_DELTA_MAX_REC_BYTES};
use crate::manifest::INVALID_BLOCK_NUMBER;
use crate::manifest::col_delta::*;
use crate::manifest::{
    SiftPageOpaque, err_from_buf, internal_err, page_init, page_kind, page_layout_ok, page_seal, page_set_used,
    page_sum_ok, page_used, sift_r3_pfree, try_alloc, try_realloc,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::xid::fxid_older;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_manifest::wire::SiftColDeltaAnchor;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_pg_base::pg::{McxtOps as _, McxtRef};
use sift_pg_base::pg::{pg_try_call, xact};
use sift_pg_table::cd::dir_cov_pg::CSiftColDeltaPageReader;
use sift_pg_table::leaf::cd_disk::CSiftColDeltaWriter;
pub unsafe fn sift_rs_col_delta_batch_add(
    batch: &mut CSiftColDeltaBatch,
    next: u64,
    rec: &[u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = SiftColDeltaEntryHdr::decode(rec).map_err(|_| internal_err("a record is shorter than its header"))?;
        if batch.nbytes + u32::from(h.rec_bytes) > batch.cap {
            let cap = (batch.cap * 2).max(SIFT_COL_DELTA_MAX_REC_BYTES as u32);
            batch.bytes = if batch.bytes.is_null() {
                try_alloc(McxtRef::from_raw(xact::current_context()), cap as usize, false, false)?
            } else {
                try_realloc(batch.bytes.cast(), cap as usize, false)?
            };
            batch.cap = cap;
        }
        sift_pg_base::guard::copy_opt(rec.as_ptr(), batch.bytes.add(batch.nbytes as usize), h.rec_bytes as usize);
        batch_note_record(batch, next, rec, &h)?;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_batch_split(
    batch: &mut CSiftColDeltaBatch,
    room: u32,
    next: u64,
    head_ref: &mut CSiftColDeltaBatch,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut prefix = batch_slice(batch, 0, room, next)?;
        *head_ref = empty_batch();
        if prefix.nbytes == 0 {
            return Ok(());
        }
        let copy = try_alloc(McxtRef::from_raw(xact::current_context()), prefix.nbytes as usize, false, false)?;
        sift_pg_base::guard::copy_opt(prefix.bytes, copy, prefix.nbytes as usize);
        prefix.bytes = copy;
        prefix.cap = prefix.nbytes;
        *head_ref = prefix;
        let mut rest = batch_slice(batch, head_ref.nbytes, batch.nbytes, next)?;
        if rest.nbytes > 0 {
            ptr::copy(rest.bytes, batch.bytes, rest.nbytes as usize);
        }
        rest.bytes = batch.bytes;
        rest.cap = batch.cap;
        *batch = rest;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_delta_batch_free(b: *mut CSiftColDeltaBatch) {
    unsafe {
        let batch = &mut *b;
        if !batch.bytes.is_null() {
            sift_r3_pfree(batch.bytes);
        }
        *batch = empty_batch();
    }
}
pub fn sift_col_delta_page_init(buf: &mut [u8; BLCKSZ], pgen: u64, part_id: u32, prev_blk: u32, chain_pages: u16) {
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
    page_init(buf, SiftPageType::ColDelta as u16, pgen, part_id);
    let _ = hdr.encode(&mut buf[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>()]);
    page_set_used(buf, size_of::<CSiftColDeltaPageData>());
    page_seal(buf);
}
fn decode_cd_page_hdr(page: &[u8; BLCKSZ]) -> CSiftColDeltaPageData {
    let d =
        sift_f2_manifest::col_delta::SiftColDeltaPageData::decode(&page[SIFT_PAGE_DATA_OFFSET..]).unwrap_or_default();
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
/// # Safety
/// `chain` was read by a chain reader and is not freed.
pub unsafe fn chain_touches(chain: &CSiftColDeltaChain, attnum_bloom: u64) -> bool {
    unsafe {
        sift_pg_base::guard::opt_slice(chain.arena.cast::<[u8; BLCKSZ]>().cast_const(), chain.npages.max(0) as usize)
    }
    .iter()
    .any(|page| decode_cd_page_hdr(page).attnum_bloom & attnum_bloom != 0)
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
    let _ = d.encode(&mut page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>()]);
}
pub unsafe fn sift_col_delta_page_append(buf: &mut [u8; BLCKSZ], batch: &CSiftColDeltaBatch) -> bool {
    let payload = unsafe { sift_pg_base::guard::opt_slice(batch.bytes, batch.nbytes as usize) };
    let used = page_used(buf);
    let mut h = decode_cd_page_hdr(buf);
    if (h.flags & SIFT_CDPG_SEALED) != 0 || used + payload.len() > SIFT_PAGE_PAYLOAD {
        return false;
    }
    if !payload.is_empty() {
        buf[SIFT_PAGE_DATA_OFFSET + used..SIFT_PAGE_DATA_OFFSET + used + payload.len()].copy_from_slice(payload);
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
    page_set_used(buf, used + payload.len());
    page_seal(buf);
    true
}
fn check_records(page: &[u8; BLCKSZ], h: &CSiftColDeltaPageData) -> Result<(), &'static core::ffi::CStr> {
    let mut seen = empty_batch();
    let used = page_used(page);
    let mut rem = &page[SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>()..SIFT_PAGE_DATA_OFFSET + used];
    let mut n: c_int = 0;
    while !rem.is_empty() {
        record_check(rem, Some(&mut seen))?;
        let Ok(rh) = SiftColDeltaEntryHdr::decode(rem) else {
            return Err(c"a record of a page is truncated");
        };
        n += unsafe { sift_col_delta_rec_rows(rem.as_ptr()) } as i32;
        rem = &rem[rh.rec_bytes as usize..];
    }
    if n != c_int::from(h.nentries) {
        return Err(c"the records of a page are not as many as its header says");
    }
    if (seen.part_gen_bloom & !h.part_gen_bloom) != 0
        || (seen.attnum_bloom & !h.attnum_bloom) != 0
        || (seen.tid_bloom & !h.tid_bloom) != 0
    {
        return Err(c"a bloom filter of a page misses a record it holds");
    }
    if (cd_chain_mask(seen.attnum_bloom) & !cd_prefix(h)) != 0 {
        return Err(c"the column delta chain mask misses a record");
    }
    if (seen.page_flags & !h.flags) != 0 {
        return Err(c"a record patches a time column that its page does not say");
    }
    if n > 0 && (h.min_xid == 0 || h.max_xid == 0 || h.min_xid > h.max_xid) {
        return Err(c"the writers of a page are not a range");
    }
    Ok(())
}
pub unsafe extern "C" fn sift_rs_col_delta_page_summary(
    page: *const u8,
    seen: *mut CSiftColDeltaBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let (buf, out) = unsafe { (&*page.cast::<[u8; BLCKSZ]>(), &mut *seen) };
        *out = empty_batch();
        let used = page_used(buf);
        let mut rem = &buf[SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>()..SIFT_PAGE_DATA_OFFSET + used];
        while !rem.is_empty() {
            let rh = SiftColDeltaEntryHdr::decode(rem)?;
            unsafe {
                bloom_of_record(out, &rh, &rem[..rh.rec_bytes as usize])?;
                out.nentries = out.nentries.wrapping_add(sift_col_delta_rec_rows(rem.as_ptr()) as u16);
            }
            rem = &rem[rh.rec_bytes as usize..];
        }
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_col_delta_page_check(page: *const u8) -> *const c_char {
    let buf = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
    if !page_layout_ok(buf) {
        return c"a page of the chain is not laid out as a page of the index".as_ptr();
    }
    if page_kind(buf) != SiftPageType::ColDelta as u16 || SiftPageOpaque::decode(buf).flags != 0 {
        return c"a page of the chain is not a column delta page".as_ptr();
    }
    if page_used(buf) < size_of::<CSiftColDeltaPageData>() || !page_sum_ok(buf) {
        return c"a page of the chain does not match its checksum".as_ptr();
    }
    let h = decode_cd_page_hdr(buf);
    if h.magic != SIFT_COL_DELTA_MAGIC
        || h.version != SIFT_COL_DELTA_VERSION
        || ((h.flags & SIFT_CDPG_CHAIN_MASK) == 0 && h.chain_mask != 0)
        || (h.flags & !DELTA_PAGE_FLAGS) != 0
        || h.chain_pages < 1
    {
        return c"a page of the chain has a header this format does not have".as_ptr();
    }
    check_records(buf, &h).err().map_or(ptr::null(), core::ffi::CStr::as_ptr)
}
pub(crate) unsafe fn sift_col_delta_batch_pages(batch: &CSiftColDeltaBatch) -> u32 {
    let bytes = unsafe {
        if batch.nbytes == 0 {
            return 0;
        }
        sift_pg_base::guard::opt_slice(batch.bytes, batch.nbytes as usize)
    };
    let mut pages = 0u32;
    let mut room = 0u32;
    let mut rem = bytes;
    while let Ok(h) = SiftColDeltaEntryHdr::decode(rem) {
        let rec_b = u32::from(h.rec_bytes);
        if pages == 0 || room < rec_b {
            pages += 1;
            room = DELTA_PAGE_CAPACITY as u32;
        }
        room -= rec_b;
        rem = &rem[rec_b as usize..];
    }
    pages
}
pub unsafe fn sift_rs_col_delta_chain_append(
    w: &CSiftColDeltaWriter,
    anchor: &mut SiftColDeltaAnchor,
    batch: &mut CSiftColDeltaBatch,
    next: u64,
    max_pages: u32,
    out_remaining: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fresh = !anchor_has_chain(anchor);
        let leaves = (batch.page_flags & SIFT_CDPG_LEAVES) != 0;
        let mut indexed = (anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0;
        let mut flags = anchor.flags | anchor_flags_of(batch.page_flags);
        let bmin = batch.min_xid;
        let bmax = batch.max_xid;
        if u32::from(anchor.npages) > max_pages || (fresh && max_pages == 0) {
            *out_remaining = u32::from(batch.nentries);
            return Ok(());
        }
        let mut data_head = if fresh || !indexed {
            anchor.delta_head_blkno
        } else {
            pg_try_call(|| (w.dir_data_head)(w.ctx, anchor.delta_head_blkno))?
        };
        if fresh || leaves {
            flags = if leaves { flags & !SIFT_CDLA_TID_ONLY } else { flags | SIFT_CDLA_TID_ONLY };
        }
        if flags != anchor.flags {
            anchor.flags = flags;
            if !fresh {
                pg_try_call(|| (w.commit_anchor)(w.ctx, ptr::from_ref(anchor).cast()))?;
            }
        }
        if !fresh {
            let dir_head = if indexed { anchor.delta_head_blkno } else { INVALID_BLOCK_NUMBER };
            let waiting = batch.nentries;
            if pg_try_call(|| {
                (w.append_head)(
                    w.ctx,
                    data_head,
                    dir_head,
                    ptr::from_mut(batch).cast(),
                    sift_pg_core::sys::common::CFullTransactionId { value: next },
                )
            })? {
                anchor.max_xid = fxid_max(anchor.max_xid, bmax);
            } else if batch.nentries != waiting {
                return Err(internal_err(format!(
                    "column delta batch lost {} of {waiting} records",
                    waiting - batch.nentries
                )));
            }
        }
        let mut remaining = u32::from(batch.nentries);
        let mut npages = sift_col_delta_batch_pages(batch);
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
            pgen = pg_try_call(|| (w.reserve_gens)(w.ctx, npages))?;
            blks.reserve(npages as usize);
            added.reserve(npages as usize);
        }
        let mut off = 0u32;
        while batch.nbytes > off && u32::from(anchor.npages) < max_pages {
            let mut part = batch_slice(batch, off, DELTA_PAGE_CAPACITY as u32, next)?;
            off += part.nbytes;
            remaining -= u32::from(part.nentries);
            if !indexed && anchor.npages >= SIFT_CDDIR_FLAT_PAGES {
                anchor.delta_head_blkno =
                    pg_try_call(|| (w.dir_promote)(w.ctx, data_head, c_int::from(anchor.npages)))?;
                anchor.flags |= SIFT_CDLA_INDEXED_DIR;
                indexed = true;
            }
            data_head =
                pg_try_call(|| (w.new_page)(w.ctx, ptr::from_ref(&part).cast(), data_head, anchor.npages + 1, pgen))?;
            pgen += 1;
            if indexed {
                blks.push(data_head);
                part.bytes = ptr::null_mut();
                added.push(part);
            } else {
                anchor.delta_head_blkno = data_head;
            }
            anchor.npages += 1;
            anchor.min_xid = fxid_older(anchor.min_xid, bmin);
            anchor.max_xid = fxid_max(anchor.max_xid, bmax);
        }
        if !added.is_empty() {
            anchor.delta_head_blkno = pg_try_call(|| {
                (w.dir_add)(w.ctx, anchor.delta_head_blkno, blks.as_ptr(), added.as_ptr().cast(), added.len() as i32)
            })?;
        }
        if npages > 0 {
            pg_try_call(|| (w.commit_anchor)(w.ctx, ptr::from_ref(anchor).cast()))?;
        }
        sift_col_delta_batch_free(batch);
        *out_remaining = remaining;
        Ok(())
    }
}
pub fn sift_col_delta_check_link(buf: &[u8; BLCKSZ], depth: c_int, prev: u32) -> Result<(), &'static core::ffi::CStr> {
    let h = decode_cd_page_hdr(buf);
    if c_int::from(h.chain_pages) != depth {
        return Err(c"a page of the chain is not as deep as the chain says");
    }
    if h.prev_blk != prev {
        return Err(c"the chain is not as long as its anchor says");
    }
    Ok(())
}
pub unsafe fn sift_rs_col_delta_chain_read_pruned(
    anchor: *const SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
    out_why: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (anc, chain) = (&*anchor, &mut *out);
        *chain = CSiftColDeltaChain {
            npages: 0,
            arena: ptr::null_mut(),
            blks: ptr::null_mut(),
            ndir: 0,
            dir_blks: ptr::null_mut(),
            nchain: 0,
        };
        if !anchor_sane(anc) {
            *out_why = c"the anchor of a chain is not one of this format".as_ptr();
            return Ok(());
        }
        if !anchor_has_chain(anc) {
            *out_why = ptr::null();
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let why: *const c_char = if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            sift_pg_table::cd::maint::sift_rs_cddir_chain_read_full(
                &*ptr::from_ref(anc).cast(),
                &*reader.cast(),
                prune.cast::<sift_pg_table::cd::dir_cov_pg::CSiftColDeltaPrune>().as_ref(),
                &mut *ptr::from_mut(chain).cast(),
            )?
        } else {
            let reader = &*reader.cast::<CSiftColDeltaPageReader>();
            let n = usize::from(anc.npages);
            let cx = xact::current_context();
            chain.arena = try_alloc(McxtRef::from_raw(cx), n * BLCKSZ, false, false)?;
            chain.blks = try_alloc(McxtRef::from_raw(cx), n * size_of::<u32>(), false, false)?.cast();
            let mut blk = anc.delta_head_blkno;
            let mut w: *const c_char = ptr::null();
            let mut i = n;
            while i > 0 && w.is_null() {
                i -= 1;
                let ist = sift_host_check_interrupts(&mut eb);
                if ist != SiftStatus::Ok {
                    sift_col_delta_chain_free(chain);
                    return Err(err_from_buf(ist, &eb));
                }
                *chain.blks.add(i) = blk;
                let dst = chain.arena.add(i * BLCKSZ);
                w = match pg_try_call(|| (reader.read)(reader.ctx, blk, dst.cast())) {
                    Ok(why) => why,
                    Err(e) => {
                        sift_col_delta_chain_free(chain);
                        return Err(e);
                    }
                };
                if w.is_null() {
                    w = sift_col_delta_page_check(dst);
                }
                let prev = decode_cd_page_hdr(&*dst.cast::<[u8; BLCKSZ]>()).prev_blk;
                if w.is_null() {
                    let expect_prev = if i == 0 { INVALID_BLOCK_NUMBER } else { prev };
                    w = sift_col_delta_check_link(&*dst.cast(), (i + 1) as i32, expect_prev)
                        .err()
                        .map_or(ptr::null(), core::ffi::CStr::as_ptr);
                }
                blk = prev;
            }
            chain.npages = n as i32;
            chain.nchain = n as i32;
            w
        };
        if !why.is_null() {
            sift_col_delta_chain_free(chain);
        }
        *out_why = why;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_delta_chain_free(c: *mut CSiftColDeltaChain) {
    unsafe {
        let ch = &mut *c;
        for p in [ch.arena.cast::<u8>(), ch.blks.cast(), ch.dir_blks.cast()] {
            if !p.is_null() {
                sift_r3_pfree(p);
            }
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
}
pub unsafe fn sift_rs_col_delta_judge(
    loc: &sift_shm::RelFileLocator,
    tid: u64,
    cid: u32,
    l: &CSiftColDeltaLast,
    ops: &sift_pg_table::leaf::cd_exec::CSiftColDeltaOps,
) -> Result<CSiftColDeltaVerdict, sift_host::SiftError> {
    let mut v = CSiftColDeltaVerdict { result: TM_OK, xmax: 0, cmax: 0, acked: false };
    if !l.found {
        return Ok(v);
    }
    unsafe {
        pg_try_call(|| {
            if (ops.is_current)(ops.ctx, l.xid) {
                if l.cid >= cid {
                    v.result = TM_SELF_MODIFIED;
                }
            } else if (ops.in_progress)(ops.ctx, l.xid) {
                v.result = TM_BEING_MODIFIED;
            } else if !(ops.visible)(ops.ctx, l.xid, l.cid) {
                v.acked = sift_pg_table::cd::epq::sift_epq_ack_matches(loc, tid, cid, &*ptr::from_ref(l).cast());
                if !v.acked {
                    v.result = TM_UPDATED;
                }
            }
        })?;
        if v.result != TM_OK {
            v.xmax = l.xid;
            v.cmax = l.cid;
        }
        Ok(v)
    }
}
