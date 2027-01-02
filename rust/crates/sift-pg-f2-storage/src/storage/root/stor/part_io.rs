use crate::c::sift_host_free;
use crate::f2::manifest::fsm::release_guard::sift_fsm_release_quiet;
use crate::f2::manifest::fsm::rt::alloc_stream;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::rt_parts::new_gen_inner;
use crate::f2::manifest::rt::io_meta::f2_pages;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::consts::SIFT_EXTLIST_CAP;
use crate::f2::storage::granule::part::write_abi::{CPartAdmission, CSecInput};
use crate::f2::storage::part::base::{CBlockReq, CCopySlice};
use crate::f2::storage::part::preferred::{sift_part_preferred_of, sift_part_take_preferred};
use crate::f2::storage::root::stor::{PartitionTier, StorageAccess, StoreLayout};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::handles::SiftTierRemote;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_f2_part::read_extlist;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{RelFields as _, xact};
/// The page `block` if the part still holds it from the last read.
fn held_page<'p>(part: PartViewRef<'p>, block: u32) -> Option<&'p [u8; BLCKSZ]> {
    // SAFETY: the slot belongs to the part. The borrow ends before `hold_page` writes: both are private to this file
    // and every caller copies the bytes out first.
    let slot = unsafe { part.read_page_slot(block)?.as_ref() };
    (ptr::eq(slot.part, part.open().raw().as_ptr()) && slot.block == block).then_some(&slot.data)
}
fn hold_page(part: PartViewRef<'_>, block: u32, payload: &[u8; SIFT_PAGE_PAYLOAD]) {
    if let Some(mut slot) = part.read_page_slot(block) {
        // SAFETY: the slot belongs to the part and no borrow of it is alive.
        let slot = unsafe { slot.as_mut() };
        slot.part = part.open().raw().as_ptr();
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
        kind: 8,
        mode: 0,
        relation: rel.as_ptr().cast(),
        ..Default::default()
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
    let mut ios: crate::manifest::rt::io_meta::CSiftExtentReadStream = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut begin = PartitionTier {
        partition: part.open().raw().as_ptr().cast(),
        data: (&raw mut ios).cast(),
        value: page,
        size: page + (in_page + dst.len()).div_ceil(SIFT_PAGE_PAYLOAD) as u64,
        kind: 9,
        mode: 0,
        relation: rel.as_ptr().cast(),
        ..Default::default()
    };
    // SAFETY: the relation is open and `ios` holds the state of the stream until it ends below.
    unsafe { begin.partition_result()? };
    let read = (|| {
        let mut payload = [0u8; SIFT_PAGE_PAYLOAD];
        while !dst.is_empty() {
            let mut next = PartitionTier {
                data: (&raw mut ios).cast(),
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
    let mut end = PartitionTier { data: (&raw mut ios).cast(), ..PartitionTier::op(9, 2) };
    // SAFETY: the stream was started. An error at its end does not replace the result of the read.
    let end_r = unsafe { end.partition_result() };
    read.and(end_r)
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
        partition: reqs.as_ptr().cast_mut().cast(),
        oid: reqs.len() as u32,
        block: part.part_id(),
        value: part.part_gen(),
        data: slices.as_ptr().cast_mut().cast(),
        source: dst.as_mut_ptr().cast(),
        kind: 10,
        mode: mode,
        relation: rel.as_ptr().cast(),
        ..Default::default()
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

pub(crate) unsafe fn sift_r3_wide_read_block_try(
    rel: &HostRel,
    part: PartViewRef<'_>,
    stream_id: u32,
    bidx: u32,
    boff: u32,
    dst: &mut [u8],
    cache_put: bool,
    ctx: &mut crate::storage::part::base::wide::WideBlockLoadCtx<'_>,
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
            data: (crate::storage::part::base::wide::wide_block_loader_cb as *const ()).cast_mut().cast(),
            source: ptr::from_mut(ctx).cast(),
            kind: 11,
            mode: i32::from(cacheable),
            relation: rel.as_ptr().cast(),
            ..Default::default()
        };
        r.partition_result()
    }
}
pub fn sift_r3_cf_cc_note(tag: u8, handled: bool) {
    let mut r = StoreLayout { kind: 8, result_code: i32::from(handled), oid: u32::from(tag), ..Default::default() };
    unsafe { r.inspect() };
}
pub fn sift_r3_retry_tries() -> c_int {
    sift_pg_base::c::limit_of(c"retry_tries", 64) as c_int
}
/* ---- Part write & Dyn JSONB hooks (f2_storage_pg_part_write.c) ---- */
pub unsafe fn sift_r3_pf_desc_set_exact_mask(d: &mut CPartDesc, exceptions: Option<&[u8]>, has_exc: bool) {
    let mut r = StoreLayout {
        result_code: i32::from(has_exc),
        host: exceptions.map_or(ptr::null_mut(), |bytes| bytes.as_ptr().cast_mut().cast()),
        value: exceptions.map_or(0, |bytes| bytes.len() as u64),
        kind: 8,
        mode: 12,
        store: core::ptr::from_mut(d).cast(),
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub fn sift_r3_pf_temp_file_limit() -> c_int {
    xact::temp_file_limit()
}
pub unsafe fn sift_r3_pf_call_fill_try(section: &CSecInput, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    let fill = section.fill.ok_or_else(|| SiftError::invariant("missing section fill callback"))?;
    let mut r = PartitionTier {
        partition: section.fill_arg.cast(),
        data: dst.as_mut_ptr().cast(),
        value: off,
        size: dst.len() as u64,
        kind: 1,
        mode: 0,
        relation: fill as *mut _,
        ..Default::default()
    };
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_write_hdr_xlog_try(rel: &HostRel, hdr_blk: u32, page: &[u8; BLCKSZ]) -> Result<(), SiftError> {
    let mut r = StorageAccess {
        oid: hdr_blk,
        context: page.as_ptr().cast_mut().cast(),
        kind: 6,
        mode: 1,
        relation: rel.as_ptr().cast(),
        ..Default::default()
    };
    unsafe { r.access_result() }
}
pub unsafe fn sift_r3_pf_meta_minor_try(rel: &HostRel) -> Result<u16, SiftError> {
    sift_pg_base::guard::host_out(0u16, |out, err| unsafe {
        (crate::host::bindings().crt.sift_rs_r3_meta_resolve_minor)(rel.as_ptr(), out, err)
    })
}
pub fn sift_r3_pf_part_write_cost_try(rel: &HostRel, pages: u64, ninline: u32) -> u64 {
    let listed = pages.saturating_sub(u64::from(ninline));
    let total = 1 + pages + listed.div_ceil(SIFT_EXTLIST_CAP as u64);
    unsafe { (crate::host::bindings().maint.sift_maint_page_write_cost)(rel.as_ptr(), total) }
}
pub unsafe fn sift_r3_pf_admission_accept_try(
    rel: &HostRel,
    adm: &CPartAdmission,
    bytes: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut r = PartitionTier {
            partition: core::ptr::from_ref(adm).cast_mut().cast(),
            value: bytes,
            kind: 2,
            mode: 0,
            relation: rel.as_ptr().cast(),
            ..Default::default()
        };
        r.read_result()?;
        Ok(r.mode != 0)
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
    ext: &mut [CExtent],
    next_out: &mut c_int,
    taken_out: &mut c_int,
    pre_ext_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut remaining = npages;
        let mut next: c_int = 0;
        while remaining > 0 && sift_part_preferred_of(rel) {
            let mut want = remaining;
            let got = sift_part_take_preferred(rel, &mut want, chunk);
            ext[next as usize..][..got.len()].copy_from_slice(&got);
            next += got.len() as c_int;
            *taken_out = next;
            *next_out = next;
            remaining = want;
        }
        let mut elig = false;
        if remaining > 0 && next == 0 && bulk_tail {
            let mut er = PartitionTier { kind: 4, mode: 0, relation: rel.as_ptr().cast(), ..Default::default() };
            er.read_result()?;
            elig = er.mode != 0;
        }
        *pre_ext_out = elig;
        while remaining > 0 && *pre_ext_out {
            let want = remaining.min(chunk) as u32;
            let mut tr = PartitionTier {
                kind: 5,
                relation: rel.as_ptr().cast(),
                partition: ext[next as usize..].as_mut_ptr().cast(),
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
            alloc_stream(rel, remaining, chunk as u32, ext, next_out)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_pf_preagg_cell_counts_try(
    hdr_ver: u16,
    secs: &mut [CSecInput],
    nsec: &mut c_int,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        oid: u32::from(hdr_ver),
        partition: ptr::from_mut(nsec).cast(),
        kind: 3,
        mode: 0,
        relation: secs.as_mut_ptr().cast(),
        ..Default::default()
    };
    unsafe { r.read_result() }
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
            let pages = f2_pages(rel);
            read_extlist(&pages, head, part_gen, part_id, nlisted.max(0) as usize).map(|list| list.pages)
        }
    };
    let complete = listed.is_ok();
    if let Ok(pages) = listed {
        let header = (hdr_blk != INVALID_BLOCK_NUMBER).then_some(hdr_blk);
        let single = pages.into_iter().chain(header).map(|start| CExtent { start, nblocks: 1 });
        let back: Vec<CExtent> = ext.iter().copied().chain(single).collect();
        sift_fsm_release_quiet(Some(rel), &back, 0);
    }
    if note_orphans || !complete {
        sift_fsm_note_orphans(&rel.locator());
    }
}

use crate::manifest::rt::bulk::{CSiftBulkRun, CSiftPartBulkWriter};

pub(crate) struct PartWriter {
    buffered: *mut CSiftPartBulkWriter,
    fresh: *mut CSiftBulkRun,
}

impl PartWriter {
    pub(crate) unsafe fn write(
        rel: &HostRel,
        extents: &[CExtent],
        pre_extended: bool,
        bulk_tail: bool,
        point: &CStr,
        emit: impl FnOnce(&mut Self) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let holdoff = xact::interrupt_holdoff_count();
        let mut open = PartitionTier {
            result_code: i32::from(pre_extended),
            count: i32::from(bulk_tail),
            partition: extents.as_ptr().cast_mut().cast(),
            kind: 6,
            mode: extents.len() as i32,
            relation: rel.as_ptr().cast(),
            ..Default::default()
        };
        unsafe {
            open.read_result()?;
            let mut writer = Self { buffered: open.data.cast(), fresh: open.source.cast() };
            let restore = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
            let result = emit(&mut writer).and_then(|()| writer.finish(point));
            drop(restore);
            if result.is_err() {
                let mut abort =
                    StoreLayout { oid: holdoff, kind: 8, mode: 3, store: writer.buffered.cast(), ..Default::default() };
                abort.inspect();
            }
            sift_host_free(writer.buffered);
            if result.is_err() && !writer.fresh.is_null() {
                StoreLayout { kind: 8, mode: 4, store: writer.fresh.cast(), ..Default::default() }.run_store();
            }
            result
        }
    }

    pub(crate) fn page(
        &mut self,
        block: u32,
        fill: impl FnOnce(&mut [u8; BLCKSZ]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let mut page = PartitionTier {
            oid: block,
            partition: self.fresh.cast(),
            kind: 7,
            mode: 0,
            relation: self.buffered.cast(),
            ..Default::default()
        };
        unsafe {
            page.read_result()?;
            // Both writers return an exclusive, zeroed block until the next write.
            fill(&mut *page.data.cast())?;
            if page.mode != 0 {
                let mut submit = PartitionTier {
                    oid: block,
                    partition: page.data.cast(),
                    kind: 8,
                    mode: 0,
                    relation: self.fresh.cast(),
                    ..Default::default()
                };
                submit.read_result()?;
            }
            Ok(())
        }
    }

    unsafe fn finish(&mut self, point: &CStr) -> Result<(), SiftError> {
        unsafe {
            if (StoreLayout { kind: 8, mode: 5, store: self.buffered.cast(), ..Default::default() }).run_store().value
                > 0
            {
                PartitionTier { kind: 0, mode: 0, relation: point.as_ptr().cast_mut().cast(), ..Default::default() }
                    .read_result()?;
            }
            let mut end = PartitionTier {
                partition: self.fresh.cast(),
                kind: 9,
                mode: 0,
                relation: self.buffered.cast(),
                ..Default::default()
            };
            end.read_result()
        }
    }
}

pub unsafe fn sift_r3_pf_page_expect_try(
    rel: &HostRel,
    page: &[u8; BLCKSZ],
    blk: u32,
    ptype: u16,
    part_gen: u64,
    part_id: u32,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: page.as_ptr().cast_mut().cast(),
        kind: 10,
        mode: 0,
        relation: rel.as_ptr().cast(),
        ..Default::default()
    };
    r.oid = blk;
    r.block = u32::from(ptype);
    r.part_id = part_id;
    r.value = part_gen;
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pf_tier_host_open_try(
    rel: &HostRel,
    part_gen: u64,
) -> Result<(&[u8], Option<PgRef<'_, SiftTierRemote>>, u32), SiftError> {
    unsafe {
        let mut r = PartitionTier { kind: 3, relation: rel.as_ptr().cast(), value: part_gen, ..Default::default() };
        r.tier_result()?;
        Ok((
            sift_pg_base::guard::opt_slice(r.partition.cast(), r.oid as usize),
            PgRef::from_raw(r.data.cast()),
            r.block,
        ))
    }
}
pub unsafe fn sift_r3_pf_write_moved_hdr_page_try(
    rel: &HostRel,
    blk: u32,
    page: &[u8; BLCKSZ],
) -> Result<(), SiftError> {
    let mut r = StorageAccess {
        context: page.as_ptr().cast_mut().cast(),
        oid: blk,
        kind: 7,
        mode: 1,
        relation: rel.as_ptr().cast(),
        ..Default::default()
    };
    unsafe { r.access_result() }
}
