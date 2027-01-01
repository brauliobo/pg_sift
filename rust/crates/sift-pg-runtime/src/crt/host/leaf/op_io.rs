use crate::common;
use crate::crt::host::cache_prog::sift_r3_host_pfree;
use crate::crt::host::cb_sql::sr_stream_cb;
use crate::crt::host::io_stream;
use crate::crt::host::pg;
#[cfg(feature = "testing")]
use crate::crt::host::pg_err;
use crate::crt::host::pg_syms::{
    CSiftExtent, CSiftStreamReader, CSiftWriteTarget, INVALID_BUFFER, read_stream_end, sift_maint_ring,
    sift_page_init_data, sift_page_set_used,
};
use crate::crt::progress_ops;
use crate::crt::reader::CSrRange;
use crate::f1::store::{dirchain_memo, store};
use crate::maint::pace_crash;
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::sync::atomic;
use core::{mem, ptr};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostRel, HostWriteTarget};
#[cfg(feature = "testing")]
use sift_f1_store::wire;
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_f1::store::entry;
use sift_pg_sys::pg::{ReleaseBuffer, UnlockReleaseBuffer};
unsafe fn wt_push_extent(
    owner: *mut HostWriteTarget,
    arr: &mut *mut CSiftExtent,
    n: &mut c_int,
    cap: &mut c_int,
    ext: CSiftExtent,
) -> Result<(), SiftError> {
    unsafe {
        if *n >= *cap {
            let ncap = (*cap * 2).max(16);
            let bytes = (ncap as u64) * 8;
            *arr = if arr.is_null() {
                pg::sift_crt_pg_alloc_owner(owner, bytes)?.cast()
            } else {
                pg::sift_crt_pg_resize((*arr).cast(), bytes)?.cast()
            };
            *cap = ncap;
        }
        *(*arr).add(*n as usize) = ext;
        *n += 1;
        Ok(())
    }
}
unsafe fn wt_fill_layout_pages(wt: &CSiftWriteTarget, meta_pg: *mut u8, dir_pg: *mut u8) {
    unsafe {
        sift_page_init_data(meta_pg.cast(), 1, 0);
        let extended = wt.meta[64..].iter().any(|&b| b != 0);
        let used = if extended { wt.meta.len() } else { 64 };
        sift_pg_base::guard::copy_opt(wt.meta.as_ptr(), meta_pg.add(24), used);
        sift_page_set_used(meta_pg.cast(), used as u16);
        sift_page_init_data(dir_pg.cast(), 2, 0);
        sift_page_set_used(dir_pg.cast(), 8);
    }
}
#[repr(C)]
struct CRangeStream {
    sr: *const CSiftStreamReader,
    page: u32,
    end: u32,
    cur: c_int,
}
unsafe extern "C" fn sr_range_cb(
    _stream: *mut c_void,
    private_data: *mut c_void,
    _per_buffer_data: *mut c_void,
) -> u32 {
    unsafe {
        let r = &mut *private_data.cast::<CRangeStream>();
        if r.page >= r.end {
            return sift_abi::pg::INVALID_BLOCK_NUMBER;
        }
        let p = r.page;
        r.page = p + 1;
        io_stream::sift_crt_sr_page_block(r.sr.cast(), p, &raw mut r.cur)
    }
}
unsafe fn sr_walk_range(
    sr: &mut CSiftStreamReader,
    first: u32,
    end: u32,
    mut on_buf: impl FnMut(c_int) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut st_r = CRangeStream { sr: sr as *const CSiftStreamReader, page: first, end, cur: sr.cur };
        let s = pg::sift_crt_pg_begin_stream(
            sr.index.cast(),
            sr.bas.cast(),
            (sr_range_cb as *mut u8).cast(),
            (&raw mut st_r).cast(),
            1, // READ_STREAM_FULL
            0,
        )?;
        loop {
            let (mut na_u1, mut na_i0) = (0u64, 0i64);
            if let Err(e) = pg::sift_crt_pg_next_buffer(s.cast(), 0, &mut na_u1, &mut na_i0) {
                read_stream_end(s.cast());
                return Err(e);
            }
            let buf = na_i0 as i32;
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
pub(crate) unsafe fn wt_begin(index: &HostRel, mode: c_int) -> Result<*mut HostWriteTarget, SiftError> {
    unsafe {
        let wt = &mut *pg::sift_crt_pg_alloc_zero(ptr::null_mut(), mem::size_of::<CSiftWriteTarget>() as u64)?
            .cast::<CSiftWriteTarget>();
        wt.index = index.as_ptr();
        wt.mode = mode;
        if mode != 1 {
            let fork = if mode == 2 { 3 } else { 0 }; // INIT_FORKNUM=3, MAIN_FORKNUM=0
            if mode != 3 {
                wt.bulk = pg::sift_crt_pg_bulk_start(index.as_ptr().cast(), fork)?.cast();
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
        let owner = self.raw();
        let mut got = 0u64;
        unsafe {
            let start =
                pg::sift_crt_pg_reserve_below(self.index, u64::from(want), u64::from(min), 0, 0, &mut got)? as u32;
            let ext = CSiftExtent { start, nblocks: got as u32 };
            wt_push_extent(owner, &mut self.taken, &mut self.ntaken, &mut self.maxtaken, ext)?;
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
        let start = unsafe { pg::sift_crt_pg_reserve_below(self.index, want, min, limit, 1, &mut got) }?;
        Ok((start as u32, got as u32))
    }
    pub(crate) fn push_spare(&mut self, start: u32, nblocks: u32) -> Result<(), SiftError> {
        let (owner, ext) = (self.raw(), CSiftExtent { start, nblocks });
        unsafe { wt_push_extent(owner, &mut self.spare, &mut self.nspare, &mut self.maxspare, ext) }
    }
    /// # Safety
    /// `pages` holds one page for each block of `blocks`, at most 16.
    pub(crate) unsafe fn log_pages(&mut self, blocks: &[u32], pages: *mut u8) -> Result<(), SiftError> {
        let n = blocks.len();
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
        let mut srcs = [ptr::null_mut::<c_char>(); 16];
        unsafe {
            for (i, &blk) in blocks.iter().enumerate() {
                bufs[i] = pg::sift_crt_pg_new_locked(self.index.cast(), u64::from(blk))? as i32;
                srcs[i] = pages.add(i * 8192).cast();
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
        unsafe { pg::sift_crt_pg_bulk_buffer(self.bulk.cast()) }
    }
    /// # Safety
    /// `page` came from `bulk_page` and is not written yet.
    pub(crate) unsafe fn put_bulk(&self, page: *mut u8, blk: u32) -> Result<(), SiftError> {
        unsafe { pg::sift_crt_pg_bulk_write(self.bulk.cast(), page.cast(), u64::from(blk)) }?;
        progress_ops::sift_progress_build_pages(1);
        Ok(())
    }
    /// A page to fill: one of the bulk write, or `local`.
    pub(crate) fn page_or(&self, local: *mut u8) -> Result<*mut u8, SiftError> {
        if self.is_bulk() { self.bulk_page() } else { Ok(local) }
    }
    /// # Safety
    /// `page` holds one page.
    pub(crate) unsafe fn put_page(&mut self, page: *mut u8, blk: u32) -> Result<(), SiftError> {
        unsafe {
            if !self.is_bulk() {
                return self.log_pages(&[blk], page);
            }
            let dst = self.bulk_page()?;
            sift_pg_base::guard::copy_opt(page, dst, 8192);
            self.put_bulk(dst, blk)
        }
    }
    pub(crate) fn finish_layout(&mut self) -> Result<(), SiftError> {
        self.set_meta(52, self.next.to_ne_bytes());
        let mut meta_pg = common::AlignedPage::zero();
        let mut dir_pg = common::AlignedPage::zero();
        let (meta, dir) = (meta_pg.0.as_mut_ptr(), dir_pg.0.as_mut_ptr());
        unsafe {
            wt_fill_layout_pages(self, meta, dir);
            pg::sift_crt_pg_reserve_blocks(self.index.cast(), meta.cast(), dir.cast())
        }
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
                sift_page_init_data(page.cast(), 8, 0); // SIFT_PT_FREELIST=8
                page.add(24).cast::<[u32; 2]>().write_unaligned([next_blk, part.len() as u32]);
                for (j, e) in part.iter().enumerate() {
                    let free_since_ever = [0u32; 2];
                    let record = [[e.start, e.nblocks], free_since_ever];
                    page.add(32 + j * 16).cast::<[[u32; 2]; 2]>().write_unaligned(record);
                }
                sift_page_set_used(page.cast(), (8 + part.len() * 16) as u16);
                self.put_bulk(page, blk)?;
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
        unsafe {
            wt_fill_layout_pages(self, meta, dir);
            self.put_bulk(meta, 0)?;
            self.put_bulk(dir, 1)?;
            pg::sift_crt_pg_bulk_finish(self.bulk.cast())?;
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
                sift_r3_host_pfree(self.taken.cast());
            }
            self.taken = list;
        }
        self.ntaken = n as c_int;
        self.maxtaken = n as c_int;
        Ok(())
    }
}
pub(crate) unsafe fn sr_init_env(a_i0: i64) -> Result<(*mut u8, *mut u8, *mut u8), SiftError> {
    unsafe {
        let mcxt = crate::crt::host::pg_syms::CurrentMemoryContext;
        let p2 = pg::sift_crt_pg_alloc(mcxt.cast(), ((a_i0 as usize + 1) * 4) as u64)?;
        Ok((mcxt.cast(), sift_maint_ring.cast(), p2))
    }
}
pub(crate) unsafe fn sr_stream_begin(a_p0: *mut u8, a_u0: u64, a_u1: u64, a_u2: u64) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        if !sr.stream.is_null() {
            read_stream_end(sr.stream.cast());
            sr.stream = ptr::null_mut();
        }
        sr.pf_page = a_u0 as u32;
        sr.pf_end = a_u1 as u32;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.mcxt.cast());
        sr.stream = pg::sift_crt_pg_begin_stream(
            sr.index.cast(),
            sr.bas.cast(),
            (sr_stream_cb as *mut u8).cast(),
            ptr::from_mut(sr).cast(),
            u64::from(a_u2 != 0), // READ_STREAM_FULL vs DEFAULT
            4,                    // sizeof(uint32) per_buffer_data
        )?
        .cast();
        Ok(())
    }
}
pub(crate) unsafe fn sr_stream_next(a_p0: *mut u8) -> Result<(i64, u64), SiftError> {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        let (mut i0, mut u0) = (0i64, 0u64);
        pg::sift_crt_pg_next_buffer(sr.stream.cast(), 1, &mut u0, &mut i0)?;
        Ok((i0, u0))
    }
}
pub(crate) unsafe fn sr_read_range(a_p0: *mut u8, a_u0: u64, a_u1: u64) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        sr_walk_range(sr, a_u0 as u32, a_u1 as u32, |buf| {
            ReleaseBuffer(buf);
            Ok(())
        })
    }
}
pub(crate) unsafe fn sr_copy_stream(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
    a_u3: u64,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        let dst = a_p1.cast::<u8>();
        let mut in_off = a_u2 as usize;
        let mut left = a_u3 as usize;
        let mut out_off = 0usize;
        let (index, gen_id) = (sr.index, sr.seg_gen);
        sr_walk_range(sr, a_u0 as u32, a_u1 as u32, |buf| {
            let take = left.min(SIFT_PAGE_PAYLOAD - in_off);
            let mut data = ptr::null();
            if let Err(e) = pg::sift_crt_pg_page_data(index, gen_id, true, buf, in_off + take, &mut data) {
                ReleaseBuffer(buf);
                return Err(e);
            }
            sift_pg_base::guard::copy_opt(data.add(in_off), dst.add(out_off), take);
            UnlockReleaseBuffer(buf);
            out_off += take;
            left -= take;
            in_off = 0;
            Ok(())
        })
    }
}
pub(crate) unsafe fn sr_lock_check(a_p0: *mut u8, a_u0: u64, a_u1: u64) -> Result<*const u8, SiftError> {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        let in_off = a_u0 as usize;
        let len = a_u1 as usize;
        let mut data = ptr::null();
        pg::sift_crt_pg_page_data(sr.index, sr.seg_gen, !sr.locked, sr.buf, in_off + len, &mut data)?;
        sr.locked = true;
        Ok(data.add(in_off))
    }
}
pub(crate) unsafe fn sr_read_ranges(a_p0: *mut u8, a_p1: *mut u8, a_i0: i64) -> Result<u64, SiftError> {
    unsafe {
        let sr = &*a_p0.cast::<CSiftStreamReader>();
        let ranges = {
            let ptr: *const CSrRange = a_p1.cast();
            sift_pg_base::guard::opt_slice(ptr, a_i0.max(0) as usize)
        };
        let mut reads = 0u64;
        for r in ranges {
            let first = (r.off / SIFT_PAGE_PAYLOAD as u64) as u32;
            let end = (r.off.saturating_add(r.len).div_ceil(SIFT_PAGE_PAYLOAD as u64)) as u32;
            for p in first..end {
                let mut cur = 0i32;
                let blk = io_stream::sift_crt_sr_page_block(ptr::from_ref(sr).cast(), p, &mut cur);
                prefetch_block(sr.index, blk, &mut reads)?;
            }
        }
        Ok(reads)
    }
}
pub(crate) unsafe fn sr_multi_wave(a_p0: *mut u8, a_p1: *mut u8, a_i0: i64) -> Result<(), SiftError> {
    unsafe {
        let sr = &*a_p0.cast::<CSiftStreamReader>();
        let blks = {
            let ptr: *const u32 = a_p1.cast();
            sift_pg_base::guard::opt_slice(ptr, a_i0.max(0) as usize)
        };
        for &blk in blks {
            prefetch_block(sr.index, blk, &mut 0)?;
        }
        Ok(())
    }
}
unsafe fn prefetch_block(index: *mut sift_abi::HostRel, blk: u32, reads: &mut u64) -> Result<(), SiftError> {
    unsafe {
        let mut buf = 0;
        pg::sift_crt_pg_read_buffer(index, blk, false, &mut 0, &mut buf)?;
        if buf != INVALID_BUFFER {
            ReleaseBuffer(buf);
            *reads += 1;
        }
        Ok(())
    }
}
