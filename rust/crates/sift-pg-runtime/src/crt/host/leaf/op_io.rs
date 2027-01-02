use crate::common;
use crate::crt::host::cb_sql::sr_stream_cb;
use crate::crt::host::io_stream;
use crate::crt::host::pg;
#[cfg(feature = "testing")]
use crate::crt::host::pg_err;
use crate::crt::host::pg_syms::{
    CSiftExtent, CSiftWriteTarget, INVALID_BUFFER, read_stream_end, sift_maint_ring, sift_page_init_data,
    sift_page_set_used,
};
use crate::crt::progress_ops;
use crate::crt::reader::CSrRange;
use crate::crt::reader::CStreamReader;
use crate::f1::store::{dirchain_memo, store};
use crate::maint::pace_crash;
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::sync::atomic;
use core::{mem, ptr};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, HostRel, HostWriteTarget};
#[cfg(feature = "testing")]
use sift_f1_store::wire;
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_f1::store::entry;
use sift_pg_sys::pg::{READ_STREAM_FULL, READ_STREAM_USE_BATCHING, ReleaseBuffer, UnlockReleaseBuffer};
/// Which list of extents of a target grows.
#[derive(Clone, Copy)]
enum Extents {
    Taken,
    Spare,
}
fn wt_fill_layout_pages(wt: &CSiftWriteTarget, meta: &mut Page, dir: &mut Page) {
    let extended = wt.meta[64..].iter().any(|&b| b != 0);
    let used = if extended { wt.meta.len() } else { 64 };
    sift_page_init_data(meta, 1, 0);
    meta[24..24 + used].copy_from_slice(&wt.meta[..used]);
    sift_page_set_used(meta, used as u16);
    sift_page_init_data(dir, 2, 0);
    sift_page_set_used(dir, 8);
}
/// A page of a relation.
pub(crate) type Page = [u8; BLCKSZ];
struct CRangeStream<'a> {
    sr: &'a CStreamReader,
    ranges: &'a [CSrRange],
    page: u32,
    end: u32,
    cur: c_int,
}
unsafe extern "C-unwind" fn sr_range_cb(
    _stream: *mut sift_pg_sys::pg::ReadStream,
    private_data: *mut c_void,
    _per_buffer_data: *mut c_void,
) -> u32 {
    unsafe {
        let r = &mut *private_data.cast::<CRangeStream<'_>>();
        while r.page >= r.end {
            let Some((range, rest)) = r.ranges.split_first() else {
                return sift_abi::pg::INVALID_BLOCK_NUMBER;
            };
            r.ranges = rest;
            let payload = SIFT_PAGE_PAYLOAD as u64;
            let size = u64::from(r.sr.npages) * payload;
            if range.len == 0 || range.off >= size {
                continue;
            }
            let end = range.off.saturating_add(range.len).min(size);
            r.page = r.end.max((range.off / payload) as u32);
            r.end = r.end.max(end.div_ceil(payload) as u32);
        }
        let p = r.page;
        r.page = p + 1;
        io_stream::sift_crt_sr_page_block(r.sr, p, &mut r.cur)
    }
}
fn sr_walk_range(
    sr: &mut CStreamReader,
    first: u32,
    end: u32,
    ranges: &[CSrRange],
    mut on_buf: impl FnMut(c_int) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut st_r = CRangeStream { sr, ranges, page: first, end, cur: sr.cur };
        let flags = READ_STREAM_FULL | READ_STREAM_USE_BATCHING;
        let s = sift_pg_base::pg::guard(|| {
            sift_pg_sys::pg::read_stream_begin_relation(
                flags,
                sr.bas.cast(),
                sr.index.cast(),
                sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM,
                Some(sr_range_cb),
                (&raw mut st_r).cast(),
                0,
            )
        })?;
        loop {
            let buf = match sift_pg_base::pg::guard(|| sift_pg_sys::pg::read_stream_next_buffer(s, ptr::null_mut())) {
                Ok(b) => b,
                Err(e) => {
                    read_stream_end(s.cast());
                    return Err(e.into());
                }
            };
            if buf == INVALID_BUFFER {
                break;
            }
            if let Err(e) = on_buf(buf) {
                read_stream_end(s.cast());
                return Err(e);
            }
        }
        read_stream_end(s.cast());
        sr.cur = st_r.cur;
        Ok(())
    }
}
pub(crate) fn wt_begin(index: &HostRel, mode: c_int) -> Result<*mut HostWriteTarget, SiftError> {
    unsafe {
        let wt = &mut *pg::sift_crt_pg_alloc_zero(None, mem::size_of::<CSiftWriteTarget>() as u64)?
            .cast::<CSiftWriteTarget>();
        wt.index = index.as_ptr();
        wt.mode = mode;
        if mode != 1 {
            if mode != 3 {
                let fork = if mode == 2 {
                    sift_pg_sys::pg::ForkNumber::INIT_FORKNUM
                } else {
                    sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM
                };
                wt.bulk =
                    sift_pg_base::pg::guard(|| sift_pg_sys::pg::smgr_bulk_start_rel(index.as_ptr().cast(), fork))?
                        .cast();
            }
            wt.next = 2; // FIRST_DATA_BLKNO
        }
        Ok(wt.raw())
    }
}
/// What the target asks of the server. The relation is open and the bulk write is running while the target lives.
impl CSiftWriteTarget {
    pub(crate) fn raw(&mut self) -> *mut HostWriteTarget {
        ptr::from_mut(self).cast()
    }
    fn push_extent(&mut self, which: Extents, extent: CSiftExtent) -> Result<(), SiftError> {
        let owner = self.raw();
        let (list, n, cap) = match which {
            Extents::Taken => (&mut self.taken, &mut self.ntaken, &mut self.maxtaken),
            Extents::Spare => (&mut self.spare, &mut self.nspare, &mut self.maxspare),
        };
        // SAFETY: the list holds `cap` extents, `n` of them set, in the memory of the target.
        unsafe {
            if *n >= *cap {
                let ncap = (*cap * 2).max(16);
                let bytes = ncap as u64 * mem::size_of::<CSiftExtent>() as u64;
                *list = match list.is_null() {
                    true => pg::sift_crt_pg_alloc_owner(owner, bytes)?.cast(),
                    false => pg::sift_crt_pg_resize(core::ptr::NonNull::new_unchecked(list.cast()), bytes)?.cast(),
                };
                *cap = ncap;
            }
            sift_pg_base::guard::opt_slice_mut(*list, *cap as usize)[*n as usize] = extent;
        }
        *n += 1;
        Ok(())
    }
    pub(crate) fn is_bulk(&self) -> bool {
        !self.bulk.is_null()
    }
    fn set_meta<const N: usize>(&mut self, at: usize, bytes: [u8; N]) {
        self.meta[at..at + N].copy_from_slice(&bytes);
    }
    pub(crate) fn init_meta(&mut self, k1: f32, b: f32, hash: u32, flags: u32, cfg: &[u8]) {
        let index = unsafe { &*self.index };
        store::sift_dir_memo_drop(index);
        dirchain_memo::sift_dirchain_memo_drop(index);
        self.meta.fill(0);
        self.set_meta(0, 0x5349_4654_u32.to_ne_bytes());
        self.set_meta(4, 1_u16.to_ne_bytes());
        self.set_meta(6, if cfg.is_empty() { 2_u16 } else { 5 }.to_ne_bytes());
        self.set_meta(8, k1.to_ne_bytes());
        self.set_meta(12, b.to_ne_bytes());
        self.set_meta(16, hash.to_ne_bytes());
        self.set_meta(20, flags.to_ne_bytes());
        self.set_meta(24, 1_u64.to_ne_bytes());
        self.set_meta(48, u32::MAX.to_ne_bytes());
        let cfg = &cfg[..cfg.len().min(127)];
        self.meta[268..268 + cfg.len()].copy_from_slice(cfg);
        self.have_meta = true;
    }
    /// Blocks of the existing store: the first one and how many, at least `min`.
    pub(crate) fn take_shared(&mut self, want: u32, min: u32) -> Result<(u32, u32), SiftError> {
        let mut got = 0u64;
        unsafe {
            let start =
                pg::sift_crt_pg_reserve_below(&*self.index, u64::from(want), u64::from(min), 0, 0, &mut got)? as u32;
            self.push_extent(Extents::Taken, CSiftExtent { start, nblocks: got as u32 })?;
            #[cfg(feature = "testing")]
            if sift_pg_f1::store::upd::sift_test_run_gap.load(atomic::Ordering::Relaxed) {
                let page = entry::sift_alloc_page(&*self.index, wire::SiftPageType::Free as u32, 0);
                UnlockReleaseBuffer(page);
            }
            Ok((start, got as u32))
        }
    }
    pub(crate) fn reserve_below(&mut self, want: u32, min: u32, limit: u32) -> Result<(u32, u32), SiftError> {
        let (want, min, limit, mut got) = (u64::from(want), u64::from(min), u64::from(limit), 0u64);
        let start = pg::sift_crt_pg_reserve_below(unsafe { &*self.index }, want, min, limit, 1, &mut got)?;
        Ok((start as u32, got as u32))
    }
    pub(crate) fn push_spare(&mut self, start: u32, nblocks: u32) -> Result<(), SiftError> {
        self.push_extent(Extents::Spare, CSiftExtent { start, nblocks })
    }
    pub(crate) fn log_pages<'a>(
        &mut self,
        pages: impl Iterator<Item = (u32, &'a sift_page::PageBytes)>,
    ) -> Result<(), SiftError> {
        let mut blocks = [0; 16];
        let mut srcs = [ptr::null_mut::<c_char>(); 16];
        let mut n = 0;
        for (block, page) in pages {
            blocks[n] = block;
            srcs[n] = page.as_ptr().cast_mut().cast();
            n += 1;
        }
        if self.paced {
            pace_crash::sift_f2_pace_pages(n as u64);
        }
        #[cfg(feature = "testing")]
        {
            let limit = crate::f1::store::upd::sift_test_fail_pages.load(atomic::Ordering::Relaxed);
            if limit > 0 {
                self.npages += n as i32;
                if self.npages > limit {
                    return Err(pg_err(
                        crate::crt::host::pg_sqlstate(b"XX000"),
                        &format!("sift test: injected failure after {limit} pages"),
                        None,
                        None,
                    ));
                }
            }
        }
        let mut bufs = [0i32; 16];
        unsafe {
            for (i, &blk) in blocks[..n].iter().enumerate() {
                bufs[i] = pg::sift_crt_pg_new_locked(&*self.index, u64::from(blk))? as i32;
            }
            let (to, from) = (bufs.as_mut_ptr().cast(), srcs.as_mut_ptr().cast());
            let res = pg::sift_crt_pg_log_pages(self.index.cast(), to, from, n as i64);
            for &b in &bufs[..n] {
                UnlockReleaseBuffer(b);
            }
            res
        }
    }
    fn bulk_page(&self) -> Result<*mut u8, SiftError> {
        Ok(sift_pg_base::pg::guard(|| unsafe {
            (*sift_pg_sys::pg::smgr_bulk_get_buf(self.bulk.cast())).data.as_mut_ptr().cast()
        })?)
    }
    /// # Safety
    /// `page` came from `bulk_page` and is not written yet.
    pub(crate) fn put_bulk(&self, page: &mut sift_page::PageBytes, blk: u32) -> Result<(), SiftError> {
        sift_pg_base::pg::guard(|| unsafe {
            sift_pg_sys::pg::smgr_bulk_write(self.bulk.cast(), blk, page.as_mut_ptr().cast(), true)
        })?;
        progress_ops::sift_progress_build_pages(1);
        Ok(())
    }
    /// A page to fill: one of the bulk write, or `local`.
    pub(crate) fn page_or(&self, local: *mut u8) -> Result<*mut u8, SiftError> {
        if self.is_bulk() { self.bulk_page() } else { Ok(local) }
    }
    pub(crate) fn put_page(&mut self, page: &sift_page::PageBytes, blk: u32) -> Result<(), SiftError> {
        unsafe {
            if !self.is_bulk() {
                return self.log_pages(core::iter::once((blk, page)));
            }
            let dst = self.bulk_page()?;
            sift_pg_base::guard::copy_opt(page.as_ptr(), dst, page.len());
            self.put_bulk(&mut *dst.cast(), blk)
        }
    }
    pub(crate) fn finish_layout(&mut self) -> Result<(), SiftError> {
        self.set_meta(52, self.next.to_ne_bytes());
        let mut meta_pg = common::AlignedPage::zero();
        let mut dir_pg = common::AlignedPage::zero();
        wt_fill_layout_pages(self, &mut meta_pg.0, &mut dir_pg.0);
        let (meta, dir) = (meta_pg.0.as_mut_ptr(), dir_pg.0.as_mut_ptr());
        // SAFETY: both pages live through the call.
        unsafe { pg::sift_crt_pg_reserve_blocks(self.index.cast(), meta.cast(), dir.cast()) }
    }
    /// Writes the spare blocks as pages of the list of free blocks.
    fn put_free_list(&mut self) -> Result<(), SiftError> {
        const FL_CAP: usize = 509;
        let spare = self.spare().to_vec();
        if spare.is_empty() {
            return Ok(());
        }
        let first = self.next;
        let npages = spare.len().div_ceil(FL_CAP) as u32;
        self.next = first.wrapping_add(npages);
        for (blk, part) in (first..).zip(spare.chunks(FL_CAP)) {
            let next_blk = if blk + 1 < first + npages { blk + 1 } else { u32::MAX };
            let page = self.bulk_page()?;
            unsafe {
                let pg_buf: &mut Page = &mut *page.cast();
                sift_page_init_data(pg_buf, 8, 0); // SIFT_PT_FREELIST=8
                pg_buf[24..28].copy_from_slice(&next_blk.to_ne_bytes());
                pg_buf[28..32].copy_from_slice(&(part.len() as u32).to_ne_bytes());
                for (j, e) in part.iter().enumerate() {
                    let rec = &mut pg_buf[32 + j * 16..48 + j * 16];
                    rec[0..4].copy_from_slice(&e.start.to_ne_bytes());
                    rec[4..8].copy_from_slice(&e.nblocks.to_ne_bytes());
                    rec[8..16].fill(0);
                }
                sift_page_set_used(pg_buf, (8 + part.len() * 16) as u16);
                self.put_bulk(pg_buf, blk)?;
            }
        }
        self.set_meta(48, first.to_ne_bytes());
        self.nspare = 0;
        Ok(())
    }
    pub(crate) fn finish_bulk(&mut self) -> Result<(), SiftError> {
        self.put_free_list()?;
        self.set_meta(52, self.next.to_ne_bytes());
        let (meta, dir) = (self.bulk_page()?, self.bulk_page()?);
        // SAFETY: two buffers of the bulk write, each a page that is not written yet.
        unsafe {
            wt_fill_layout_pages(self, &mut *meta.cast(), &mut *dir.cast());
            self.put_bulk(&mut *meta.cast(), 0)?;
            self.put_bulk(&mut *dir.cast(), 1)?;
            sift_pg_base::pg::guard(|| sift_pg_sys::pg::smgr_bulk_finish(self.bulk.cast()))?;
        }
        self.bulk = ptr::null_mut();
        Ok(())
    }
    pub(crate) fn give_back(&self, ext: &[CSiftExtent]) -> Result<(), SiftError> {
        if ext.is_empty() {
            return Ok(());
        }
        let (at, n) = (ext.as_ptr().cast_mut(), ext.len() as i64);
        unsafe { pg::sift_crt_pg_store_release(self.index, at, n) }
    }
    pub(crate) fn set_taken(&mut self, taken: &[CSiftExtent]) -> Result<(), SiftError> {
        let (owner, n) = (self.raw(), taken.len());
        unsafe {
            let list = pg::sift_crt_pg_alloc_owner(owner, mem::size_of_val(taken).max(8) as u64)?.cast();
            sift_pg_base::guard::copy_opt(taken.as_ptr(), list, n);
            if !self.taken.is_null() {
                crate::pg::externs::sift_par_host_pfree(self.taken.cast());
            }
            self.taken = list;
        }
        self.ntaken = n as c_int;
        self.maxtaken = n as c_int;
        Ok(())
    }
}
/// What a new reader takes from the backend: its context, the ring of maintenance and room for `nextents + 1` starts.
pub(crate) struct ReaderEnv {
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) bas: *mut c_void,
    pub(crate) pagestart: *mut u32,
}
pub(crate) fn sr_init_env(nextents: i32) -> Result<ReaderEnv, SiftError> {
    // SAFETY: reads of the globals of this backend, and an allocation in the current context.
    unsafe {
        let mcxt = crate::crt::host::pg_syms::CurrentMemoryContext;
        let pagestart =
            pg::sift_crt_pg_alloc(mcxt.cast::<HostMemCtx>().as_ref(), ((i64::from(nextents) + 1) * 4) as u64)?.cast();
        Ok(ReaderEnv { mcxt: mcxt.cast(), bas: sift_maint_ring.cast(), pagestart })
    }
}
/// Starts a read stream over the pages from `first` to `end`.
pub(crate) fn sr_stream_begin(sr: &mut CStreamReader, first: u32, end: u32, full: bool) -> Result<(), SiftError> {
    // SAFETY: the reader and its relation are open, and the stream keeps the reader's address until it ends.
    unsafe {
        if !sr.stream.is_null() {
            read_stream_end(sr.stream.cast());
            sr.stream = ptr::null_mut();
        }
        sr.pf_page = first;
        sr.pf_end = end;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.mcxt.cast());
        let flags = if full { READ_STREAM_FULL } else { 0 };
        sr.stream = sift_pg_base::pg::guard(|| {
            sift_pg_sys::pg::read_stream_begin_relation(
                flags,
                sr.bas.cast(),
                sr.index.cast(),
                sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM,
                Some(sr_stream_cb),
                ptr::from_mut(sr).cast(),
                size_of::<u32>(),
            )
        })?
        .cast();
        Ok(())
    }
}
/// The next buffer of the stream and its page.
pub(crate) fn sr_stream_next(sr: &mut CStreamReader) -> Result<(i64, u64), SiftError> {
    // SAFETY: the stream is running and was created with `size_of::<u32>()` per-buffer data.
    Ok(sift_pg_base::pg::guard(|| unsafe {
        let mut per: *mut c_void = ptr::null_mut();
        let b = sift_pg_sys::pg::read_stream_next_buffer(sr.stream.cast(), &raw mut per);
        let page =
            if b != INVALID_BUFFER && !per.is_null() { u64::from(per.cast::<u32>().read_unaligned()) } else { 0 };
        (i64::from(b), page)
    })?)
}
fn sr_read_and_release(sr: &mut CStreamReader, first: u32, end: u32, ranges: &[CSrRange]) -> Result<(), SiftError> {
    sr_walk_range(sr, first, end, ranges, |buf| {
        unsafe { ReleaseBuffer(buf) };
        Ok(())
    })
}
pub(crate) fn sr_read_range(sr: &mut CStreamReader, first: u32, end: u32) -> Result<(), SiftError> {
    sr_read_and_release(sr, first, end, &[])
}
unsafe fn page_bytes<'a>(data: *const u8, off: usize, len: usize) -> &'a [u8] {
    // SAFETY: caller validated `data` holds at least `off + len` bytes of a pinned page.
    unsafe { &sift_pg_base::guard::opt_slice(data, off + len)[off..] }
}
/// Fills `dst` from the payloads of the pages from `first` to `end`, starting `in_off` bytes into the first.
pub(crate) fn sr_copy_stream(
    sr: &mut CStreamReader,
    dst: &mut [u8],
    first: u32,
    end: u32,
    mut in_off: usize,
) -> Result<(), SiftError> {
    let (index, gen_id) = (sr.index, sr.gen_id);
    let mut done = 0;
    // SAFETY: each buffer of the stream is pinned, and the call that reads it locks it.
    sr_walk_range(sr, first, end, &[], |buf| unsafe {
        let take = (dst.len() - done).min(SIFT_PAGE_PAYLOAD - in_off);
        let mut data = ptr::null();
        if let Err(e) = pg::sift_crt_pg_page_data(index, gen_id, true, buf, in_off + take, &mut data) {
            ReleaseBuffer(buf);
            return Err(e);
        }
        dst[done..done + take].copy_from_slice(page_bytes(data, in_off, take));
        UnlockReleaseBuffer(buf);
        done += take;
        in_off = 0;
        Ok(())
    })
}
/// Locks the buffer of the reader, if it is not, and gives `len` bytes of its page.
pub(crate) fn sr_lock_check(sr: &mut CStreamReader, in_off: usize, len: usize) -> Result<&[u8], SiftError> {
    let mut data = ptr::null();
    // SAFETY: the reader keeps the buffer pinned while it is borrowed.
    unsafe {
        pg::sift_crt_pg_page_data(sr.index, sr.gen_id, !sr.locked, sr.buf, in_off + len, &mut data)?;
        sr.locked = true;
        Ok(page_bytes(data, in_off, len))
    }
}
/// Reads the sorted ranges as one stream, visiting each page at most once.
pub(crate) fn sr_read_ranges(sr: &mut CStreamReader, ranges: &[CSrRange]) -> Result<(), SiftError> {
    sr_read_and_release(sr, 0, 0, ranges)
}
pub(crate) fn sr_multi_wave(sr: &CStreamReader, blocks: &[u32]) -> Result<(), SiftError> {
    for &blk in blocks {
        // SAFETY: the reader is open.
        unsafe { prefetch_block(&*sr.index, blk)? };
    }
    Ok(())
}
fn prefetch_block(index: &HostRel, blk: u32) -> Result<(), SiftError> {
    let (buf, _) = pg::sift_crt_pg_read_buffer(index, blk, false)?;
    if buf != INVALID_BUFFER {
        // SAFETY: `buf` was pinned above.
        unsafe { ReleaseBuffer(buf) };
    }
    Ok(())
}
