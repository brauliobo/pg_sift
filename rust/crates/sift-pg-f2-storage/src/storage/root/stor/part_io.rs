use crate::c::sift_host_free;
use crate::f2::manifest::fsm::release_guard::{sift_fsm_release_quiet, sift_rs_uncommitted_guard_alloc_meta};
use crate::f2::manifest::fsm::rt::alloc_stream;
use crate::f2::manifest::fsm::rt_release::alloc_meta_page_top;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::rt_parts::new_gen_inner;
use crate::f2::manifest::rt::io_meta::f2_pages;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::consts::SIFT_EXTLIST_CAP;
use crate::f2::storage::compact::runner::vac::maint_api::sift_maint_page_write_cost;
use crate::f2::storage::granule::part::write_abi::{CPartAdmission, CSecInput};
use crate::f2::storage::part::base::{CBlockReq, CCopySlice};
use crate::f2::storage::part::preferred::{sift_part_preferred_of, sift_part_take_preferred};
use crate::f2::storage::root::stor::{PartitionTier, StorageAccess, StoreLayout, sql_err};
use crate::host::sift_rs_r3_meta_resolve_minor;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_f2_part::read_extlist;
use sift_host::SiftError;
use sift_pg_base::pg::{RelFields as _, xact};
/// The page `block` if the part still holds it from the last read.
fn held_page<'p>(part: PartViewRef<'p>, block: u32) -> Option<&'p [u8; BLCKSZ]> {
    // SAFETY: the slot belongs to the part. The borrow ends before `hold_page` writes: both are private to this file
    // and every caller copies the bytes out first.
    let slot = unsafe { part.read_page_slot(block)?.as_ref() };
    (ptr::eq(slot.part, part.as_ptr()) && slot.block == block).then_some(&slot.data)
}
fn hold_page(part: PartViewRef<'_>, block: u32, payload: &[u8; SIFT_PAGE_PAYLOAD]) {
    if let Some(mut slot) = part.read_page_slot(block) {
        // SAFETY: the slot belongs to the part and no borrow of it is alive.
        let slot = unsafe { slot.as_mut() };
        slot.part = part.as_ptr();
        slot.block = block;
        slot.data[..SIFT_PAGE_PAYLOAD].copy_from_slice(payload);
    }
}
/// Hands the payload of one page of the part to `copy`.
fn with_page<T>(
    rel: &HostRel,
    part: PartViewRef<'_>,
    block: u32,
    copy: impl FnOnce(&[u8]) -> T,
) -> Result<T, SiftError> {
    if let Some(page) = held_page(part, block) {
        return Ok(copy(&page[..SIFT_PAGE_PAYLOAD]));
    }
    let mut payload = [0u8; SIFT_PAGE_PAYLOAD];
    let mut r = PartitionTier {
        partition: payload.as_mut_ptr().cast(),
        oid: block,
        block: part.part_id(),
        value: part.part_gen(),
        ..PartitionTier::new(8, 0, rel.as_ptr())
    };
    // SAFETY: the relation is open and the request writes one payload.
    unsafe { r.partition_result()? };
    hold_page(part, block, &payload);
    Ok(copy(&payload))
}
pub fn sift_f2d_phase_visit(which: c_int) {
    unsafe { StoreLayout::run(7, which) };
}
/// Reads `dst.len()` bytes that lie in one page.
pub(crate) fn part_read_page(
    rel: &HostRel,
    part: PartViewRef<'_>,
    block: u32,
    in_page: usize,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    with_page(rel, part, block, |page| dst.copy_from_slice(&page[in_page..in_page + dst.len()]))
}
/// Reads the bytes `off..off + dst.len()` of the stream of the part, which cross at least one page boundary.
pub(crate) fn part_read_streamed(
    rel: &HostRel,
    part: PartViewRef<'_>,
    off: u64,
    mut dst: &mut [u8],
) -> Result<(), SiftError> {
    let mut page = off / SIFT_PAGE_PAYLOAD as u64;
    let mut in_page = (off % SIFT_PAGE_PAYLOAD as u64) as usize;
    if let Some(held) = held_page(part, part.page_block(page)) {
        let (head, rest) = dst.split_at_mut(dst.len().min(SIFT_PAGE_PAYLOAD - in_page));
        head.copy_from_slice(&held[in_page..in_page + head.len()]);
        (dst, page, in_page) = (rest, page + 1, 0);
        if dst.is_empty() {
            return Ok(());
        }
        if dst.len() <= SIFT_PAGE_PAYLOAD {
            return part_read_page(rel, part, part.page_block(page), 0, dst);
        }
    }
    let mut ios = [0u64; 64];
    let mut begin = PartitionTier {
        partition: crate::host::input_ptr(part.as_ptr()),
        data: ios.as_mut_ptr().cast(),
        value: page,
        size: page + (in_page + dst.len()).div_ceil(SIFT_PAGE_PAYLOAD) as u64,
        ..PartitionTier::new(9, 0, rel.as_ptr())
    };
    // SAFETY: the relation is open and `ios` holds the state of the stream until it ends below.
    unsafe { begin.partition_result()? };
    let read = (|| {
        let mut payload = [0u8; SIFT_PAGE_PAYLOAD];
        while !dst.is_empty() {
            let mut next = PartitionTier {
                data: ios.as_mut_ptr().cast(),
                source: payload.as_mut_ptr().cast(),
                ..PartitionTier::op(9, 1)
            };
            // SAFETY: the stream was started and the request writes one payload.
            unsafe { next.partition_result()? };
            if next.result_code == 0 {
                break;
            }
            let (head, rest) = {
                let left = core::mem::take(&mut dst);
                let n = left.len().min(SIFT_PAGE_PAYLOAD - in_page);
                left.split_at_mut(n)
            };
            head.copy_from_slice(&payload[in_page..in_page + head.len()]);
            if rest.is_empty() {
                hold_page(part, next.oid, &payload);
            }
            (dst, in_page) = (rest, 0);
        }
        Ok(())
    })();
    let mut end = PartitionTier { data: ios.as_mut_ptr().cast(), ..PartitionTier::op(9, 2) };
    // SAFETY: the stream was started. An error at its end does not replace the result of the read.
    let _ = unsafe { end.partition_result() };
    read
}
/// Copies the slices of one page into `dst`.
pub(crate) fn part_read_page_slices(
    rel: &HostRel,
    part: PartViewRef<'_>,
    block: u32,
    slices: &[CCopySlice],
    dst: &mut [u8],
) -> Result<(), SiftError> {
    with_page(rel, part, block, |page| {
        for s in slices {
            let (from, to, len) = (usize::from(s.page_off), s.dst_off as usize, usize::from(s.len));
            dst[to..to + len].copy_from_slice(&page[from..from + len]);
        }
    })
}
/// Reads the slices of many pages through one read stream.
pub(crate) fn part_read_slices(
    rel: &HostRel,
    part: PartViewRef<'_>,
    reqs: &[CBlockReq],
    slices: &[CCopySlice],
    dst: &mut [u8],
    mode: c_int,
) -> Result<(), SiftError> {
    debug_assert!(slices.iter().all(|s| s.dst_off as usize + usize::from(s.len) <= dst.len()));
    let mut r = PartitionTier {
        partition: crate::host::input_ptr(reqs.as_ptr()),
        oid: reqs.len() as u32,
        block: part.part_id(),
        value: part.part_gen(),
        data: crate::host::input_ptr(slices.as_ptr()),
        source: dst.as_mut_ptr().cast(),
        ..PartitionTier::new(10, mode, rel.as_ptr())
    };
    // SAFETY: the relation is open; `slice_ranges` made the requests and checked every slice against `dst`.
    unsafe { r.partition_result() }
}
pub fn sift_r3_wide_note_stream() {
    // SAFETY: the request only counts.
    unsafe { StoreLayout::run(8, 1) };
}
pub fn sift_r3_wide_note_disk(bytes: u64) {
    let mut r = StoreLayout { kind: 8, mode: 2, value: bytes, ..Default::default() };
    unsafe { r.inspect() };
}
pub fn sift_r3_wide_colz_require_try(alg: c_int) -> Result<(), SiftError> {
    let mut r = PartitionTier::op(12, alg);
    unsafe { r.partition_result() }
}

pub unsafe fn sift_r3_wide_read_block_try(
    rel: &HostRel,
    part: PartViewRef<'_>,
    stream_id: u32,
    bidx: u32,
    boff: u32,
    dst: &mut [u8],
    cache_put: bool,
    loader: unsafe extern "C" fn(*mut c_void, *mut c_char, u32) -> u32,
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let hblk = part.header_blk();
        let pgen = part.part_gen();
        let cacheable = rel.persistence() != b't' && hblk != INVALID_BLOCK_NUMBER && pgen != 0;
        let mut r = PartitionTier {
            result_code: i32::from(cache_put),
            oid: hblk,
            block: part.part_id(),
            part_id: stream_id,
            xid: bidx,
            flags: boff,
            length: dst.len() as u32,
            value: pgen,
            partition: dst.as_mut_ptr().cast(),
            data: crate::host::input_ptr(loader as *const ()),
            source: ctx.cast(),
            ..PartitionTier::new(11, i32::from(cacheable), rel.as_ptr())
        };
        r.partition_result()
    }
}
pub fn sift_r3_cf_cc_note(tag: u8, handled: bool) {
    let mut r = StoreLayout { kind: 8, result_code: i32::from(handled), oid: u32::from(tag), ..Default::default() };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_raise_disk_full_try(msg: *const c_char) -> Result<(), SiftError> {
    unsafe {
        let s = if msg.is_null() { "disk full".to_owned() } else { CStr::from_ptr(msg).to_string_lossy().into_owned() };
        Err(sql_err(b"53100", s, "", ""))
    }
}
pub fn sift_r3_retry_tries() -> c_int {
    sift_pg_base::c::limit_of(c"retry_tries", 64) as c_int
}
/* ---- Part write & Dyn JSONB hooks (f2_storage_pg_part_write.c) ---- */
pub unsafe fn sift_r3_pf_desc_set_exact_mask(d: *mut CPartDesc, exc_data: *const c_void, exc_len: u64, has_exc: bool) {
    let mut r = StoreLayout {
        result_code: i32::from(has_exc),
        host: crate::host::input_ptr(exc_data),
        value: exc_len,
        ..StoreLayout::new(8, 12, d)
    };
    unsafe { r.inspect() };
}
pub fn sift_r3_pf_temp_file_limit() -> c_int {
    xact::temp_file_limit()
}
pub fn sift_r3_pf_holdoff_count() -> u32 {
    xact::interrupt_holdoff_count()
}
pub unsafe fn sift_r3_pf_point_hit_try(name: *const c_char) -> Result<(), SiftError> {
    let mut r = PartitionTier::new(0, 0, name);
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_call_fill_try(
    fill: unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char),
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_char,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: arg.cast(),
        data: dst.cast(),
        value: off,
        size: len,
        ..PartitionTier::new(1, 0, fill as *const ())
    };
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_write_hdr_xlog_try(rel: &HostRel, hdr_blk: u32, page: *const c_char) -> Result<(), SiftError> {
    let mut r =
        StorageAccess { oid: hdr_blk, context: crate::host::input_ptr(page), ..StorageAccess::new(6, 1, rel.as_ptr()) };
    unsafe { r.access_result() }
}
pub unsafe fn sift_r3_pf_meta_minor_try(rel: *mut HostRel) -> Result<u16, SiftError> {
    sift_pg_base::guard::host_out(0u16, |out, err| unsafe { sift_rs_r3_meta_resolve_minor(rel, out, err) })
}
pub fn sift_r3_pf_part_write_cost_try(rel: &HostRel, pages: u64, ninline: u32) -> u64 {
    let listed = pages.saturating_sub(u64::from(ninline));
    let total = 1 + pages + listed.div_ceil(SIFT_EXTLIST_CAP as u64);
    unsafe { sift_maint_page_write_cost(rel.as_ptr(), total) }
}
pub unsafe fn sift_r3_pf_admission_accept_try(
    rel: &HostRel,
    adm: *const CPartAdmission,
    bytes: u64,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = PartitionTier {
            partition: crate::host::input_ptr(adm),
            value: bytes,
            ..PartitionTier::new(2, 0, rel.as_ptr())
        };
        r.read_result()?;
        *out = r.mode != 0;
        Ok(())
    }
}
pub fn sift_r3_pf_manifest_new_gen_try(rel: &HostRel) -> Result<u64, SiftError> {
    new_gen_inner(rel, 1)
}

pub unsafe fn sift_r3_pf_part_alloc_try(
    rel: &HostRel,
    bulk_tail: bool,
    npages: u64,
    chunk: u64,
    ext: *mut CExtent,
    next_out: *mut c_int,
    taken_out: *mut c_int,
    pre_ext_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut remaining = npages;
        let mut next: c_int = 0;
        while remaining > 0 && sift_part_preferred_of(rel) {
            let mut want = remaining;
            let got = sift_part_take_preferred(rel, &mut want, chunk, ext.add(next as usize));
            next += got;
            *taken_out = next;
            *next_out = next;
            remaining = want;
        }
        let mut elig = false;
        if remaining > 0 && next == 0 && bulk_tail {
            let mut er = PartitionTier::new(4, 0, rel.as_ptr());
            er.read_result()?;
            elig = er.mode != 0;
        }
        *pre_ext_out = elig;
        while remaining > 0 && *pre_ext_out {
            let want = remaining.min(chunk) as u32;
            let mut tr = PartitionTier {
                kind: 5,
                relation: rel.as_ptr().cast(),
                partition: ext.add(next as usize).cast(),
                oid: want,
                ..Default::default()
            };
            tr.read_result()?;
            let ok = tr.mode != 0;
            *pre_ext_out = ok;
            if ok {
                next += 1;
                *next_out = next;
                remaining -= u64::from(want);
            }
        }
        if remaining > 0 {
            let ext = sift_pg_base::guard::opt_slice_mut(ext, npages as usize + 1);
            alloc_stream(rel, remaining, chunk as u32, ext, &mut *next_out)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_pf_preagg_cell_counts_try(
    hdr_ver: u16,
    secs: *mut CSecInput,
    nsec: *mut c_int,
) -> Result<(), SiftError> {
    let mut r = PartitionTier { oid: u32::from(hdr_ver), partition: nsec.cast(), ..PartitionTier::new(3, 0, secs) };
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_fsm_alloc_meta_try(
    rel: &HostRel,
    guard: *mut sift_abi::HostBuildGuard,
) -> Result<u32, SiftError> {
    if !guard.is_null() {
        let mut out = 0u32;
        unsafe { sift_rs_uncommitted_guard_alloc_meta(guard.cast(), rel, &mut out)? };
        return Ok(out);
    }
    alloc_meta_page_top(rel)
}

/// Gives back the blocks of a part that no manifest names. What it cannot read or release is left to the sweep of
/// orphaned blocks.
pub unsafe fn sift_r3_pf_abandon_quiet(
    rel: &HostRel,
    part_gen: u64,
    part_id: u32,
    ext: &[CExtent],
    extlist: u32,
    nlisted: c_int,
    hdr_blk: u32,
    note_orphans: bool,
) {
    let listed = match extlist {
        INVALID_BLOCK_NUMBER => Ok(Vec::new()),
        head => {
            // SAFETY: the relation of the part is open.
            let pages = unsafe { f2_pages(rel) };
            read_extlist(&pages, head, part_gen, part_id, nlisted.max(0) as usize).map(|list| list.pages)
        }
    };
    let complete = listed.is_ok();
    if let Ok(pages) = listed {
        let header = (hdr_blk != INVALID_BLOCK_NUMBER).then_some(hdr_blk);
        let single = pages.into_iter().chain(header).map(|start| CExtent { start, nblocks: 1 });
        let back: Vec<CExtent> = ext.iter().copied().chain(single).collect();
        // SAFETY: the relation is open and the vector outlives the call.
        unsafe { sift_fsm_release_quiet(Some(rel), back.as_ptr(), back.len() as c_int, 0) };
    }
    if note_orphans || !complete {
        sift_fsm_note_orphans(&rel.locator());
    }
}

pub unsafe fn sift_r3_pf_bulk_open_try(
    rel: &HostRel,
    ext: *const CExtent,
    next: c_int,
    pre_ext: bool,
    bulk_tail: bool,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut r = PartitionTier {
        result_code: i32::from(pre_ext),
        count: i32::from(bulk_tail),
        partition: crate::host::input_ptr(ext),
        ..PartitionTier::new(6, next, rel.as_ptr())
    };
    unsafe { r.read_result()? };
    Ok((r.data.cast(), r.source))
}
pub unsafe fn sift_r3_pf_bulk_page_try(
    bw: *mut c_void,
    run: *mut c_void,
    blk: u32,
) -> Result<(bool, *mut c_char), SiftError> {
    let mut r = PartitionTier { oid: blk, partition: run.cast(), ..PartitionTier::new(7, 0, bw) };
    unsafe { r.read_result()? };
    Ok((r.mode != 0, r.data.cast()))
}
pub unsafe fn sift_r3_pf_bulk_run_write_try(run: *mut c_void, blk: u32, page: *mut c_char) -> Result<(), SiftError> {
    let mut r = PartitionTier { oid: blk, partition: page.cast(), ..PartitionTier::new(8, 0, run) };
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_bulk_n(bw: *const c_void) -> c_int {
    unsafe { StoreLayout::run_store(8, 5, bw).value as c_int }
}
pub unsafe fn sift_r3_pf_bulk_finish_try(bw: *mut c_void, run: *mut c_void) -> Result<(), SiftError> {
    let mut r = PartitionTier { partition: run.cast(), ..PartitionTier::new(9, 0, bw) };
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_bulk_abort(bw: *mut c_void, run: *mut c_void, holdoff: u32) {
    unsafe {
        if !bw.is_null() {
            let mut r = StoreLayout { oid: holdoff, ..StoreLayout::new(8, 3, bw) };
            r.inspect();
            sift_host_free(bw);
        }
        if !run.is_null() {
            StoreLayout::run_store(8, 4, run);
        }
    }
}
pub unsafe fn sift_r3_pf_page_expect_try(
    rel: &HostRel,
    page: *const c_char,
    blk: u32,
    ptype: u16,
    part_gen: u64,
    part_id: u32,
) -> Result<(), SiftError> {
    let mut r = PartitionTier { partition: crate::host::input_ptr(page), ..PartitionTier::new(10, 0, rel.as_ptr()) };
    r.oid = blk;
    r.block = u32::from(ptype);
    r.part_id = part_id;
    r.value = part_gen;
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_tier_host_open_try(
    rel: &HostRel,
    d: *const CPartDesc,
) -> Result<(*mut c_char, u32, *mut c_void, u32), SiftError> {
    unsafe {
        let mut r =
            PartitionTier { kind: 3, relation: rel.as_ptr().cast(), value: (*d).part_gen, ..Default::default() };
        r.tier_result()?;
        Ok((r.partition.cast(), r.oid, r.data.cast(), r.block))
    }
}
pub unsafe fn sift_r3_pf_write_moved_hdr_page_try(
    rel: &HostRel,
    blk: u32,
    page: *const c_char,
) -> Result<(), SiftError> {
    let mut r =
        StorageAccess { context: crate::host::input_ptr(page), oid: blk, ..StorageAccess::new(7, 1, rel.as_ptr()) };
    unsafe { r.access_result() }
}
pub unsafe fn sift_r3_pf_buffile_write_try(
    bf: &sift_abi::HostBufFile,
    src: *const u8,
    len: usize,
) -> Result<(c_int, i64), SiftError> {
    let mut r = PartitionTier {
        partition: crate::host::input_ptr(src),
        value: len as u64,
        ..PartitionTier::new(11, 0, bf.as_ptr())
    };
    unsafe { r.read_result()? };
    Ok((r.mode, r.position))
}
