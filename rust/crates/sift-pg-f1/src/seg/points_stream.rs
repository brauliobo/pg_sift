//! Format 1 segment point directory streaming TID merge (`src/col/f1/seg/points.c` part 2:
//! `sift_cseg_point_stream_open`, `sift_cseg_point_stream_open_places`, `sift_cseg_point_stream_next`,
//! `sift_cseg_dict_codes`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::{SIFT_CPOINT_TID_LIST, sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::seg::TidAccC;
use crate::seg::dict::{cseg_dict_perm_read_impl, seg_dict_look_impl};
use crate::seg::points::{
    SIFT_CPOINT_CHUNK_FIRST, SIFT_CPOINT_CHUNK_LAST, SIFT_CPOINT_CHUNK_MIN, SIFT_CPOINT_CHUNK_ROWS,
    SIFT_CPOINT_MAX_ROWS, cpoint_tid_key, point_probe, point_tids_impl, seg_tid_slot_read_impl,
    tid_payload,
};
use crate::seg::seg_core::seg_read_impl;
use crate::seg::seg_points_read::seg_points_read_impl;
use crate::seg::{SiftColSegmentC, seg_corrupt};
use crate::table::host_helpers::{host_alloc, host_free};

const TCUR_BUF: usize = 2048;
const TCUR_MAX: usize = 8;

#[repr(C)]
struct TidCur {
    at: u64,
    unread: u32,
    remaining: u32,
    taken: u32,
    prev: u64,
    head: u64,
    have: bool,
    off: u32,
    bpos: u32,
    blen: u32,
    chunk: u32,
    buf: [u8; TCUR_BUF + 16],
}

#[repr(C)]
struct SiftPointStreamC {
    mcxt: *mut HostMemCtx,
    seg: *mut SiftColSegmentC,
    col: c_int,
    n: usize,
    cur: [*mut TidCur; TCUR_MAX],
    one: *mut u64,
    none: u32,
    pone: u32,
    last: u64,
    any: bool,
    keys: *mut i64,
    pfrom: u32,
    nkeys: c_int,
    kpos: c_int,
    kchunk: c_int,
    buf: *mut u64,
    nbuf: u32,
    pbuf: u32,
    seen: *mut u64,
}

fn tcur_advance(s: &SiftPointStreamC, t: &mut TidCur) -> Result<(), SiftError> {
    if t.remaining == 0 {
        if t.bpos != t.blen || t.unread != 0 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} has a list at word {} that is longer than its addresses.",
                s.col, t.off
            )));
        }
        t.have = false;
        return Ok(());
    }
    if t.blen - t.bpos < 10 && t.unread > 0 {
        let rem = (t.blen - t.bpos) as usize;
        let take = (t.unread as usize).min((t.chunk as usize).min(TCUR_BUF - rem));
        t.buf.copy_within((t.bpos as usize)..(t.blen as usize), 0);
        // SAFETY: reads next chunk of varint list into `t.buf[rem..]`.
        unsafe { seg_read_impl(s.seg, t.at, take, t.buf.as_mut_ptr().add(rem))? };
        t.at += take as u64;
        t.unread -= take as u32;
        t.bpos = 0;
        t.blen = (rem + take) as u32;
        t.chunk = (t.chunk * 2).min(TCUR_BUF as u32);
    }
    let mut d = 0u64;
    let mut shift = 0u32;
    loop {
        if t.bpos >= t.blen || shift > 63 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} has a list at word {} that does not hold its addresses.",
                s.col, t.off
            )));
        }
        let b = t.buf[t.bpos as usize];
        t.bpos += 1;
        d |= u64::from(b & 0x7F) << shift;
        shift += 7;
        if (b & 0x80) == 0 {
            break;
        }
    }
    if (t.taken > 0 && d == 0) || (d >> 41) != 0 || ((t.prev + d) >> 41) != 0 {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {} has a list at word {} that does not hold ascending addresses.",
            s.col, t.off
        )));
    }
    t.prev += d;
    t.head = cpoint_tid_key(t.prev);
    t.have = true;
    t.taken += 1;
    t.remaining -= 1;
    Ok(())
}

fn stream_chunk(s: &mut SiftPointStreamC) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let old = sift_r3_mcxt_switch(s.mcxt);
        let res = (|| -> Result<bool, SiftError> {
            while s.kpos < s.nkeys {
                let k = (s.nkeys - s.kpos).min(s.kchunk);
                let mut places: Vec<i64> = Vec::new();
                let kk = if s.keys.is_null() {
                    let l = seg_dict_look_impl(s.seg, s.col)?;
                    let mut codes = vec![0u32; k as usize];

                    cseg_dict_perm_read_impl(
                        l,
                        s.pfrom + (s.kpos as u32),
                        k as u32,
                        codes.as_mut_ptr(),
                    )?;
                    codes.sort_unstable();
                    places.extend(codes.into_iter().map(i64::from));
                    places.as_ptr()
                } else {
                    s.keys.add(s.kpos as usize)
                };
                let mut tids = ptr::null_mut();
                let mut n = 0u32;
                let found = point_tids_impl(
                    s.seg,
                    s.col,
                    kk,
                    k,
                    ptr::null(),
                    0,
                    s.seen,
                    &mut tids,
                    &mut n,
                )?;
                if !found {
                    return Err(seg_corrupt(format!(
                        "sift_col: the directory of heap addresses of leaf {} gave no lookup",
                        s.col
                    )));
                }
                s.kpos += k;
                s.kchunk = (s.kchunk * 4).min(SIFT_CPOINT_CHUNK_LAST);
                if !s.buf.is_null() {
                    host_free(s.buf);
                }
                s.buf = tids;
                s.nbuf = n;
                s.pbuf = 0;
                if n > 0 {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        sift_r3_mcxt_switch(old);
        res
    }
}

/// FFI entrypoint for `sift_cseg_point_stream_open`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_cseg_point_stream_open(
    seg: *mut SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pl_arr = seg_points_read_impl(seg)?;
        if pl_arr.is_null() {
            *out = ptr::null_mut();
            return Ok(());
        }
        let pl = &*pl_arr.add(col as usize);
        if pl.nslots == 0 || !pl.tids {
            *out = ptr::null_mut();
            return Ok(());
        }
        let mcxt = sift_r3_mcxt_current();
        let s: *mut SiftPointStreamC =
            host_alloc(mcxt, size_of::<SiftPointStreamC>(), 8, true).cast();
        let sr = &mut *s;
        sr.mcxt = mcxt;
        sr.seg = seg;
        sr.col = col;
        let last = &*(*seg).sbdir.add(((*seg).nsb - 1) as usize);
        let seg_rows = last.rank_base + u64::from(last.nrows);
        if nkeys >= SIFT_CPOINT_CHUNK_MIN as i32 && seg_rows <= SIFT_CPOINT_CHUNK_ROWS {
            let kbuf: *mut i64 = host_alloc(mcxt, (nkeys as usize) * 8, 8, false).cast();
            ptr::copy_nonoverlapping(keys, kbuf, nkeys as usize);
            sr.keys = kbuf;
            sr.nkeys = nkeys;
            sr.kchunk = SIFT_CPOINT_CHUNK_FIRST;
            sr.seen =
                host_alloc(mcxt, (pl.nslots as usize).div_ceil(64).max(1) * 8, 8, true).cast();
            *out = s.cast();

            return Ok(());
        }
        let mut slots: Vec<u64> = Vec::new();
        let mut nlists = 0usize;
        for k in 0..(nkeys as usize) {
            if nlists > TCUR_MAX {
                break;
            }
            let key = *keys.add(k);

            point_probe(seg, col, pl, key, |slot, _pos| {
                if (tid_payload(slot) & 0xFFFF) == SIFT_CPOINT_TID_LIST {
                    if nlists == TCUR_MAX {
                        nlists += 1;
                        return Ok(());
                    }
                    nlists += 1;
                }
                slots.push(slot);
                Ok(())
            })?;
        }
        if nlists > TCUR_MAX {
            *out = ptr::null_mut();
            return Ok(());
        }
        let mut ones: Vec<u64> = Vec::new();
        let mut rows = 0u64;
        for slot in slots {
            let pay = tid_payload(slot);
            if (pay & 0xFFFF) != SIFT_CPOINT_TID_LIST {
                ones.push(pay);
                rows += 1;
                continue;
            }
            let off = (pay >> 16) as u32;
            let base = pl.at + u64::from(pl.nslots) * 8 + u64::from(off) * 4;
            if (pay >> 48) != 0 || off >= pl.words || pl.words - off < 2 {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has a list at word {} of {}.",
                    pay >> 16,
                    pl.words
                )));
            }
            let mut hdr = [0u32; 2];
            seg_read_impl(seg, base, 8, hdr.as_mut_ptr().cast())?;
            if hdr[0] < 2
                || hdr[0] > pl.count
                || hdr[1] < hdr[0]
                || hdr[1] > 6 * hdr[0]
                || u64::from(off) + 2 + u64::from(hdr[1].div_ceil(4)) > u64::from(pl.words)
            {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has a list of {} addresses in {} bytes at word {off} of {}.",
                    hdr[0], hdr[1], pl.words
                )));
            }
            let t: *mut TidCur = host_alloc(mcxt, size_of::<TidCur>(), 8, false).cast();

            let tr = &mut *t;
            tr.at = base + 8;
            tr.unread = hdr[1];
            tr.remaining = hdr[0];
            tr.taken = 0;
            tr.prev = 0;
            tr.have = false;
            tr.off = off;
            tr.bpos = 0;
            tr.blen = 0;
            tr.chunk = 256;

            sr.cur[sr.n] = t;
            sr.n += 1;
            rows += u64::from(hdr[0]);
        }
        if rows > u64::from(SIFT_CPOINT_MAX_ROWS) {
            *out = ptr::null_mut();
            return Ok(());
        }
        if ones.len() > 1 {
            ones.sort_unstable();
            ones.dedup();
        }
        if !ones.is_empty() {
            let dst: *mut u64 = host_alloc(mcxt, ones.len() * 8, 8, false).cast();
            sift_pg_base::guard::write_slice(dst, ones.as_ref());
            sr.one = dst;
            sr.none = ones.len() as u32;
        }
        for i in 0..sr.n {
            let cur_ptr = sr.cur[i];
            tcur_advance(sr, &mut *cur_ptr)?;
        }
        *out = s.cast();
        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_point_stream_open_places`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_point_stream_open_places(
    seg: *mut SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pl_arr = seg_points_read_impl(seg)?;
        if pl_arr.is_null() {
            *out = ptr::null_mut();
            return Ok(());
        }
        let (pl, last) = (
            &*pl_arr.add(col as usize),
            &*(*seg).sbdir.add(((*seg).nsb - 1) as usize),
        );
        let seg_rows = last.rank_base + u64::from(last.nrows);
        if pl.nslots == 0 || !pl.tids || seg_rows > SIFT_CPOINT_CHUNK_ROWS {
            *out = ptr::null_mut();
            return Ok(());
        }
        let mcxt = sift_r3_mcxt_current();
        let s: *mut SiftPointStreamC =
            host_alloc(mcxt, size_of::<SiftPointStreamC>(), 8, true).cast();

        let sr = &mut *s;
        sr.mcxt = mcxt;
        sr.seg = seg;
        sr.col = col;
        sr.pfrom = from;
        sr.nkeys = (to - from) as c_int;
        sr.kchunk = SIFT_CPOINT_CHUNK_FIRST;
        sr.seen = host_alloc(mcxt, (pl.nslots as usize).div_ceil(64).max(1) * 8, 8, true).cast();
        *out = s.cast();

        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_dict_codes`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_codes(
    seg: *mut SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
    keys: *mut i64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = seg_dict_look_impl(seg, col)?;
        let k = to - from;
        let mut codes = vec![0u32; k as usize];
        cseg_dict_perm_read_impl(l, from, k, codes.as_mut_ptr())?;
        for (i, &c) in codes.iter().enumerate() {
            *keys.add(i) = i64::from(c);
        }
        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_point_stream_next`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_point_stream_next(
    stream: *mut c_void,
    out_buf: *mut u64,
    max: u32,
    out_n: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &mut *stream.cast::<SiftPointStreamC>();
        let mut n = 0u32;
        if s.nkeys > 0 {
            while n < max && (s.pbuf < s.nbuf || stream_chunk(s)?) {
                let take = (max - n).min(s.nbuf - s.pbuf);

                ptr::copy_nonoverlapping(
                    s.buf.add(s.pbuf as usize),
                    out_buf.add(n as usize),
                    take as usize,
                );

                s.pbuf += take;
                n += take;
            }
            *out_n = n;
            return Ok(());
        }
        while n < max {
            let mut best: Option<usize> = None;
            let mut head = if s.pone < s.none {
                *s.one.add(s.pone as usize)
            } else {
                u64::MAX
            };
            for i in 0..s.n {
                let cur = &*s.cur[i];
                if cur.have && cur.head < head {
                    best = Some(i);
                    head = cur.head;
                }
            }
            if best.is_none() && s.pone == s.none {
                break;
            }
            if !s.any || head != s.last {
                *out_buf.add(n as usize) = head;
                n += 1;
            }
            s.last = head;
            s.any = true;
            if let Some(bi) = best {
                let cur_ptr = s.cur[bi];
                tcur_advance(s, &mut *cur_ptr)?;
            } else {
                s.pone += 1;
            }
        }
        *out_n = n;
        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_point_check_tids(
    seg: *mut SiftColSegmentC,
    col: c_int,
    key: *const i64,
    nulls: *const u64,
    tid: *const u64,
    n: u32,
    listed: *mut u64,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pl_arr = seg_points_read_impl(seg)?;
        let pl = &*pl_arr.add(col as usize);
        let mut e: Vec<(i64, u64)> = Vec::new();
        for i in 0..(n as usize) {
            let is_null = !nulls.is_null() && (*nulls.add(i / 64) >> (i % 64)) & 1 != 0;
            if !is_null {
                e.push((*key.add(i), *tid.add(i)));
            }
        }
        e.sort_unstable();
        let mut ok = true;
        let mut i = 0usize;
        while i < e.len() && ok {
            let k0 = e[i].0;
            let mut j = i;
            while j < e.len() && e[j].0 == k0 {
                j += 1;
            }
            let mut a = TidAccC {
                seg,
                col,
                _pad0: 0,
                pl,
                t: ptr::null_mut(),
                n: 0,
                cap: 0,
                limit: 0,
                over: false,
                _pad1: [0; 3],
                words: 0,
                slots: 0,
                last_sb: 0,
                last_u: 0,
                seen: false,
                some: false,
                _pad2: [0; 6],
                keep: ptr::null(),
                last_keep: 0,
                _pad3: 0,
                slot_seen: ptr::null_mut(),
            };

            point_probe(seg, col, pl, k0, |slot, _pos| {
                if !a.over {
                    seg_tid_slot_read_impl(&mut a, slot)?;
                }
                Ok(())
            })?;
            if a.n > 0 {
                let sl = core::slice::from_raw_parts_mut(a.t, a.n as usize);
                sl.sort_unstable();
                let mut idx = 0usize;
                for &(_, want_tid) in &e[i..j] {
                    while idx < sl.len() && sl[idx] < want_tid {
                        idx += 1;
                    }
                    if idx >= sl.len() || sl[idx] != want_tid {
                        ok = false;
                        break;
                    }
                }
            } else {
                ok = false;
            }
            if !a.t.is_null() {
                host_free(a.t);
            }
            i = j;
        }

        *listed += e.len() as u64;
        *out = ok;

        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_point_count`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_point_count(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `count` from point leaf `col`.
    unsafe { super::points::point_leaf_field(seg, col, out, err, |pl| pl.count) }
}

/// FFI entrypoint for `sift_cseg_point_nkeys`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_point_nkeys(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `nkeys` from point leaf `col`.
    unsafe { super::points::point_leaf_field(seg, col, out, err, |pl| pl.nkeys) }
}
