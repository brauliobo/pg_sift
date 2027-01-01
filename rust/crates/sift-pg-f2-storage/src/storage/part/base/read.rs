//! Reads of the bytes and the sections of an open part.
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::abi::plain::{Plain, records_as_bytes_mut};
use crate::f2::storage::abi::{PartSection, PartViewRef};
use crate::f2::storage::common::{corrupt_err, scope_free};
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::part::base::wide::{wide_read_bytes, wide_read_ranges};
use crate::f2::storage::part::base::{
    CBlockReq, CCopySlice, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC, SecDecoded,
};
use crate::f2::storage::part::sec_comp::{self, CSecBlockDir};
use crate::f2::storage::root::stor::part_io::{
    part_read_page, part_read_page_slices, part_read_slices, part_read_streamed,
};
use crate::f2::storage::tier::build_anchor::{sift_rs_tier_host_read, sift_rs_tier_host_read_ranges};
use core::ffi::c_int;
use core::ptr;
use sift_abi::bytes::range_within;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_part::sec_comp::SIFT_SEC_DECOMP_MAX;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, write_slice};

const PAYLOAD: u64 = SIFT_PAGE_PAYLOAD as u64;

/// Memory that PostgreSQL allocated in `cx`, or in the current context, for `len` bytes.
pub(crate) fn alloc_bytes(cx: Option<&HostMemCtx>, len: usize) -> Result<*mut [u8], SiftError> {
    // SAFETY: both contexts are live.
    let at = unsafe {
        let cx = cx.map_or_else(|| sift_r3_mcxt_current(), HostMemCtx::as_ptr);
        sift_f2d_alloc_huge(cx, len.max(1), false)?
    };
    Ok(ptr::slice_from_raw_parts_mut(at.cast(), len))
}

/// A copy of `records` that lives in `cx`.
pub(crate) fn keep_records<'a, T: Plain>(cx: &'a HostMemCtx, records: &[T]) -> Result<&'a [T], SiftError> {
    let kept = alloc_bytes(Some(cx), size_of_val(records))?.cast::<T>();
    // SAFETY: the context just gave this memory, aligned for every plain record, and keeps it for `'a`.
    unsafe {
        write_slice(kept, records);
        Ok(opt_slice(kept, records.len()))
    }
}

impl<'a> PartViewRef<'a> {
    fn is_inline(&self) -> bool {
        (self.hdr().flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
    }

    fn check_range(&self, off: u64, len: u64) -> Result<(), SiftError> {
        let limit = if self.is_inline() { self.inline_payload().len() as u64 } else { self.hdr().stream_bytes };
        if !range_within(off, len, limit) {
            return Err(corrupt_err(format!(
                "A read of {len} bytes at {off} is past the {limit} bytes of the stream."
            )));
        }
        Ok(())
    }

    /// The block that holds the page `page` of the stream; 0 when the part lists no extents.
    pub fn page_block(&self, page: u64) -> u32 {
        let starts = self.pagestart();
        let at = starts.partition_point(|&s| s <= page).saturating_sub(1);
        match (self.extents().get(at), starts.get(at)) {
            (Some(ext), Some(start)) => ext.start + (page - start) as u32,
            _ => 0,
        }
    }

    /// Reads bytes as they lie on the pages of the part.
    pub fn read_phys(&self, rel: &HostRel, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        let page = off / PAYLOAD;
        if page == (off + dst.len() as u64 - 1) / PAYLOAD {
            return part_read_page(rel, *self, self.page_block(page), (off % PAYLOAD) as usize, dst);
        }
        part_read_streamed(rel, *self, off, dst)
    }

    /// Reads bytes of the stream of the part, wherever the part keeps them.
    pub fn read_bytes(&self, rel: &HostRel, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.check_range(off, dst.len() as u64)?;
        if dst.is_empty() {
            return Ok(());
        }
        if let Some(remote) = self.remote() {
            // SAFETY: `remote` belongs to the part and `dst` takes the bytes.
            return unsafe { sift_rs_tier_host_read(rel, remote.as_ptr(), off, dst.len() as u64, dst.as_mut_ptr()) };
        }
        if self.wide().is_some() {
            return wide_read_bytes(rel, *self, off, dst);
        }
        if self.is_inline() {
            dst.copy_from_slice(&self.inline_payload()[off as usize..off as usize + dst.len()]);
            return Ok(());
        }
        self.read_phys(rel, off, dst)
    }

    /// Reads many ranges of the stream, each to its own place in `dst`.
    pub fn read_ranges(
        &self,
        rel: &HostRel,
        ranges: &[CByteRange],
        dst: &mut [u8],
        mode: c_int,
    ) -> Result<(), SiftError> {
        for r in ranges {
            self.check_range(r.off, u64::from(r.len))?;
            assert!(r.dst_off as usize + r.len as usize <= dst.len(), "a range ends past its buffer");
        }
        if self.wide().is_some() {
            return wide_read_ranges(rel, *self, ranges, dst, mode);
        }
        if let Some(remote) = self.remote() {
            // SAFETY: `remote` belongs to the part and every range lies in `dst`.
            return unsafe {
                sift_rs_tier_host_read_ranges(
                    rel,
                    remote.as_ptr(),
                    ranges.as_ptr().cast(),
                    ranges.len() as c_int,
                    dst.as_mut_ptr().cast(),
                )
            };
        }
        if self.is_inline() {
            for r in ranges {
                self.read_bytes(rel, r.off, &mut dst[r.dst_off as usize..][..r.len as usize])?;
            }
            return Ok(());
        }
        let mut sorted = ranges.to_vec();
        sift_host::sort::sort_unstable_by_key(&mut sorted[..], |r| r.off);
        let (reqs, slices) = self.slice_ranges(&sorted);
        match &reqs[..] {
            [] => Ok(()),
            [page] => part_read_page_slices(rel, *self, page.blkno, &slices, dst),
            _ => part_read_slices(rel, *self, &reqs, &slices, dst, mode),
        }
    }

    /// The pages that ranges in the order of their offsets need, and what to copy from each.
    pub fn slice_ranges(&self, sorted: &[CByteRange]) -> (Vec<CBlockReq>, Vec<CCopySlice>) {
        let pages = |r: &CByteRange| ((r.off % PAYLOAD) + u64::from(r.len)).div_ceil(PAYLOAD) as usize;
        let most = sorted.iter().filter(|r| r.len > 0).map(pages).sum();
        let (mut reqs, mut slices) = (Vec::<CBlockReq>::with_capacity(most), Vec::with_capacity(most));
        for r in sorted.iter().filter(|r| r.len > 0) {
            let end = r.off + u64::from(r.len);
            for page in r.off / PAYLOAD..end.div_ceil(PAYLOAD) {
                let (from, to) = (r.off.max(page * PAYLOAD), end.min((page + 1) * PAYLOAD));
                if reqs.last().is_none_or(|q| q.logical_page != page as u32) {
                    reqs.push(CBlockReq {
                        tag: 0,
                        blkno: self.page_block(page),
                        logical_page: page as u32,
                        slice_first: slices.len() as u32,
                        slice_count: 0,
                    });
                }
                if let Some(req) = reqs.last_mut() {
                    req.slice_count += 1;
                }
                slices.push(CCopySlice {
                    page_off: (from % PAYLOAD) as u16,
                    len: (to - from) as u16,
                    dst_off: r.dst_off + (from - r.off) as u32,
                });
            }
        }
        (reqs, slices)
    }

    /// Every block that only this part uses: header, extent list and stream.
    pub fn blocks(&self) -> Vec<CExtent> {
        if self.is_packed() || self.remote().is_some() {
            return Vec::new();
        }
        let single = |start: u32| CExtent { start, nblocks: 1 };
        let own = [self.header_blk()].into_iter().chain(self.extlist_pages().iter().copied()).map(single);
        own.chain(self.extents().iter().copied()).collect()
    }
}

impl<'a> PartSection<'a> {
    fn has_flag(&self, flag: u16) -> bool {
        (self.entry().flags & flag) != 0
    }

    fn check(&self, off: u64, len: u64, size: u64) -> Result<(), SiftError> {
        sec_comp::check_sec_bounds(self.entry().tag, off, len, size)
    }

    /// The bytes of a section that lies in the header page.
    pub(crate) fn inline_stored(&self) -> Result<Option<&'a [u8]>, SiftError> {
        if !self.has_flag(SIFT_SEC_FLAG_INLINE) {
            return Ok(None);
        }
        let (s, payload) = (self.entry(), self.part().inline_payload());
        self.check(s.off, s.len, payload.len() as u64)?;
        Ok(Some(&payload[s.off as usize..(s.off + s.len) as usize]))
    }

    /// Reads bytes of the section as they are stored, compressed or not.
    pub(crate) fn read_stored(&self, rel: &HostRel, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.check(off, dst.len() as u64, self.entry().len)?;
        if let Some(stored) = self.inline_stored()? {
            dst.copy_from_slice(&stored[off as usize..off as usize + dst.len()]);
            return Ok(());
        }
        self.part().read_bytes(rel, self.entry().off + off, dst)
    }

    pub(crate) fn check_crc(&self, stored: &[u8]) -> Result<(), SiftError> {
        let s = self.entry();
        if !self.has_flag(SIFT_SEC_FLAG_NO_CRC) && s.crc32c != sift_simd::agg::crc32c(stored) {
            return Err(corrupt_err(format!("Section 0x{:04x} of the part does not match its checksum.", s.tag)));
        }
        Ok(())
    }

    /// The whole section as it is stored, in the current memory context.
    fn load_stored(&self, rel: &HostRel) -> Result<*mut [u8], SiftError> {
        let out = alloc_bytes(None, self.entry().len as usize)?;
        // SAFETY: the memory was just allocated and nothing else names it.
        let bytes = unsafe { &mut *out };
        self.read_stored(rel, 0, bytes)?;
        self.check_crc(bytes)?;
        Ok(out)
    }

    /// Runs `decode` on the stored bytes of a compressed section.
    fn with_stored<T>(
        &self,
        rel: &HostRel,
        decode: impl FnOnce(&[u8]) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let s = self.entry();
        if s.len >= SIFT_SEC_DECOMP_MAX {
            return Err(corrupt_err(format!("Compressed section 0x{:04x} exceeds its size limit.", s.tag)));
        }
        let stored = self.load_stored(rel)?;
        // SAFETY: `load_stored` returned this memory; it is freed once, after its last use.
        let out = decode(unsafe { &*stored });
        unsafe { scope_free(stored.cast::<u8>()) };
        out
    }

    pub(crate) fn blocked_dir(&self, rel: &HostRel) -> Result<&'a CSecBlockDir, SiftError> {
        let slot = &self.part().decoded_or_alloc()?[self.at()];
        if slot.blk_dir.get().is_null() {
            slot.blk_dir.set(sec_comp::blocked_dir_open(rel, *self, self.part().context())?);
        }
        // SAFETY: the directory lives in the context of the part and only its cells change.
        Ok(unsafe { &*slot.blk_dir.get() })
    }

    /// The block directory if an earlier read opened it.
    pub(crate) fn open_blocked_dir(&self) -> Option<&'a CSecBlockDir> {
        let slot = &self.part().decoded()?[self.at()];
        // SAFETY: as in `blocked_dir`.
        unsafe { slot.blk_dir.get().as_ref() }
    }

    /// The decoded bytes of the section if the part already keeps them.
    pub(crate) fn kept(&self) -> Option<&'a [u8]> {
        self.part().decoded().and_then(|slots| slots[self.at()].bytes())
    }

    fn decoded(&self, rel: &HostRel) -> Result<&'a [u8], SiftError> {
        if let Some(bytes) = self.kept() {
            return Ok(bytes);
        }
        let slots = self.part().decoded_or_alloc()?;
        let cx = self.part().context();
        let data = if self.has_flag(SIFT_SEC_FLAG_BLOCKED) {
            sec_comp::blocked_decompress_all(rel, *self, self.blocked_dir(rel)?, cx)?
        } else {
            self.with_stored(rel, |stored| sec_comp::decompress_section(self.entry(), stored, cx))?
        };
        // SAFETY: both decoders allocated `data` in `cx` and filled it.
        unsafe { slots[self.at()].keep(data) };
        Ok(self.kept().unwrap_or_default())
    }

    /// The length of the section after decompression.
    pub fn size(&self, rel: &HostRel) -> Result<u64, SiftError> {
        if self.has_flag(SIFT_SEC_FLAG_BLOCKED) {
            Ok(self.blocked_dir(rel)?.raw_len())
        } else if self.has_flag(SIFT_SEC_FLAG_COMPRESSED) {
            Ok(self.decoded(rel)?.len() as u64)
        } else {
            Ok(self.entry().len)
        }
    }

    /// Reads the bytes `off..off + dst.len()` of the section after decompression.
    pub fn read_at(&self, rel: &HostRel, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let len = dst.len() as u64;
        if self.has_flag(SIFT_SEC_FLAG_BLOCKED) && self.kept().is_none() {
            return sec_comp::blocked_read_slice(rel, *self, self.blocked_dir(rel)?, off, dst);
        }
        if !self.has_flag(SIFT_SEC_FLAG_BLOCKED | SIFT_SEC_FLAG_COMPRESSED) {
            return self.read_stored(rel, off, dst);
        }
        let bytes = self.decoded(rel)?;
        self.check(off, len, bytes.len() as u64)?;
        dst.copy_from_slice(&bytes[off as usize..(off + len) as usize]);
        Ok(())
    }

    /// Reads `n` records that start at `off` of the section after decompression.
    pub(crate) fn read_records<T: Plain>(&self, rel: &HostRel, off: u64, n: usize) -> Result<Vec<T>, SiftError> {
        let mut records = vec![T::default(); n];
        self.read_at(rel, off, records_as_bytes_mut(&mut records))?;
        Ok(records)
    }

    /// Reads the first bytes of the section; a compressed one is decompressed only as far as needed.
    pub fn read_prefix(&self, rel: &HostRel, dst: &mut [u8]) -> Result<(), SiftError> {
        if self.has_flag(SIFT_SEC_FLAG_COMPRESSED) && !self.has_flag(SIFT_SEC_FLAG_BLOCKED) && self.kept().is_none() {
            return self.with_stored(rel, |stored| sec_comp::decompress_prefix(self.entry(), stored, dst));
        }
        self.read_at(rel, 0, dst)
    }

    /// The whole section after decompression: in the part when it is compressed, else in the current memory context.
    pub fn view(&self, rel: &HostRel) -> Result<*const [u8], SiftError> {
        if self.has_flag(SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED) {
            return Ok(self.decoded(rel)?);
        }
        Ok(self.load_stored(rel)?)
    }

    /// The whole section after decompression, in the current memory context.
    pub fn read(&self, rel: &HostRel) -> Result<*mut [u8], SiftError> {
        if !self.has_flag(SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED) {
            return self.load_stored(rel);
        }
        let bytes = self.decoded(rel)?;
        let out = alloc_bytes(None, bytes.len())?;
        // SAFETY: the memory was just allocated and nothing else names it.
        unsafe { &mut *out }.copy_from_slice(bytes);
        Ok(out)
    }

    /// The bytes `off..off + len` of the section after decompression, allocated in `cx`.
    pub fn read_kept(
        &self,
        rel: &HostRel,
        off: u64,
        len: usize,
        cx: Option<&HostMemCtx>,
    ) -> Result<*mut [u8], SiftError> {
        let kept = alloc_bytes(cx, len)?;
        // SAFETY: the memory was just allocated and nothing else names it; it is freed only when it is not returned.
        let read = self.read_at(rel, off, unsafe { &mut *kept });
        if let Err(e) = read {
            unsafe { scope_free(kept.cast::<u8>()) };
            return Err(e);
        }
        Ok(kept)
    }
}

impl SecDecoded {
    fn bytes<'a>(&'a self) -> Option<&'a [u8]> {
        let data = self.data.get();
        // SAFETY: see `keep`.
        (!data.is_null()).then(|| unsafe { opt_slice(data, self.len.get()) })
    }

    /// # Safety
    /// `data` is initialized memory of the part's context that nothing writes or frees while the part is open.
    unsafe fn keep(&self, data: *mut [u8]) {
        self.len.set(data.len());
        self.data.set(data.cast());
    }
}
