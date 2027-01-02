//! Writes a new header of a stored scope summary over the old one, in one WAL record.
use super::storage;
use crate::f2::consts::{SEC_SCOPE_HDR, SIFT_PT_PARTHDR, SIFT_SEC_FLAG_NO_CRC};
use crate::scope::store::pg::phase_stats::sift_pg_seg_corrupt;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_crc32c_shift_zeros;
use crate::scope::store::types::CSiftPart;
use core::mem::{offset_of, size_of};
use core::ops::Range;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_f2_scope_store::store_pg_page_patch_records::PartHeaderData;
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, page_seal, page_sum_ok, page_used};
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_simd::agg::{crc32c, crc32c_update};

const SECTION: usize = size_of::<CSiftSecDirEntry>();
type PageImage = [u8; sift_abi::pg::BLCKSZ];

/// The bytes of a new header and where they go in the section of the old one.
pub(crate) struct NewHeader<'a> {
    pub(crate) header: &'a [u8],
    pub(crate) node: &'a [u8],
    pub(crate) node_at: u64,
    /// The room of the node. What the new one does not fill becomes zeros.
    pub(crate) node_room: u64,
}

/// A WAL record of changed pages. Drop gives up the changes and the buffers unless [`Self::finish`] wrote them.
struct PagePatch<'r> {
    /// The record of C, `SiftXlog`, whose size `vacuum.c` asserts.
    log: Box<[u64; 10]>,
    rel: &'r HostRel,
    pages: i64,
    holdoff: u32,
    finished: bool,
}
/// A page of a [`PagePatch`], as it is in the buffer and as the record will leave it.
struct PatchedPage<'p> {
    before: &'p PageImage,
    after: &'p mut PageImage,
}
impl<'r> PagePatch<'r> {
    fn start(rel: &'r HostRel) -> Result<Self, SiftError> {
        unsafe {
            // SAFETY: the counter is the backend's.
            let holdoff = { sift_pg_sys::pg::InterruptHoldoffCount };
            let mut patch = Self { log: Box::new([0; 10]), rel, pages: 0, holdoff, finished: false };
            let log = patch.log.as_mut_ptr().cast();
            // SAFETY: the relation is open, and the record has room.
            call_host(|err| storage::sift_f2s_pg_xlog_start(rel.as_ptr(), log, err))?;
            Ok(patch)
        }
    }
    /// Adds a page to the record, or finds it there.
    fn page(&mut self, block: u32) -> Result<PatchedPage<'_>, SiftError> {
        let log = self.log.as_mut_ptr().cast();
        let (mut before, mut after) = (core::ptr::null_mut(), core::ptr::null_mut());
        let mut registered = false;
        for page in 0..self.pages {
            let mut other = 0;
            // SAFETY: the record has this page.
            call_host(|err| unsafe {
                storage::sift_f2s_pg_buffer_get_block_number(
                    page,
                    log,
                    &raw mut after,
                    &raw mut before,
                    &raw mut other,
                    err,
                )
            })?;
            registered = other as u32 == block;
            if registered {
                break;
            }
        }
        if !registered {
            // SAFETY: the record has started, and it raises for more pages than it can hold.
            call_host(|err| unsafe {
                let (rel, block) = (self.rel.as_ptr(), u64::from(block));
                storage::sift_f2s_pg_xlog_register(log, rel, block, &raw mut after, &raw mut before, err)
            })?;
            self.pages += 1;
            // SAFETY: the name is a string.
            if unsafe { super::reads::sift_f2s_pg_test_dsm_fail(c"scope_flip".as_ptr()) } != 0 {
                // SAFETY: the function only raises.
                call_host(|err| unsafe { super::access::sift_f2s_pg_error_flip_page(err) })?;
            }
        }
        // SAFETY: the record keeps the buffer locked and owns the copy, until it is finished or dropped.
        Ok(unsafe { PatchedPage { before: &*before.cast(), after: &mut *after.cast() } })
    }
    fn finish(mut self) -> Result<(), SiftError> {
        let log = self.log.as_mut_ptr().cast();
        // SAFETY: the record has started.
        call_host(|err| unsafe { storage::sift_f2s_pg_xlog_done(log, err) })?;
        self.finished = true;
        Ok(())
    }
}
impl Drop for PagePatch<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let (log, holdoff) = (self.log.as_mut_ptr().cast(), u64::from(self.holdoff));
            // SAFETY: the record has started, or it is all zeros and holds nothing.
            let _ = call_host(|err| unsafe { storage::sift_f2s_pg_xlog_catch_release(log, holdoff, err) });
        }
    }
}

/// The stored part whose header is replaced.
pub(crate) struct PatchedPart<'a> {
    rel: &'a HostRel,
    part: &'a CSiftPart,
}
impl<'a> PatchedPart<'a> {
    /// # Safety
    /// The part is an open part of the relation.
    pub(crate) fn new(rel: &'a HostRel, part: &'a CSiftPart) -> Self {
        Self { rel, part }
    }
    fn damaged(&self, block: u32, what: &str) -> SiftError {
        let text = std::ffi::CString::new(format!("Block {block}: {what}")).unwrap_or_default();
        // SAFETY: the relation is open, and the text is a string.
        match unsafe { sift_pg_seg_corrupt(self.rel.as_ptr(), self.part.hdr().part_gen, text.as_ptr()) } {
            Err(error) => error,
            Ok(()) => SiftError::invariant("a damaged part was accepted"),
        }
    }
    fn page<'p>(&self, patch: &'p mut PagePatch<'_>, block: u32, kind: u64) -> Result<PatchedPage<'p>, SiftError> {
        let page = patch.page(block)?;
        let bytes = page.before.as_ptr().cast();
        // SAFETY: the part is open, and the page is only read.
        call_host(|err| unsafe {
            let part = core::ptr::from_ref(self.part).cast();
            storage::sift_f2s_pg_page_expect(self.rel.as_ptr(), bytes, part, u64::from(block), kind, err)
        })?;
        Ok(page)
    }
    /// Writes `data` and then `zeros` zeros at `offset` of the stream of the part. Returns the change of its checksum.
    fn write(&self, patch: &mut PagePatch<'_>, offset: u64, data: &[u8], zeros: usize) -> Result<u32, SiftError> {
        let total = data.len() + zeros;
        if total == 0 {
            return Ok(0);
        }
        let (payload, end) = (SIFT_PAGE_PAYLOAD as u64, offset + total as u64);
        let (mut old, mut new) = (!0u32, !0u32);
        for number in offset / payload..end.div_ceil(payload) {
            let page_at = number * payload;
            let at = offset.max(page_at);
            let (start, done) = ((at - page_at) as usize, (at - offset) as usize);
            let count = (end.min(page_at + payload) - at) as usize;
            let mut block = 0;
            // SAFETY: the part is open.
            call_host(|err| unsafe {
                let part = core::ptr::from_ref(self.part).cast();
                storage::sift_f2s_pg_part_page_block(part, number, &raw mut block, err)
            })?;
            let block = block as u32;
            let page = self.page(patch, block, sift_pg_base::abi::consts_shared::SIFT_PT_DATA as u64)?;
            let used = page_used(page.before);
            if start + count > used {
                let what = format!("in-place scope patch [{start}, {}) exceeds used {used}.", start + count);
                return Err(self.damaged(block, &what));
            }
            let bytes = SIFT_PAGE_DATA_OFFSET + start..SIFT_PAGE_DATA_OFFSET + start + count;
            old = crc32c_update(old, &page.before[bytes.clone()]);
            let rest = data.get(done..).unwrap_or_default();
            fill(&mut page.after[bytes.clone()], rest);
            new = crc32c_update(new, &page.after[bytes]);
        }
        Ok(old ^ new)
    }
    /// Replaces the scope header of the part by `new`. `section` is its place in the stream, or in the page of the
    /// part header when it is `inline`.
    pub(crate) fn replace_header(
        &self,
        section: &CSiftSecDirEntry,
        new: &NewHeader<'_>,
        inline: bool,
    ) -> Result<(), SiftError> {
        let mut patch = PagePatch::start(self.rel)?;
        let mut change = 0;
        let room = new.node_room as usize;
        if !inline {
            let header = self.write(&mut patch, section.off, new.header, 0)?;
            let node = self.write(&mut patch, section.off + new.node_at, new.node, room - new.node.len())?;
            change = sift_rs_f2b_crc32c_shift_zeros(header, section.len - new.header.len() as u64)
                ^ sift_rs_f2b_crc32c_shift_zeros(node, section.len - (new.node_at + new.node_room));
        }
        let block = self.part.header_blk;
        let page = self.page(&mut patch, block, SIFT_PT_PARTHDR)?;
        if !page_sum_ok(page.before) {
            return Err(self.damaged(block, "part header checksum mismatch."));
        }
        let data = &mut page.after[SIFT_PAGE_DATA_OFFSET..];
        let Some(entry) = scope_section(data) else {
            return Err(self.damaged(block, "missing scope section directory entry."));
        };
        let checked = u16_at(data, entry + offset_of!(CSiftSecDirEntry, flags)) & SIFT_SEC_FLAG_NO_CRC == 0;
        let sum = entry + offset_of!(CSiftSecDirEntry, crc32c)..entry + offset_of!(CSiftSecDirEntry, crc32c) + 4;
        if inline {
            let start = u64_at(data, entry + offset_of!(CSiftSecDirEntry, off)) as usize;
            let length = u64_at(data, entry + offset_of!(CSiftSecDirEntry, len)) as usize;
            let node = new.node_at as usize..new.node_at as usize + room;
            let stored = start.checked_add(length).and_then(|end| data.get_mut(start..end));
            let Some(stored) = stored.filter(|stored| node.end.max(new.header.len()) <= stored.len()) else {
                return Err(self.damaged(block, "the scope section leaves its page."));
            };
            stored[..new.header.len()].copy_from_slice(new.header);
            fill(&mut stored[node], new.node);
            if checked {
                let crc = crc32c(stored);
                data[sum].copy_from_slice(&crc.to_ne_bytes());
            }
        } else if checked {
            let crc = u32_at(data, sum.start) ^ change;
            data[sum].copy_from_slice(&crc.to_ne_bytes());
        }
        page_seal(page.after);
        patch.finish()
    }
}
/// Copies the start of `from` to `to`, and zeros what `from` does not fill.
fn fill(to: &mut [u8], from: &[u8]) {
    let (copied, zeros) = to.split_at_mut(from.len().min(to.len()));
    copied.copy_from_slice(&from[..copied.len()]);
    zeros.fill(0);
}
/// The place of the directory entry of the scope header in the data of a part header page.
fn scope_section(data: &[u8]) -> Option<usize> {
    let count = usize::from(u16_at(data, offset_of!(PartHeaderData, nsec)));
    let start = u32_at(data, offset_of!(PartHeaderData, secdir_off)) as usize;
    let directory: Range<usize> = start..start.checked_add(count * SECTION)?;
    let entries = data.get(directory)?.chunks_exact(SECTION);
    entries.enumerate().find(|(_, entry)| u16_at(entry, 0) == SEC_SCOPE_HDR).map(|(i, _)| start + i * SECTION)
}
fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([data[at], data[at + 1]])
}
fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}
fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from(u32_at(data, at)) | u64::from(u32_at(data, at + 4)) << 32
}
