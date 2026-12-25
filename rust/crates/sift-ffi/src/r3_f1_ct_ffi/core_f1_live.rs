//! Format 1 segment header read and liveness (v1 + v2) host orchestration,
//! replacing `src/host_pg/f1_live_bridge.c` for PostgreSQL (`host-pg`).

pub(super) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{CStr, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::align::align8_u64;
    pub(crate) use sift_abi::format::SIFT_PAGE_PAYLOAD;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::live::SIFT_LIVE2_BOUNDS_MAGIC;

    pub(crate) use crate::am_table_ffi::f1_live::{
        SiftLive2BoundsHdrC, SiftLive2HeaderDataC, SiftSegEntryC, dir_clear_order_rs,
        live_bits_unpack_rs, live_check_rs, live_fill_page_rs, live2_bounds_cap_rs,
        live2_bounds_hdr_check_rs, live2_header_check_rs, live2_region_check_rs,
    };
    pub(crate) use crate::bm25_engine::bmw128::sift_live2_bounds_checksum;
    pub(crate) use crate::c_host::{sift_host_alloc, sift_host_free};
    pub(crate) use crate::r3_core_ffi::pg_rs_call;
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_store_ops::{
        CSiftDirChange, CSiftDirSnapshot, dir_update_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::f1_host::{
        CSiftXlog, LockBuffer, MAX_GENERIC_XLOG_PAGES, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, ReleaseBuffer, SIFT_PT_LIVE, SIFT_PT_SEGHEADER,
        SiftF1PgArgs, UnlockReleaseBuffer, buf_page_info, check_page_rs, page_init_img,
        page_set_used, pg_op, raise_ereport, raise_seg_corrupt, read_buf_op, sift_spool_close,
        sift_spool_len, xlog_abort, xlog_finish, xlog_register, xlog_start,
    };
    pub(crate) use crate::r3_f1_ct_ffi::{
        CSiftExtent, CSiftSegEntry, SIFT_BLCKSZ, SIFT_MAX_EXTENTS, SIFT_PAGE_DATA_OFFSET,
    };
}
#[allow(unused_imports)]
use self::prelude::*;

#[allow(unused_imports)]
pub(crate) use super::core_f1_live2::{
    sift_live_bits, sift_live_byte, sift_live_byte_kept, sift_live_check, sift_live_clear,
    sift_live_copy, sift_live_dirty, sift_live_ndead, sift_live2_bounds_header,
    sift_live2_bounds_read, sift_live2_clear, sift_live2_dead, sift_live2_dead_all,
    sift_live2_dead_fields, sift_live2_dirty, sift_live2_header, sift_live2_region,
    sift_live2_set_bounds, sift_live2_set_dead, sift_live2_write,
};

pub(super) const SIFT_SEG_DIRTY: u16 = 0x0001;
pub(super) const SIFT_SEGHEADER_EXTENTS_OFF: usize = 132;
pub(super) const SIFT_MAX_FIELDS: usize = sift_bm25::SIFT_MAX_FIELDS;
pub(super) const SIFT_BLKS_PER_SB: usize = if cfg!(feature = "sb-shift-3") { 8 } else { 16 };
pub(super) const SIFT_LIVE2_BOUND_ENTRY_SIZE: usize = (16 + SIFT_BLKS_PER_SB + 7) & !7;

/// C-ABI `SiftLive` (40 bytes, `src/core/f1/live/live.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLiveBridge {
    pub index: *mut c_void,
    pub generation: u64,
    pub first: u32,
    pub npages: u32,
    pub nsb: u32,
    pub _pad: u32,
    pub nbits: u64,
}
pub(super) const _: () = assert!(size_of::<CSiftLiveBridge>() == 40);

/// C-ABI `SiftLive2Dead` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLive2Dead {
    pub dl: u64,
    pub fdl: [u64; SIFT_MAX_FIELDS],
}
pub(super) const _: () = assert!(size_of::<CSiftLive2Dead>() == 120);

/// C-ABI `SiftLive2RegionRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CSiftLive2RegionRef {
    pub(super) after: u32,
    pub(super) _pad: u32,
    pub(super) end: u64,
}
pub(super) const _: () = assert!(size_of::<CSiftLive2RegionRef>() == 16);

#[inline]
pub(super) fn payload_page(b: u64) -> u32 {
    (b / SIFT_PAGE_PAYLOAD as u64) as u32
}

#[inline]
pub(super) fn payload_off(b: u64) -> usize {
    (b % SIFT_PAGE_PAYLOAD as u64) as usize
}

#[inline]
pub(super) fn payload_pages(bytes: u64) -> u32 {
    bytes.div_ceil(SIFT_PAGE_PAYLOAD as u64) as u32
}

#[inline]
pub(super) fn payload_bytes(pages: u32) -> u64 {
    u64::from(pages) * SIFT_PAGE_PAYLOAD as u64
}

#[inline]
pub(super) fn live_start(nsb: u32) -> u64 {
    align8_u64(8 + u64::from(nsb).div_ceil(8))
}

#[inline]
pub(super) fn live2_dirty_start(h: &SiftLive2HeaderDataC) -> u64 {
    h.reg_off
        .wrapping_sub(align8_u64(u64::from(h.nsb).div_ceil(8)))
}

#[inline]
pub(super) fn live2_bytes(h: &SiftLive2HeaderDataC) -> u64 {
    h.tbl_off + u64::from(h.nslots) * 4
}

#[inline]
pub(super) fn live2_bounds_off(h: &SiftLive2HeaderDataC) -> u64 {
    align8_u64(live2_bytes(h))
}

pub(super) fn eb_msg(eb: &SiftErrBuf) -> &str {
    let n = (eb.msg_len as usize).min(eb.msg.len());
    core::str::from_utf8(&eb.msg[..n]).unwrap_or("")
}

pub(crate) fn seg_read_header_used_rs(
    index: *mut c_void,
    entry: &CSiftSegEntry,
    used_out: &mut u32,
    copy_out: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (buf, page) = match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(
        index,
        entry.header_blk,
        0,
        PG_BUF_SHARE,
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let st = check_page_rs(index, buf, SIFT_PT_SEGHEADER, entry.generation, err);
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(buf) };
        return st;
    }
    let used = buf_page_info(buf).used;
    let h = unsafe { page.add(SIFT_PAGE_DATA_OFFSET) };
    let nextents = if (used as usize) >= SIFT_SEGHEADER_EXTENTS_OFF {
        unsafe { ptr::read_unaligned(h.add(128).cast::<u32>()) as usize }
    } else {
        usize::MAX
    };
    if (used as usize) < SIFT_SEGHEADER_EXTENTS_OFF
        || nextents > SIFT_MAX_EXTENTS
        || (used as usize) < SIFT_SEGHEADER_EXTENTS_OFF + nextents * size_of::<CSiftExtent>()
    {
        unsafe { UnlockReleaseBuffer(buf) };
        let msg = format!("Header block {} holds {used} bytes.", entry.header_blk);
        return raise_seg_corrupt(index, entry.generation, &msg, err);
    }
    let copy = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            used as usize,
            8,
            false,
            err,
        )
    }
    .cast::<u8>();
    if copy.is_null() {
        unsafe { UnlockReleaseBuffer(buf) };
        return SiftStatus::ErrOom;
    }
    unsafe {
        ptr::copy_nonoverlapping(h, copy, used as usize);
        UnlockReleaseBuffer(buf);
    }
    *used_out = used;
    *copy_out = copy;
    SiftStatus::Ok
}

fn live_blk_for_byte(l: &CSiftLiveBridge, b: u64, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    let pg_idx = payload_page(b);
    if pg_idx >= l.npages {
        let msg = format!("Liveness byte {b} lies past {} LIVE pages.", l.npages);
        return Err(raise_seg_corrupt(l.index, l.generation, &msg, err));
    }
    Ok(l.first + pg_idx)
}

fn live_read_byte_at(
    l: &CSiftLiveBridge,
    b: u64,
    blk: u32,
    buf: i32,
    out: &mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let info = buf_page_info(buf);
    let off = payload_off(b);
    if off >= info.used as usize {
        let msg = format!("Liveness byte {b} lies past the written bytes of block {blk}.");
        return raise_seg_corrupt(l.index, l.generation, &msg, err);
    }
    *out = unsafe { *info.page.add(SIFT_PAGE_DATA_OFFSET + off) };
    SiftStatus::Ok
}

fn live_ensure_buf(
    l: &CSiftLiveBridge,
    b: u64,
    slot: &mut i32,
    lock_share: bool,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let blk = live_blk_for_byte(l, b, err)?;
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
        let (nb, _) = if lock_share {
            crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
                l.index,
                blk,
                PG_BUF_SHARE,
                SIFT_PT_LIVE,
                l.generation,
                err,
            )?
        } else {
            crate::r3_f1_ct_ffi::f1_host::read_buf_mode(l.index, blk, 0, 0, err)?
        };
        *slot = nb;
    }
    Ok(blk)
}

pub(super) fn live_byte_rs(
    l: &CSiftLiveBridge,
    b: u64,
    buf: &mut i32,
    out: &mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let blk = match live_ensure_buf(l, b, buf, true, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    live_read_byte_at(l, b, blk, *buf, out, err)
}

pub(super) fn live_byte_kept_rs(
    l: &CSiftLiveBridge,
    b: u64,
    pin: &mut i32,
    out: &mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let blk = match live_ensure_buf(l, b, pin, false, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut cond = false;
    crate::r3_core_ffi::st_try!(crate::r3_f1_ct_ffi::f1_host::lock_buf_op(
        *pin,
        PG_BUF_SHARE,
        &mut cond,
        err
    ));
    let st = check_page_rs(l.index, *pin, SIFT_PT_LIVE, l.generation, err);
    if !st.is_ok() {
        unsafe { LockBuffer(*pin, 0) };
        return st;
    }
    let st = live_read_byte_at(l, b, blk, *pin, out, err);
    unsafe { LockBuffer(*pin, 0) };
    st
}

pub(super) fn live_copy_rs(
    l: &CSiftLiveBridge,
    mut b: u64,
    mut len: u64,
    mut out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    while len > 0 {
        let off = payload_off(b);
        let n = (len as usize).min(SIFT_PAGE_PAYLOAD - off);
        let mut buf = INVALID_BUFFER;
        let mut _byte = 0u8;
        let st = live_byte_rs(l, b, &mut buf, &mut _byte, err);
        if !st.is_ok() {
            if buf != INVALID_BUFFER {
                unsafe { UnlockReleaseBuffer(buf) };
            }
            return st;
        }
        let info = buf_page_info(buf);
        if off + n > info.used as usize {
            let bno = info.blk;
            unsafe { UnlockReleaseBuffer(buf) };
            let msg = format!(
                "Liveness bytes {b}..{} lie past the written bytes of block {bno}.",
                b + n as u64
            );
            return raise_seg_corrupt(l.index, l.generation, &msg, err);
        }
        unsafe {
            ptr::copy_nonoverlapping(info.page.add(SIFT_PAGE_DATA_OFFSET + off), out, n);
            UnlockReleaseBuffer(buf);
            out = out.add(n);
        }
        b += n as u64;
        len -= n as u64;
    }
    SiftStatus::Ok
}

pub(super) struct LiveEdit {
    pub(super) x: CSiftXlog,
    pub(super) pg: [u32; MAX_GENERIC_XLOG_PAGES],
}

impl LiveEdit {
    pub(super) fn begin(
        l: &CSiftLiveBridge,
        lo: u64,
        hi: u64,
        header: bool,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        let first = payload_page(lo);
        let last = payload_page(hi);
        if last >= l.npages {
            let msg = format!("Liveness byte {hi} lies past {} LIVE pages.", l.npages);
            return Err(raise_seg_corrupt(l.index, l.generation, &msg, err));
        }
        let need = (last - first + 1) as usize + usize::from(header && first > 0);
        if need > MAX_GENERIC_XLOG_PAGES {
            let msg = format!(
                "sift: the documents of one block group span more than {} LIVE pages",
                MAX_GENERIC_XLOG_PAGES - 1
            );
            let hint =
                "Run sift.merge() on the index to rewrite the segment without its dead documents.";
            return Err(raise_ereport(
                PG_ELEVEL_ERROR,
                PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                &msg,
                None,
                Some(hint),
                err,
            ));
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
        let mut x = CSiftXlog::default();
        let st = xlog_start(l.index, &mut x, err);
        if !st.is_ok() {
            return Err(st);
        }
        for &pno in &pg[..n] {
            let mut buf = INVALID_BUFFER;
            let mut _page = ptr::null_mut();
            let mut cond = false;
            let st = read_buf_op(
                l.index,
                l.first + pno,
                0,
                INVALID_BUFFER,
                PG_BUF_EXCL,
                &mut buf,
                &mut _page,
                &mut cond,
                err,
            );
            if !st.is_ok() {
                let _ = xlog_abort(&mut x, err);
                for i in 0..x.n.max(0) as usize {
                    unsafe { UnlockReleaseBuffer(x.buf[i]) };
                }
                return Err(st);
            }
            let st = check_page_rs(l.index, buf, SIFT_PT_LIVE, l.generation, err);
            if !st.is_ok() {
                let _ = xlog_abort(&mut x, err);
                unsafe { UnlockReleaseBuffer(buf) };
                for i in 0..x.n.max(0) as usize {
                    unsafe { UnlockReleaseBuffer(x.buf[i]) };
                }
                return Err(st);
            }
            let mut _wp = ptr::null_mut();
            let st = xlog_register(&mut x, buf, 0, &mut _wp, err);
            if !st.is_ok() {
                let _ = xlog_abort(&mut x, err);
                unsafe { UnlockReleaseBuffer(buf) };
                for i in 0..x.n.max(0) as usize {
                    unsafe { UnlockReleaseBuffer(x.buf[i]) };
                }
                return Err(st);
            }
        }
        Ok(Self { x, pg })
    }

    pub(super) fn at(&self, b: u64) -> *mut u8 {
        let target = payload_page(b);
        let n = self.x.n.max(0) as usize;
        for i in 0..n {
            if self.pg[i] == target {
                // SAFETY: `self.x.page[i]` is a registered working copy.
                return unsafe { self.x.page[i].add(SIFT_PAGE_DATA_OFFSET + payload_off(b)) };
            }
        }
        ptr::null_mut()
    }

    pub(super) fn end(mut self, changed: bool, err: *mut SiftErrBuf) -> SiftStatus {
        let st = if changed {
            xlog_finish(&mut self.x, err)
        } else {
            xlog_abort(&mut self.x, err)
        };
        for i in 0..self.x.n.max(0) as usize {
            unsafe { UnlockReleaseBuffer(self.x.buf[i]) };
        }
        st
    }
}

pub(super) fn live_clear_rs(
    l: &CSiftLiveBridge,
    dirty: u64,
    mask: u8,
    bit0: u64,
    bits: &[u64],
    dead: Option<&CSiftLive2Dead>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let fused = payload_page(dirty) == 0;
    if !fused {
        let e = match LiveEdit::begin(l, dirty, dirty, false, err) {
            Ok(e) => e,
            Err(st) => return st,
        };
        let at = e.at(dirty);
        let already = unsafe { (*at & mask) != 0 };
        unsafe { *at |= mask };
        crate::r3_core_ffi::st_try!(e.end(!already, err));
    }
    let lo = (bit0 + bits[0]) / 8;
    let hi = (bit0 + bits[bits.len() - 1]) / 8;
    let e = match LiveEdit::begin(l, lo, hi, true, err) {
        Ok(e) => e,
        Err(st) => return st,
    };
    unsafe {
        if fused {
            *e.at(dirty) |= mask;
        }
        for &bit in bits {
            let pos = bit0 + bit;
            *e.at(pos / 8) &= !(1u8 << (pos % 8));
        }
        let h0 = e.at(0);
        let nd_p = h0.add(4).cast::<u32>();
        ptr::write_unaligned(nd_p, ptr::read_unaligned(nd_p) + bits.len() as u32);
        if let Some(d) = dead {
            let h = &mut *(h0.cast::<SiftLive2HeaderDataC>());
            h.dead_dl += d.dl;
            if live2_dirty_start(h) != size_of::<SiftLive2HeaderDataC>() as u64 {
                let fp = h0.add(size_of::<SiftLive2HeaderDataC>()).cast::<u64>();
                for f in 0..SIFT_MAX_FIELDS {
                    let cur = ptr::read_unaligned(fp.add(f));
                    ptr::write_unaligned(fp.add(f), cur + d.fdl[f]);
                }
            }
        }
    }
    e.end(true, err)
}

pub(super) struct LiveEmit {
    pub(super) wt: *mut c_void,
    pub(super) generation: u64,
    pub(super) first: u32,
    pub(super) next: u32,
    pub(super) used: usize,
    pub(super) page: Vec<u8>,
}

impl LiveEmit {
    pub(super) fn flush(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        page_set_used(self.page.as_mut_ptr(), self.used as u32);
        let mut a = SiftF1PgArgs::default();
        a.n[0] = 8;
        a.p[0] = self.wt;
        a.n[1] = self.first + self.next;
        a.p[1] = self.page.as_mut_ptr().cast();
        self.next += 1;
        self.used = 0;
        pg_op(5, &mut a, err)
    }

    pub(super) fn emit(&mut self, mut data: &[u8], err: *mut SiftErrBuf) -> SiftStatus {
        while !data.is_empty() {
            if self.used == 0 {
                page_init_img(self.page.as_mut_ptr(), SIFT_PT_LIVE as u16, self.generation);
            }
            let n = data.len().min(SIFT_PAGE_PAYLOAD - self.used);
            let off = SIFT_PAGE_DATA_OFFSET + self.used;
            self.page[off..off + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
            if self.used == SIFT_PAGE_PAYLOAD {
                crate::r3_core_ffi::st_try!(self.flush(err));
            }
        }
        SiftStatus::Ok
    }

    pub(super) fn emit_zeros(&mut self, mut len: u64, err: *mut SiftErrBuf) -> SiftStatus {
        const ZERO: [u8; 256] = [0; 256];
        while len > 0 {
            let n = (len as usize).min(ZERO.len());
            crate::r3_core_ffi::st_try!(self.emit(&ZERO[..n], err));
            len -= n as u64;
        }
        SiftStatus::Ok
    }
}

pub(super) fn live_written_bytes_rs(
    l: &CSiftLiveBridge,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if l.npages == 0 {
        *out = 0;
        return SiftStatus::Ok;
    }
    let (buf, _p) = match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(
        l.index,
        l.first + l.npages - 1,
        0,
        PG_BUF_SHARE,
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let st = check_page_rs(l.index, buf, SIFT_PT_LIVE, l.generation, err);
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(buf) };
        return st;
    }
    let used = buf_page_info(buf).used;
    unsafe { UnlockReleaseBuffer(buf) };
    *out = payload_bytes(l.npages - 1) + u64::from(used);
    SiftStatus::Ok
}

pub(super) fn live2_bounds_header_rs(
    l: &CSiftLiveBridge,
    h: &SiftLive2HeaderDataC,
    bh: &mut SiftLive2BoundsHdrC,
    has_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if h.nsb == 0 || h.nslots == 0 {
        *has_out = false;
        return SiftStatus::Ok;
    }
    let off = live2_bounds_off(h);
    let mut written = 0u64;
    crate::r3_core_ffi::st_try!(live_written_bytes_rs(l, &mut written, err));
    if off + size_of::<SiftLive2BoundsHdrC>() as u64 > written {
        *has_out = false;
        return SiftStatus::Ok;
    }
    crate::r3_core_ffi::st_try!(live_copy_rs(
        l,
        off,
        size_of::<SiftLive2BoundsHdrC>() as u64,
        ptr::from_mut(bh).cast(),
        err,
    ));
    let mut local_eb = SiftErrBuf::zeroed();
    let rc = live2_bounds_hdr_check_rs(bh, off, written, l.npages, &mut local_eb);
    if rc < 0 {
        return raise_seg_corrupt(l.index, l.generation, eb_msg(&local_eb), err);
    }
    *has_out = rc > 0;
    SiftStatus::Ok
}

pub(super) fn live2_changed_pages_rs(
    l: &CSiftLiveBridge,
    lo: u64,
    hi: u64,
    src: &[u8],
    changed: &mut [bool],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cur = [0u8; SIFT_PAGE_PAYLOAD];
    let p0 = payload_page(lo);
    let mut b = lo;
    while b < hi {
        let n = ((hi - b) as usize).min(SIFT_PAGE_PAYLOAD - payload_off(b));
        crate::r3_core_ffi::st_try!(live_copy_rs(l, b, n as u64, cur.as_mut_ptr(), err));
        let s_off = (b - lo) as usize;
        changed[(payload_page(b) - p0) as usize] = cur[..n] != src[s_off..s_off + n];
        b += n as u64;
    }
    SiftStatus::Ok
}

pub(super) fn live2_copy_into_edit(e: &LiveEdit, lo: u64, src: &[u8]) {
    let end = lo + src.len() as u64;
    let mut at = lo;
    while at < end {
        let n = ((end - at) as usize).min(SIFT_PAGE_PAYLOAD - payload_off(at));
        let s_off = (at - lo) as usize;
        unsafe { ptr::copy_nonoverlapping(src.as_ptr().add(s_off), e.at(at), n) };
        at += n as u64;
    }
}

pub(super) fn live2_write_run_rs(
    l: &CSiftLiveBridge,
    lo: u64,
    hi: u64,
    src: &[u8],
    first: u32,
    last: u32,
    tail: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let b0 = lo.max(payload_bytes(first));
    let end = hi.min(payload_bytes(last + 1));
    let e = match LiveEdit::begin(l, b0, end - 1, tail, err) {
        Ok(e) => e,
        Err(st) => return st,
    };
    let s0 = (b0 - lo) as usize;
    let s1 = (end - lo) as usize;
    live2_copy_into_edit(&e, b0, &src[s0..s1]);
    if tail {
        unsafe {
            let h = &mut *(e.at(0).cast::<SiftLive2HeaderDataC>());
            h.tbl_ndead = h.ndead;
        }
    }
    e.end(true, err)
}

pub(super) unsafe extern "C" fn live_set_dirty_cb(
    _m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let target = *(arg.cast::<u64>());
        let nsegs = ptr::read_unaligned(d.cast::<u8>().add(4).cast::<u16>()) as usize;
        let segs = d.cast::<u8>().add(8).cast::<CSiftSegEntry>();
        for i in 0..nsegs {
            if (*segs.add(i)).generation == target {
                (*segs.add(i)).flags |= SIFT_SEG_DIRTY;
            }
        }
    }
}

/* ---- Direct C-ABI exports (`src/core/f1/live/live.h`) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_read_header_used(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    usedp: *mut u32,
) -> *mut c_void {
    let mut used = 0u32;
    let mut copy = ptr::null_mut();
    unsafe {
        let e = *entry;
        pg_rs_call(index, |eb| {
            seg_read_header_used_rs(index, &e, &mut used, &mut copy, eb)
        });
        *usedp = used;
    }
    copy.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_read_header(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
) -> *mut c_void {
    let mut used = 0u32;
    unsafe { sift_seg_read_header_used(index, entry, &mut used) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_clear_order(
    snap: *const CSiftDirSnapshot,
    order: *mut c_int,
) -> c_int {
    unsafe {
        let s = &*snap;
        dir_clear_order_rs(s.segs_ptr().cast::<SiftSegEntryC>(), s.nsegs, order)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_mark_dirty(index: *mut c_void, entry: *mut CSiftSegEntry) {
    unsafe {
        let e = &mut *entry;
        if (e.flags & SIFT_SEG_DIRTY) != 0 {
            return;
        }
        let mut g = e.generation;
        pg_rs_call(index, |eb| {
            let chg = CSiftDirChange {
                fn_cb: Some(live_set_dirty_cb),
                arg: ptr::from_mut(&mut g).cast(),
                extra: INVALID_BUFFER,
                ..CSiftDirChange::default()
            };
            dir_update_rs(index, &chg, eb)
        });
        e.flags |= SIFT_SEG_DIRTY;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_write(
    wt: *mut c_void,
    generation: u64,
    nsb: u32,
    nbits: u64,
    first: *mut u32,
    npages: *mut u32,
) {
    let total = live_start(nsb) + nbits.div_ceil(8);
    let np = payload_pages(total);
    unsafe { *npages = np };
    let mut fst = INVALID_BLOCK_NUMBER;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut ra = SiftF1PgArgs::default();
            ra.n[0] = 5;
            ra.p[0] = wt;
            ra.n[2] = np;
            crate::r3_core_ffi::st_try!(pg_op(5, &mut ra, eb));
            fst = ra.n[1];
            *first = fst;
            let mut page = vec![0u8; SIFT_BLCKSZ];
            for i in 0..np {
                page_init_img(page.as_mut_ptr(), SIFT_PT_LIVE as u16, generation);
                let mut used = 0u32;
                live_fill_page_rs(
                    i,
                    nsb,
                    nbits,
                    page.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET),
                    &mut used,
                );
                page_set_used(page.as_mut_ptr(), used);
                let mut pa = SiftF1PgArgs::default();
                pa.n[0] = 8;
                pa.p[0] = wt;
                pa.n[1] = fst + i;
                pa.p[1] = page.as_mut_ptr().cast();
                crate::r3_core_ffi::st_try!(pg_op(5, &mut pa, eb));
            }
            SiftStatus::Ok
        });
    }
}
