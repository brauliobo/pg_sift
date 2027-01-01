use super::bitmap_api::{gr_seek, ls_seek};
use super::blob::sift_w_for;
use super::cursor::{cur_ended, cur_found, gallop_tid};
use super::cursor_ops::PostingCursorRef;
use super::{
    EfBlock, SIFT_F_POFF64, SIFT_F_TF, SIFT_GROUP_SHIFT, SIFT_GROUPED, SIFT_LIST, SIFT_LIST_BLOCK, SIFT_LIST_OB_MAX,
    SIFT_LIST_SLICE, SiftCur, active_kernels, tid_blk, tid_gid, tid_off,
};
use crate::posting::PostingSlice;
use core::ffi::{CStr, c_int};
use sift_abi::heap::{heapify, sift_down};
use sift_abi::varint::get_varint_upto;
use sift_bm25::bitmap::ffi_wrap::bitmap_err_cstr;
use sift_pg_core::bm25::simd::SiftGrp;
impl super::SiftCurLs<'_> {
    fn new(n: u32, ob: u32, w: u32) -> Self {
        Self {
            tids: Default::default(),
            data: Default::default(),
            restarts: Default::default(),
            post_off: 0,
            prev: 0,
            lim: 1u64 << (32 + ob),
            n,
            i: 0,
            bi: 0,
            bn: 0,
            w,
            ob,
            cb: EfBlock::default(),
            cstart: 0,
            ck: 0,
            cw: 0,
            cpos: 0,
            blk: [0; SIFT_LIST_BLOCK],
        }
    }
    fn block(&self, data: &[u8], at: usize, prev: u64, i: u32) -> Result<EfBlock, &'static CStr> {
        EfBlock::read(data, at, prev, self.n - i, self.lim).map_err(|e| bitmap_err_cstr(&e))
    }
    pub(super) fn position(&mut self, at: usize, prev: u64, rank: u32) {
        self.prev = prev;
        self.i = rank;
        self.bi = rank;
        self.cstart = rank;
        self.bn = 0;
        self.ck = 0;
        self.cb = EfBlock::default();
        self.cb.end = at;
    }
    pub(super) fn restart(&mut self, target: u32) -> Result<(), sift_host::SiftError> {
        let key = (u64::from(target) << SIFT_GROUP_SHIFT) << self.ob;
        let plan = sift_bm25::posting::tf::list_restart_seek_plan(&self.restarts, key, self.i, self.data.len() as u64);
        let Ok(place) = plan else {
            return Err(sift_host::SiftError::corrupt_index(format!(
                "sift: term blob at {} does not match its dictionary entry",
                self.post_off
            )));
        };
        if let Some((off, prev, rank)) = place {
            self.position(off as usize, prev, rank);
        }
        Ok(())
    }
}
unsafe fn ef_rank(b: EfBlock, bytes: &[u8], h: u64) -> (u32, u64) {
    unsafe {
        let (_, highs) = b.streams(bytes);
        let mut pos = 0u64;
        let ones = (active_kernels().ef_rank)(highs.as_ptr(), highs.as_ptr_range().end, h, &mut pos);
        let nbits_total = 64 * (highs.len() as u64).div_ceil(8);
        let k = if pos == nbits_total || ones > u64::from(b.count) { b.count } else { ones as u32 };
        (k, pos)
    }
}
fn ls_slice(ls: &mut super::SiftCurLs<'_>, bytes: &[u8], target: u32) -> Result<(), &'static CStr> {
    unsafe {
        let (b, mut k, mut pos) = (ls.cb, ls.ck, ls.cpos);
        let tk = (u64::from(target) << SIFT_GROUP_SHIFT) << ls.ob;
        if tk > b.first_key + (1u64 << b.low_bits) && (k == 0 || tid_gid(ls.blk[(ls.bn - 1) as usize]) < target) {
            let (rk, rp) = ef_rank(b, bytes, (tk - b.first_key) >> b.low_bits);
            if rk > k {
                k = rk;
                pos = rp;
            }
        }
        ls.bi = ls.cstart + k;
        let take = ls.cw.min(b.count - k);
        let mut slots = ls.blk.iter_mut();
        ls.cpos = b
            .decode_slice(bytes, ls.ob, k, pos, take, |tid| {
                if let Some(slot) = slots.next() {
                    *slot = tid;
                }
            })
            .map_err(|e| bitmap_err_cstr(&e))?;
        ls.bn = (SIFT_LIST_BLOCK - slots.len()) as u32;
        ls.ck = k + ls.bn;
        if ls.cw < SIFT_LIST_BLOCK as u32 {
            ls.cw *= 2;
        }
    }
    Ok(())
}
/// Where the bytes of a LIST are: pinned by the cursor itself, or the spans that a stream holds.
pub(super) trait ListBytes<'s>: Copy {
    fn of<'a>(self, pinned: &'a [u8]) -> &'a [u8]
    where
        's: 'a;
}
#[derive(Clone, Copy)]
pub(super) struct CursorBytes;
impl<'s> ListBytes<'s> for CursorBytes {
    #[inline]
    fn of<'a>(self, pinned: &'a [u8]) -> &'a [u8]
    where
        's: 'a,
    {
        pinned
    }
}
impl<'s> ListBytes<'s> for &'s [u8] {
    #[inline]
    fn of<'a>(self, _: &'a [u8]) -> &'a [u8]
    where
        's: 'a,
    {
        self
    }
}
/// The postings at hand from posting `i` on, none after the last one. Skips blocks that end before `target`.
fn ls_window<'a, 's>(
    ls: &'a mut super::SiftCurLs<'_>,
    bytes: impl ListBytes<'s>,
    i: &mut u32,
    target: u32,
) -> Result<&'a [u64], &'static CStr> {
    if *i >= ls.n {
        return Ok(&[]);
    }
    if !ls.tids.is_empty() {
        return Ok(&ls.tids[*i as usize..]);
    }
    let data = bytes.of(ls.data.get());
    while *i >= ls.bi + ls.bn {
        let mut start = ls.bi + ls.bn;
        if ls.ck < ls.cb.count {
            start = ls.cstart + ls.ck;
        } else if start >= ls.n {
            return Ok(&[]);
        } else {
            ls.cb = ls.block(data, ls.cb.end, ls.prev, start)?;
            ls.prev = ls.cb.last_key();
            ls.cstart = start;
            ls.ck = 0;
            ls.cpos = 0;
            ls.cw = SIFT_LIST_SLICE;
        }
        let last_gid = ls.cb.last_key() >> (ls.ob + SIFT_GROUP_SHIFT);
        if *i <= start && last_gid < u64::from(target) {
            ls.ck = ls.cb.count;
            ls.bi = ls.cstart + ls.cb.count;
            ls.bn = 0;
            *i = ls.bi;
            if *i >= ls.n {
                return Ok(&[]);
            }
            continue;
        }
        ls_slice(ls, data, target)?;
        if *i < ls.bi {
            *i = ls.bi;
        }
    }
    Ok(&ls.blk[(*i - ls.bi) as usize..ls.bn as usize])
}
impl SiftCur<'_> {
    pub(super) fn init_list(&mut self, n: u32, ob: u32, w: u32) {
        self.reset();
        self.seek = Some(ls_seek);
        self.u.ls = super::SiftCurLs::new(n, ob, w);
    }
    pub(super) unsafe fn seek_list(&mut self, target: u32) -> Result<bool, sift_host::SiftError> {
        if self.state == 2 {
            return Ok(false);
        }
        if self.state == 1 && self.g.gid >= target {
            return Ok(true);
        }
        unsafe {
            let mut slot = core::mem::take(&mut self.stream);
            if let Some(stream) = slot.get_mut() {
                let found = stream.seek_list(self, target);
                self.stream = slot;
                return found;
            }
            if !self.u.ls.restarts.is_empty() {
                self.u.ls.restart(target)?;
            }
            sift_rs_ls_seek(self, CursorBytes, target).map_err(super::cursor_ops::damage)
        }
    }
}
pub(super) unsafe fn sift_rs_ls_seek<'s>(
    c: &mut SiftCur<'_>,
    bytes: impl ListBytes<'s>,
    target: u32,
) -> Result<bool, &'static CStr> {
    unsafe {
        let ls = &mut c.u.ls;
        let mut i = ls.i;
        if !ls.tids.is_empty() {
            i = gallop_tid(&ls.tids[..], i, target);
        }
        let gid = loop {
            let window = ls_window(ls, bytes, &mut i, target)?;
            let Some(&last) = window.last() else { return Ok(cur_ended(c)) };
            if tid_gid(last) >= target {
                let at = window.partition_point(|&tid| tid_gid(tid) < target);
                i += at as u32;
                break tid_gid(window[at]);
            }
            i += window.len() as u32;
        };
        let base = i;
        let dst = c.buf.bytes();
        let w = ls.w;
        let mut b = sift_bm25::bitmap::ffi_wrap::GroupBuilder::new(w as usize, super::chunk::mask_writer(dst))?;
        'group: loop {
            let window = ls_window(ls, bytes, &mut i, target)?;
            if window.is_empty() {
                break;
            }
            let mut taken = 0;
            for &tid in window {
                if tid_gid(tid) != gid {
                    i += taken;
                    break 'group;
                }
                let pg = tid_blk(tid) & (crate::seg_abi::SIFT_SB_PAGES as u32 - 1);
                b.add(pg, tid_off(tid) - 1)?;
                taken += 1;
            }
            i += taken;
        }
        let pages = b.finish();
        let buf = dst.as_ptr().cast();
        ls.i = i;
        Ok(cur_found(c, SiftGrp { gid, w, base, n: i - base, pages, off: buf }))
    }
}
pub(super) unsafe fn sift_rs_cur_gids(c: &SiftCur<'_>, capacity: usize) -> Result<Vec<u32>, &'static CStr> {
    unsafe {
        let ls = &c.u.ls;
        let mut groups = Vec::with_capacity(capacity);
        let mut push = |tid| {
            let gid = tid_gid(tid);
            if groups.last() != Some(&gid) {
                groups.push(gid);
            }
        };
        if !ls.tids.is_empty() {
            ls.tids.iter().copied().for_each(push);
        } else {
            let (mut at, mut prev) = (ls.cb.end, ls.prev);
            for i in (0..ls.n).step_by(SIFT_LIST_BLOCK) {
                let b = ls.block(&ls.data, at, prev, i)?;
                b.decode_slice(&ls.data, ls.ob, 0, 0, b.count, &mut push).map_err(|e| bitmap_err_cstr(&e))?;
                at = b.end;
                prev = b.last_key();
            }
        }
        Ok(groups)
    }
}

fn list_extent(ls: &super::SiftCurLs<'_>) -> Result<(u64, u64, usize), &'static CStr> {
    let (mut first, mut prev, mut at) = (0, ls.prev, ls.cb.end);
    for i in (0..ls.n).step_by(SIFT_LIST_BLOCK) {
        let block = ls.block(&ls.data, at, prev, i)?;
        if i == 0 {
            first = block.first_key;
        }
        prev = block.last_key();
        at = block.end;
    }
    Ok((first, prev, at))
}

pub(super) unsafe fn sift_rs_cur_gid_span(c: &SiftCur<'_>) -> Result<(u32, u32), &'static CStr> {
    unsafe {
        let ls = &c.u.ls;
        if !ls.tids.is_empty() {
            let ts = &ls.tids;
            return Ok((tid_gid(ts[0]), tid_gid(ts[ts.len() - 1])));
        }
        let (first, last, _) = list_extent(ls)?;
        let gid = |key: u64| (key >> (ls.ob + SIFT_GROUP_SHIFT)) as u32;
        Ok((gid(first), gid(last)))
    }
}
/// # Safety
/// `SIFT_KERN_PAD` bytes past `blob_sl` are readable: the kernels read group rows in place.
pub(super) unsafe fn sift_rs_cur_grouped_init<'p>(c: &mut SiftCur<'p>, blob_sl: &'p [u8]) -> Result<(), &'static CStr> {
    let len = blob_sl.len();
    let b0 = blob_sl[0];
    let wtf = ((b0 >> 4) & SIFT_F_TF) != 0;
    let p64 = ((b0 >> 4) & SIFT_F_POFF64) != 0;
    let n = sift_abi::bytes::u32_at(blob_sl, 4);
    let ng = sift_abi::bytes::u32_at(blob_sl, 8);
    let tables = sift_bm25::bitmap::grouped_table_bytes(ng, p64);
    if ng > n {
        return Err(c"GROUPED group count is out of range");
    }
    if tables > len {
        return Err(c"GROUPED tables overrun the blob");
    }
    let layout = sift_bm25::bitmap::GroupedTableLayout::new(ng, p64);
    let plen = layout.read_poff(blob_sl, ng as usize);
    if plen > (len - tables) as u64
        || (wtf && len - tables - (plen as usize) < 9 * ng as usize + (n as usize).div_ceil(2))
    {
        return Err(c"GROUPED payload overruns the blob");
    }
    if layout.read_poff(blob_sl, 0) != 0 || layout.base(blob_sl, 0) != 0 || layout.base(blob_sl, ng as usize) != n {
        return Err(c"GROUPED offsets do not start at zero and end at the count");
    }
    c.reset();
    c.seek = Some(gr_seek);
    c.cur_kind = 1;
    c.u.gr = super::SiftCurGr { blob: PostingSlice::new(blob_sl), ng, total: n, plen, wide: p64, ..Default::default() };
    if wtf {
        let tail = &blob_sl[tables + plen as usize..];
        c.ub = PostingSlice::new(&tail[..ng as usize]);
        c.tf = PostingSlice::new(&tail[9 * ng as usize..][..(n as usize).div_ceil(2)]);
    }
    Ok(())
}
/// # Safety
/// `SIFT_KERN_PAD` bytes past `blob_sl` are readable: the kernels read group rows in place.
pub(super) unsafe fn sift_rs_cur_blob_init<'p>(c: &mut SiftCur<'p>, blob_sl: &'p [u8]) -> Result<(), &'static CStr> {
    unsafe {
        let len = blob_sl.len();
        if len < 3 {
            return Err(c"blob header is invalid");
        }
        let b0 = blob_sl[0];
        if ((b0 >> 4) & !(SIFT_F_TF | SIFT_F_POFF64)) != 0 {
            return Err(c"blob header is invalid");
        }
        let wtf = ((b0 >> 4) & SIFT_F_TF) != 0;
        let kind = c_int::from(b0 & 15);
        if kind == SIFT_LIST {
            if ((b0 >> 4) & SIFT_F_POFF64) != 0 {
                return Err(c"blob header is invalid");
            }
            let ob = u32::from(blob_sl[1]);
            if ob > SIFT_LIST_OB_MAX {
                return Err(c"LIST offset bits out of range");
            }
            let Some((nn, used)) = get_varint_upto(&blob_sl[2..], 56) else {
                return Err(c"LIST header overruns the blob");
            };
            let mut data = &blob_sl[2 + used..];
            if nn > u64::from(u32::MAX) || (wtf && data.is_empty()) {
                return Err(c"LIST header overruns the blob");
            }
            let n = nn as u32;
            c.init_list(n, ob, sift_w_for(1u32 << ob));
            if wtf {
                c.ub1 = u32::from(data[0]);
                data = &data[1..];
            }
            c.u.ls.data = PostingSlice::new(blob_sl);
            c.u.ls.cb.end = blob_sl.len() - data.len();
            if wtf {
                let (_, _, at) = list_extent(&c.u.ls)?;
                if blob_sl.len() - at < (n as usize).div_ceil(2) {
                    return Err(c"LIST tf stream overruns the blob");
                }
                c.tf = PostingSlice::new(&blob_sl[at..][..(n as usize).div_ceil(2)]);
            }
            return Ok(());
        }
        if kind != SIFT_GROUPED {
            return Err(c"blob kind is unknown");
        }
        if len < 12 {
            return Err(c"GROUPED header overruns the blob");
        }
        sift_rs_cur_grouped_init(c, blob_sl)
    }
}
pub(super) fn sift_rs_cur_tids_init<'p>(c: &mut SiftCur<'p>, tids: &'p [u64]) {
    let maxoff = tids.iter().copied().map(tid_off).max().unwrap_or(1);
    c.init_list(tids.len() as u32, 0, sift_w_for(maxoff));
    c.u.ls.tids = PostingSlice::new(tids);
}
#[inline]
fn or_cur_gid(k: &SiftCur<'_>) -> i64 {
    match k.state {
        1 => i64::from(k.g.gid),
        0 => -1,
        _ => i64::MAX,
    }
}
fn or_cur_before(a: &PostingCursorRef<'_>, b: &PostingCursorRef<'_>) -> bool {
    unsafe { or_cur_gid(a.read()) < or_cur_gid(b.read()) }
}
pub(super) fn sift_rs_or_sift_down(heap: &mut [PostingCursorRef<'_>], i: usize) {
    sift_down(heap, i, or_cur_before);
}
pub(super) unsafe fn sift_rs_or_heap_build(op: &mut super::SiftCurOp<'_>) -> usize {
    op.heap.clear();
    for kid in op.kids.entries() {
        if unsafe { kid.read().state } != 2 {
            unsafe { op.heap.push(kid.0) };
        }
    }
    let heap = op.heap.entries_mut();
    heapify(heap, or_cur_before);
    heap.len()
}
pub unsafe fn sift_rs_or_merge_at(c: &mut SiftCur<'_>, mg: u32, hlen: c_int) {
    unsafe {
        let c = &mut *c;
        let hlen_u = hlen.max(0) as usize;
        let kids = &c.u.op.heap.entries()[..hlen_u];
        let mut acc: Option<SiftGrp> = None;
        let mut nb = 0usize;
        let mut stk = [0usize; 40];
        let (mut nstk, mut i) = (0usize, 0usize);
        loop {
            if i < hlen_u {
                let k = kids[i].read();
                if k.state == 1 && k.g.gid == mg {
                    acc = Some(if let Some(prev) = acc {
                        c.buf.combine(nb, &prev, &k.g, &mut c.g, super::cursor_ops::Combine::Or);
                        nb += 1;
                        c.g
                    } else {
                        k.g
                    });
                    if 2 * i + 2 < hlen_u {
                        stk[nstk] = 2 * i + 2;
                        nstk += 1;
                    }
                    i = 2 * i + 1;
                    continue;
                }
            }
            if nstk != 0 {
                nstk -= 1;
                i = stk[nstk];
            } else {
                break;
            }
        }
        if let Some(group) = acc {
            c.g = group;
        }
        c.state = 1;
    }
}
