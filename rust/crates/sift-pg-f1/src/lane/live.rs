use sift_f1_store::seg_header::SegHeaderPage;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::{ReleaseBuffer, UnlockReleaseBuffer};
pub(crate) mod prelude {
    pub(crate) use crate::common::LockedBuf;
    pub(crate) use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET};
    pub(crate) use crate::store::dir_edit::update_dir;
    pub(crate) use crate::store::host::{
        CSiftXlog, MAX_GENERIC_XLOG_PAGES, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, SIFT_PT_LIVE, SIFT_PT_SEGHEADER, buf_page_info, page_init, page_set_used,
        sift_spool_close, sift_spool_len, try_check_page, try_lock_buf, try_raise_ereport, try_raise_seg_corrupt,
        try_read_buf, try_read_checked_buf, try_xlog_abort, try_xlog_finish, try_xlog_register, try_xlog_start,
    };

    pub(crate) use crate::store::types::CSiftSegEntry;

    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use sift_abi::align::align8_u64;
    pub(crate) use sift_abi::format::SIFT_PAGE_PAYLOAD;
    pub(crate) use sift_abi::pg::INVALID_BUFFER;
    pub(crate) use sift_f1_store::live::{
        LiveRun, RankLive, RegionLive, SIFT_LIVE2_BOUNDS_MAGIC, SiftLive2BoundsHdrC, SiftLive2HeaderDataC,
        fill_rank_page, live2_bounds_cap, region_bounds_off, region_dirty_start, region_run_bytes,
    };
    pub(crate) use sift_f1_store::live_audit::{live_start, live_total_bytes_of};
    pub(crate) use sift_host::SiftError;
    pub(crate) use sift_pg_base::pg::frame::{pg_result, pg_result_out};
}
use self::prelude::*;
pub(crate) use crate::bm25::consts::SIFT_SEG_DIRTY;
pub use crate::bm25::seg_abi::CSiftLive2Dead;
pub use crate::lane::live2::{
    SiftLive2WriteArgs, sift_live_clear, sift_live_copy, sift_live_dirty, sift_live2_clear, sift_live2_dirty,
    sift_live2_write,
};
use crate::store::host::StoreLock;
pub(crate) use crate::table::col::live::SIFT_LIVE2_BOUND_ENTRY_SIZE;
pub(crate) use sift_abi::format::SIFT_MAX_FIELDS;
pub use sift_pg_base::abi::engine::CSiftLiveBridge;
use sift_pg_base::pg_leaf;
const _: () = assert!(size_of::<CSiftLive2Dead>() == 120);
pub use crate::bm25::seg_abi::CSiftLive2RegionRef;
const _: () = assert!(size_of::<CSiftLive2RegionRef>() == 16);
#[inline]
pub(crate) fn payload_page(b: u64) -> u32 {
    (b / SIFT_PAGE_PAYLOAD as u64) as u32
}
#[inline]
pub(crate) fn payload_off(b: u64) -> usize {
    (b % SIFT_PAGE_PAYLOAD as u64) as usize
}
#[inline]
pub(crate) fn payload_pages(bytes: u64) -> u32 {
    bytes.div_ceil(SIFT_PAGE_PAYLOAD as u64) as u32
}
#[inline]
pub(crate) fn payload_bytes(pages: u32) -> u64 {
    u64::from(pages) * SIFT_PAGE_PAYLOAD as u64
}
/// The written bytes of the header of the segment `entry`, copied to `cx` at the alignment of `u64`.
pub(crate) fn seg_read_header_used_rs<'a>(
    index: &sift_abi::HostRel,
    entry: &CSiftSegEntry,
    cx: McxtRef<'a>,
) -> Result<&'a mut [u8], SiftError> {
    let guard =
        try_read_checked_buf(index, entry.header_blk, PG_BUF_SHARE, SIFT_PT_SEGHEADER as u32, entry.generation)?;
    let used = buf_page_info(guard.buf).used as usize;
    if SegHeaderPage::parse(&guard.bytes()[SIFT_PAGE_DATA_OFFSET..][..used]).is_none() {
        drop(guard);
        let msg = format!("Header block {} holds {used} bytes.", entry.header_blk);
        try_raise_seg_corrupt(index, entry.generation, &msg)?;
        return Err(SiftError::corrupt_index(msg));
    }
    let words = cx.alloc_zeroed_slice::<u64>(used.div_ceil(8))?;
    // SAFETY: the words hold at least `used` bytes, and any bytes are integers.
    let copy = unsafe { sift_pg_base::guard::opt_slice_mut(words.as_mut_ptr().cast::<u8>(), used) };
    copy.copy_from_slice(&guard.bytes()[SIFT_PAGE_DATA_OFFSET..][..used]);
    Ok(copy)
}
fn live_blk_for_byte(l: &LivePages<'_>, b: u64) -> Result<u32, SiftError> {
    let pg_idx = payload_page(b);
    if pg_idx >= l.npages {
        let msg = format!("Liveness byte {b} lies past {} LIVE pages.", l.npages);
        try_raise_seg_corrupt(l.index, l.generation, &msg)?;
    }
    Ok(l.first + pg_idx)
}
fn live_read_byte_at(l: &LivePages<'_>, b: u64, blk: u32, buf: i32) -> Result<u8, SiftError> {
    let info = buf_page_info(buf);
    let off = payload_off(b);
    if off >= info.used as usize {
        let msg = format!("Liveness byte {b} lies past the written bytes of block {blk}.");
        try_raise_seg_corrupt(l.index, l.generation, &msg)?;
    }
    Ok({ info.pinned_bytes()[SIFT_PAGE_DATA_OFFSET + off] })
}
fn live_ensure_buf(l: &LivePages<'_>, b: u64, slot: &mut i32, lock_share: bool) -> Result<u32, SiftError> {
    let blk = live_blk_for_byte(l, b)?;
    if *slot == INVALID_BUFFER || buf_page_info(*slot).blk != blk {
        if *slot != INVALID_BUFFER {
            unsafe {
                if lock_share {
                    UnlockReleaseBuffer(*slot);
                } else {
                    ReleaseBuffer(*slot);
                }
            }
            *slot = INVALID_BUFFER;
        }
        let nb = if lock_share {
            try_read_checked_buf(l.index, blk, PG_BUF_SHARE, SIFT_PT_LIVE, l.generation)?
        } else {
            try_read_buf(l.index, blk, 0, 0)?
        };
        *slot = nb.into_buffer();
    }
    Ok(blk)
}
pub(crate) fn live_byte_rs(l: &LivePages<'_>, b: u64, buf: &mut i32) -> Result<u8, SiftError> {
    let blk = live_ensure_buf(l, b, buf, true)?;
    live_read_byte_at(l, b, blk, *buf)
}
pub(crate) fn live_byte_kept_rs(l: &LivePages<'_>, b: u64, pin: &mut i32) -> Result<u8, SiftError> {
    let blk = live_ensure_buf(l, b, pin, false)?;
    try_lock_buf(*pin, PG_BUF_SHARE)?;
    let res =
        try_check_page(l.index, *pin, SIFT_PT_LIVE, l.generation).and_then(|()| live_read_byte_at(l, b, blk, *pin));
    crate::store::host::unlock_buffer(*pin);
    res
}
#[derive(Copy, Clone, Debug)]
pub struct LivePages<'a> {
    pub(super) index: &'a sift_abi::HostRel,
    pub(super) generation: u64,
    pub(super) first: u32,
    pub(super) npages: u32,
    pub(crate) nsb: u32,
    pub(super) nbits: u64,
}
impl<'a> crate::seg::segment::Segment<'a> {
    pub(crate) fn live_pages(&self) -> LivePages<'_> {
        let live = self.state().live.get();
        LivePages::from_index(unsafe { &*self.index }, &live)
    }
}
impl<'a> LivePages<'a> {
    /// # Safety
    /// The segment's index stays open for the duration of the bridge borrow.
    pub(crate) fn open(l: &'a CSiftLiveBridge) -> Self {
        Self::from_index(unsafe { &*l.index }, l)
    }
    pub fn from_index(index: &'a sift_abi::HostRel, l: &CSiftLiveBridge) -> Self {
        Self { index, generation: l.generation, first: l.first, npages: l.npages, nsb: l.nsb, nbits: l.nbits }
    }
}
impl LiveRun for LivePages<'_> {
    fn npages(&self) -> u32 {
        self.npages
    }
    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let (mut b, mut dst) = (off, dst);
        while !dst.is_empty() {
            let n = dst.len().min(SIFT_PAGE_PAYLOAD - payload_off(b));
            let (part, rest) = dst.split_at_mut(n);
            live_page_read(self, b, part)?;
            (b, dst) = (b + n as u64, rest);
        }
        Ok(())
    }
    fn written(&mut self) -> Result<u64, SiftError> {
        live_written_bytes_rs(self)
    }
    fn corrupt(&self, detail: String) -> SiftError {
        try_raise_seg_corrupt(self.index, self.generation, &detail)
            .err()
            .unwrap_or_else(|| crate::common::corrupt_err(detail))
    }
}
fn live_page_read(l: &LivePages<'_>, b: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    let mut buf = INVALID_BUFFER;
    let res = live_byte_rs(l, b, &mut buf);
    let guard = LockedBuf::new(buf);
    res?;
    let info = buf_page_info(buf);
    let (off, end) = (payload_off(b), b + dst.len() as u64);
    if off + dst.len() > info.used as usize {
        let blk = info.blk;
        drop(guard);
        let msg = format!("Liveness bytes {b}..{end} lie past the written bytes of block {blk}.");
        return try_raise_seg_corrupt(l.index, l.generation, &msg);
    }
    {
        dst.copy_from_slice(&info.pinned_bytes()[SIFT_PAGE_DATA_OFFSET + off..][..dst.len()]);
    }
    Ok(())
}
pub(crate) struct LiveEdit {
    pub(crate) x: CSiftXlog,
    pub(crate) pg: [u32; MAX_GENERIC_XLOG_PAGES],
}
impl LiveEdit {
    pub(crate) fn begin(l: &LivePages<'_>, lo: u64, hi: u64, header: bool) -> Result<Self, SiftError> {
        let first = payload_page(lo);
        let last = payload_page(hi);
        if last >= l.npages {
            let msg = format!("Liveness byte {hi} lies past {} LIVE pages.", l.npages);
            try_raise_seg_corrupt(l.index, l.generation, &msg)?;
        }
        let need = (last - first + 1) as usize + usize::from(header && first > 0);
        if need > MAX_GENERIC_XLOG_PAGES {
            let msg = format!(
                "sift: the documents of one block group span more than {} LIVE pages",
                MAX_GENERIC_XLOG_PAGES - 1
            );
            let hint = "Run sift.merge() on the index to rewrite the segment without its dead documents.";
            try_raise_ereport(PG_ELEVEL_ERROR, PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, &msg, None, Some(hint))?;
        }
        let mut pg = [0u32; MAX_GENERIC_XLOG_PAGES];
        let mut n = 0usize;
        if header && first > 0 {
            pg[n] = 0;
            n += 1;
        }
        for p in first..=last {
            pg[n] = p;
            n += 1;
        }
        let mut x = try_xlog_start(l.index)?;
        let abort_all = |x: &mut CSiftXlog| -> Result<(), SiftError> {
            let res = try_xlog_abort(x);
            for i in 0..x.n.max(0) as usize {
                unsafe { UnlockReleaseBuffer(x.buf[i]) };
            }
            res
        };
        for &pno in &pg[..n] {
            let buf = match try_read_checked_buf(l.index, l.first + pno, PG_BUF_EXCL, SIFT_PT_LIVE, l.generation) {
                Ok(v) => v.into_buffer(),
                Err(e) => {
                    let ab = abort_all(&mut x);
                    return Err::<(), _>(e).and(ab).map(|()| Self { x, pg });
                }
            };
            if let Err(e) = try_xlog_register(&mut x, buf, 0) {
                unsafe { UnlockReleaseBuffer(buf) };
                let ab = abort_all(&mut x);
                return Err::<(), _>(e).and(ab).map(|()| Self { x, pg });
            }
        }
        Ok(Self { x, pg })
    }
    /// The payload of the registered page from byte `b` on; empty for a page that is not registered.
    pub(crate) fn at(&mut self, b: u64) -> &mut [u8] {
        let n = self.x.n.max(0) as usize;
        match self.pg[..n].iter().position(|&page| page == payload_page(b)) {
            // SAFETY: the record holds a working copy of each registered page until it ends.
            Some(i) => unsafe {
                &mut (&mut *self.x.page[i].cast::<sift_abi::bytes::PageBytes>())[SIFT_PAGE_DATA_OFFSET..]
                    [payload_off(b)..SIFT_PAGE_PAYLOAD]
            },
            None => &mut [],
        }
    }
    pub(crate) fn end(mut self, changed: bool) -> Result<(), SiftError> {
        let res = if changed { try_xlog_finish(&mut self.x) } else { try_xlog_abort(&mut self.x) };
        for i in 0..self.x.n.max(0) as usize {
            unsafe { UnlockReleaseBuffer(self.x.buf[i]) };
        }
        res
    }
}
pub(crate) fn live_clear_rs(
    l: &LivePages<'_>,
    dirty: u64,
    mask: u8,
    bit0: u64,
    bits: &[u64],
    dead: Option<&CSiftLive2Dead>,
) -> Result<(), SiftError> {
    unsafe {
        let fused = payload_page(dirty) == 0;
        if !fused {
            let mut e = LiveEdit::begin(l, dirty, dirty, false)?;
            let at = &mut e.at(dirty)[0];
            let already = (*at & mask) != 0;
            *at |= mask;
            e.end(!already)?;
        }
        let lo = (bit0 + bits[0]) / 8;
        let hi = (bit0 + bits[bits.len() - 1]) / 8;
        let mut e = LiveEdit::begin(l, lo, hi, true)?;
        if fused {
            e.at(dirty)[0] |= mask;
        }
        for &bit in bits {
            let pos = bit0 + bit;
            e.at(pos / 8)[0] &= !(1u8 << (pos % 8));
        }
        let h0 = e.at(0);
        let nd = sift_abi::bytes::u32_at(h0, 4) + bits.len() as u32;
        h0[4..8].copy_from_slice(&nd.to_ne_bytes());
        if let Some(d) = dead {
            let h = &mut *(h0.as_mut_ptr().cast::<SiftLive2HeaderDataC>());
            h.dead_dl += d.dl;
            let hdr_sz = size_of::<SiftLive2HeaderDataC>();
            if region_dirty_start(h) != hdr_sz as u64 {
                let fp = &mut h0[hdr_sz..];
                for (f, &fdl) in d.fdl.iter().enumerate().take(SIFT_MAX_FIELDS) {
                    let cur = sift_abi::bytes::u64_at(fp, f * 8);
                    fp[f * 8..f * 8 + 8].copy_from_slice(&(cur + fdl).to_ne_bytes());
                }
            }
        }
        e.end(true)
    }
}
pub(crate) struct LiveEmit {
    pub(crate) wt: *mut sift_abi::HostWriteTarget,
    pub(crate) generation: u64,
    pub(crate) first: u32,
    pub(crate) next: u32,
    pub(crate) used: usize,
    pub(crate) page: Box<[u8; SIFT_BLCKSZ]>,
}
impl LiveEmit {
    pub(crate) fn flush(&mut self) -> Result<(), SiftError> {
        page_set_used(&mut self.page[..], self.used);
        let blk = self.first + self.next;
        self.next += 1;
        self.used = 0;
        pg_leaf!(StoreLock; n0: 8, p0: self.wt, n1: blk, p1: self.page.as_mut_ptr()).try_call()
    }
    pub(crate) fn emit(&mut self, mut data: &[u8]) -> Result<(), SiftError> {
        while !data.is_empty() {
            if self.used == 0 {
                page_init(&mut self.page, SIFT_PT_LIVE as u16, self.generation, 0);
            }
            let n = data.len().min(SIFT_PAGE_PAYLOAD - self.used);
            let off = SIFT_PAGE_DATA_OFFSET + self.used;
            self.page[off..off + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
            if self.used == SIFT_PAGE_PAYLOAD {
                self.flush()?;
            }
        }
        Ok(())
    }
    pub(crate) fn emit_zeros(&mut self, mut len: u64) -> Result<(), SiftError> {
        const EMPTY_LIVE_BITMAP: [u8; 256] = [0; 256];
        while len > 0 {
            let n = (len as usize).min(EMPTY_LIVE_BITMAP.len());
            self.emit(&EMPTY_LIVE_BITMAP[..n])?;
            len -= n as u64;
        }
        Ok(())
    }
}
pub(crate) fn live_written_bytes_rs(l: &LivePages<'_>) -> Result<u64, SiftError> {
    if l.npages == 0 {
        return Ok(0);
    }
    let page = try_read_checked_buf(l.index, l.first + l.npages - 1, PG_BUF_SHARE, SIFT_PT_LIVE, l.generation)?;
    let used = buf_page_info(page.buf).used;
    Ok(payload_bytes(l.npages - 1) + u64::from(used))
}
pub(crate) fn live2_changed_pages_rs(
    l: &LivePages<'_>,
    lo: u64,
    hi: u64,
    src: &[u8],
    changed: &mut [bool],
) -> Result<(), SiftError> {
    let mut pages = *l;
    let mut cur = [0u8; SIFT_PAGE_PAYLOAD];
    let p0 = payload_page(lo);
    let mut b = lo;
    loop {
        if b >= hi {
            break;
        }
        let n = ((hi - b) as usize).min(SIFT_PAGE_PAYLOAD - payload_off(b));
        pages.read(b, &mut cur[..n])?;
        let s_off = (b - lo) as usize;
        changed[(payload_page(b) - p0) as usize] = cur[..n] != src[s_off..s_off + n];
        b += n as u64;
    }
    Ok(())
}
pub(crate) fn live2_copy_into_edit(e: &mut LiveEdit, lo: u64, src: &[u8]) {
    let (end, mut at) = (lo + src.len() as u64, lo);
    loop {
        if at >= end {
            break;
        }
        let n = ((end - at) as usize).min(SIFT_PAGE_PAYLOAD - payload_off(at));
        let s_off = (at - lo) as usize;
        e.at(at)[..n].copy_from_slice(&src[s_off..s_off + n]);
        at += n as u64;
    }
}
pub(crate) fn live2_write_run_rs(
    l: &LivePages<'_>,
    lo: u64,
    hi: u64,
    src: &[u8],
    first: u32,
    last: u32,
    tail: bool,
) -> Result<(), SiftError> {
    let b0 = lo.max(payload_bytes(first));
    let end = hi.min(payload_bytes(last + 1));
    let mut e = LiveEdit::begin(l, b0, end - 1, tail)?;
    let s0 = (b0 - lo) as usize;
    let s1 = (end - lo) as usize;
    live2_copy_into_edit(&mut e, b0, &src[s0..s1]);
    if tail {
        unsafe {
            let h = &mut *(e.at(0).as_mut_ptr().cast::<SiftLive2HeaderDataC>());
            h.tbl_ndead = h.ndead;
        }
    }
    e.end(true)
}
/* ---- Direct C-ABI exports (`src/core/f1/page.h`) ---- */
/// [`seg_read_header_used_rs`] for a caller that raises.
///
/// # Safety
/// The caller runs where PostgreSQL may raise.
pub fn sift_seg_read_header<'a>(index: &sift_abi::HostRel, entry: &CSiftSegEntry, cx: McxtRef<'a>) -> &'a mut [u8] {
    crate::common::rel_result_out(Some(index), Default::default(), |out| {
        *out = seg_read_header_used_rs(index, entry, cx)?;
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_mark_dirty(index: *mut sift_abi::HostRel, entry: *mut CSiftSegEntry) {
    unsafe {
        let e = &mut *entry;
        if (e.flags & SIFT_SEG_DIRTY) != 0 {
            return;
        }
        let generation = e.generation;
        pg_result(index, || {
            update_dir(&*index, 0, |dir| dir.generation_mut(generation).for_each(|s| s.flags |= SIFT_SEG_DIRTY))
        });
        e.flags |= SIFT_SEG_DIRTY;
    }
}
fn fill_live_page(page: &mut [u8; SIFT_BLCKSZ], i: u32, generation: u64, nsb: u32, nbits: u64) {
    page_init(page, SIFT_PT_LIVE as u16, generation, 0);
    let used = fill_rank_page(i, nsb, nbits, &mut page[SIFT_PAGE_DATA_OFFSET..][..SIFT_PAGE_PAYLOAD]);
    page_set_used(page, used as usize);
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_write(
    wt: *mut sift_abi::HostWriteTarget,
    generation: u64,
    nsb: u32,
    nbits: u64,
    first: *mut u32,
    npages: *mut u32,
) {
    unsafe {
        let np = payload_pages(live_total_bytes_of(nsb, nbits));
        *npages = np;
        pg_global::result(|| {
            let fst = pg_leaf!(StoreLock; n0: 5, p0: wt, n2: np).try_run()?.n1;
            *first = fst;
            let mut page = [0; SIFT_BLCKSZ];
            for i in 0..np {
                fill_live_page(&mut page, i, generation, nsb, nbits);
                pg_leaf!(StoreLock; n0: 8, p0: wt, n1: fst + i, p1: page.as_mut_ptr()).try_call()?;
            }
            Ok(())
        });
    }
}
