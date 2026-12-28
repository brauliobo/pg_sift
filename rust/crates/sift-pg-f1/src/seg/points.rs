use crate::abi::bm::{
    SIFT_CPOINT_DENSE, SIFT_CPOINT_EMPTY, SIFT_CPOINT_LIST, SIFT_CPOINT_SEG_ROWS,
    SIFT_CPOINT_TID_LIST, SIFT_CPOINT_TID_MAXOFF, sift_r3_mcxt_current,
};
use crate::seg::core::{seg_read_impl, sift_cseg_unit_of_sb};
use crate::seg::points_read::seg_points_read_impl;
use crate::seg::{PointLeafC, SIFT_SB_SHIFT, SiftColSegmentC, TidAccC, seg_corrupt};
use crate::table::col::point::{SiftCPackParC, sift_cpoint_hash};
use crate::table::host_helpers::{host_alloc, host_free, host_realloc};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub const SIFT_CPOINT_MAX_ROWS: u32 = 65_536;
pub use crate::scan::SIFT_CPOINT_CHUNK_MIN;
pub const SIFT_CPOINT_CHUNK_FIRST: c_int = 32;
pub const SIFT_CPOINT_CHUNK_LAST: c_int = 4096;
pub const SIFT_CPOINT_CHUNK_ROWS: u64 = 16u64 << 20;
#[inline]
fn cpoint_pos(hash: u64, nslots: u32, exact: bool) -> u32 {
    if exact {
        (((hash >> 32) * u64::from(nslots)) >> 32) as u32
    } else {
        ((hash >> 32) as u32) & (nslots - 1)
    }
}
#[inline]
fn cpoint_slot_is(slot: u64, hash: u64) -> bool {
    (slot >> 32) == (hash & 0xFFFF_FFFF)
}
#[inline]
fn cpoint_tid_slot_is(slot: u64, hash: u64) -> bool {
    (slot >> 48) == (hash & 0xFFFF)
}
#[inline]
fn cpoint_pk_locate(par: &SiftCPackParC, key: i64, hash: u64) -> Option<(u32, u64)> {
    let k = if par.dense != 0 {
        if key < par.kmin {
            return None;
        }
        let d = (key as u64).wrapping_sub(par.kmin as u64);
        if (d >> par.rbits) >= u64::from(par.nbuckets) {
            return None;
        }
        d
    } else {
        hash >> (64 - par.nbuckets.trailing_zeros() - u32::from(par.rbits))
    };
    let bucket = (k >> par.rbits) as u32;
    let rem = k & ((1u64 << par.rbits) - 1);
    Some((bucket, rem))
}
#[inline]
fn cpoint_pk_get(buf: &[u8], at: u64, n: u8) -> u64 {
    let byte = (at / 8) as usize;
    let w = u64::from_ne_bytes([
        buf[byte],
        buf[byte + 1],
        buf[byte + 2],
        buf[byte + 3],
        buf[byte + 4],
        buf[byte + 5],
        buf[byte + 6],
        buf[byte + 7],
    ]);
    (w >> (at % 8)) & ((1u64 << n) - 1)
}
#[inline]
pub(crate) fn tid_payload(slot: u64) -> u64 {
    slot & ((1u64 << 48) - 1)
}
#[inline]
pub(crate) fn cpoint_tid_key(code: u64) -> u64 {
    ((code >> 9) << 16) | (code & (SIFT_CPOINT_TID_MAXOFF - 1))
}
#[inline]
pub(crate) fn cpoint_pk_tid(par: &SiftCPackParC, code: u64) -> u64 {
    let pmul = u64::from(par.pmul);
    ((par.pbase + code / pmul) << 16) | (code % pmul)
}
#[inline]
fn get_varint64_n(buf: &[u8]) -> Option<(u64, &[u8])> {
    let (mut v, mut sh) = (0u64, 0u32);
    for (i, &b) in buf.iter().enumerate() {
        if sh > 63 {
            return None;
        }
        v |= u64::from(b & 0x7F) << sh;
        if (b & 0x80) == 0 {
            return Some((v, &buf[i + 1..]));
        }
        sh += 7;
    }
    None
}
pub(crate) struct SegPointListReadVecArgs<'a0, 'a1, 'a2> {
    pub(crate) seg: *mut SiftColSegmentC,
    pub(crate) col: c_int,
    pub(crate) pl: &'a0 PointLeafC,
    pub(crate) off: u32,
    pub(crate) max: u64,
    pub(crate) room: u32,
    pub(crate) cnt_out: &'a1 mut u32,
    pub(crate) nwords_out: Option<&'a2 mut u32>,
}
pub(crate) unsafe fn seg_point_list_read_vec(
    SegPointListReadVecArgs {
        seg,
        col,
        pl,
        off,
        max,
        room,
        cnt_out,
        nwords_out,
    }: SegPointListReadVecArgs<'_, '_, '_>,
) -> Result<Option<Vec<u64>>, SiftError> {
    unsafe {
        if off >= pl.words || pl.words - off < 2 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has a list at word {off} of {}.",
                pl.words
            )));
        }
        let base = pl.at + u64::from(pl.nslots) * 8 + u64::from(off) * 4;
        let mut hdr = [0u32; 2];
        seg_read_impl(seg, base, 8, hdr.as_mut_ptr().cast())?;
        let words_used = 2 + hdr[1].div_ceil(4);
        if hdr[0] < 2
            || hdr[0] > pl.count
            || hdr[1] < hdr[0]
            || hdr[1] > 6 * hdr[0]
            || u64::from(off) + u64::from(words_used) > u64::from(pl.words)
        {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has a list of {} codes in {} bytes at word {off} of {}.",
                hdr[0], hdr[1], pl.words
            )));
        }
        *cnt_out = hdr[0];
        if let Some(nw) = nwords_out {
            *nw = words_used;
        }
        if hdr[0] > room {
            return Ok(None);
        }
        let pad = (hdr[1].div_ceil(4) * 4) as usize;
        let mut buf = vec![0u8; pad];
        seg_read_impl(seg, base + 8, pad, buf.as_mut_ptr())?;
        for &b in &buf[(hdr[1] as usize)..pad] {
            if b != 0 {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has a list at word {off} whose padding is not zero."
                )));
            }
        }
        let mut code = Vec::with_capacity(hdr[0] as usize);
        let mut cur = &buf[..(hdr[1] as usize)];
        let mut prev = 0u64;
        for i in 0..hdr[0] {
            let Some((d, rest)) = get_varint64_n(cur) else {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has a list at word {off} that does not hold {} ascending codes.",
                    hdr[0]
                )));
            };
            if (i > 0 && d == 0) || d > max || prev + d > max {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has a list at word {off} that does not hold {} ascending codes.",
                    hdr[0]
                )));
            }
            prev += d;
            code.push(prev);
            cur = rest;
        }
        if !cur.is_empty() {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has a list at word {off} that is longer than its {} codes.",
                hdr[0]
            )));
        }
        Ok(Some(code))
    }
}
pub(crate) unsafe fn seg_point_list_count_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    off: u32,
) -> Result<u32, SiftError> {
    if off >= pl.words {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list at word {off} of {}.",
            pl.words
        )));
    }
    let (mut cnt, at) = (0u32, pl.at + u64::from(pl.nslots) * 8 + u64::from(off) * 4);
    unsafe { seg_read_impl(seg, at, 4, (&raw mut cnt).cast())? };
    if cnt < 2 || cnt > pl.count || u64::from(off) + 1 + u64::from(cnt) > u64::from(pl.words) {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list of {cnt} rows at word {off} of {}.",
            pl.words
        )));
    }
    Ok(cnt)
}
unsafe fn point_probe_packed<F>(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    key: i64,
    h: u64,
    f: &mut F,
) -> Result<(), SiftError>
where
    F: FnMut(u64, u32) -> Result<(), SiftError>,
{
    unsafe {
        let par = &pl.pk;
        let Some((bucket, rem)) = cpoint_pk_locate(par, key, h) else {
            return Ok(());
        };
        let mut se = [0u32; 2];
        seg_read_impl(
            seg,
            pl.at + u64::from(bucket) * 4,
            8,
            se.as_mut_ptr().cast(),
        )?;
        if se[0] > se[1] || se[1] > pl.nslots {
            return Err(seg_corrupt(format!(
                "The packed point directory of leaf {col} has the bucket {bucket} from entry {} to {} of {}.",
                se[0], se[1], pl.nslots
            )));
        }
        let nent = se[1] - se[0];
        if nent == 0 {
            return Ok(());
        }
        let width = u64::from(par.rbits) + u64::from(par.pbits);
        let dir = (u64::from(par.nbuckets + 1) * 4 + 7) & !7;
        let first = (u64::from(se[0]) * width) / 8;
        let last = (u64::from(se[1]) * width).div_ceil(8);
        let nbytes = (last - first) as usize;
        let mut buf = vec![0u8; nbytes + 8];
        seg_read_impl(seg, pl.at + dir + first, nbytes, buf.as_mut_ptr())?;
        for j in 0..nent {
            let at = u64::from(se[0] + j) * width - first * 8;
            let r = cpoint_pk_get(&buf, at, par.rbits);
            if r != rem {
                continue;
            }
            let code = cpoint_pk_get(&buf, at + u64::from(par.rbits), par.pbits);
            let slot = if pl.tids {
                ((h & 0xFFFF) << 48) | cpoint_pk_tid(par, code)
            } else {
                ((h & 0xFFFF_FFFF) << 32) | code
            };
            f(slot, se[0] + j)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn point_probe<F>(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    key: i64,
    mut f: F,
) -> Result<(), SiftError>
where
    F: FnMut(u64, u32) -> Result<(), SiftError>,
{
    unsafe {
        let h = sift_cpoint_hash(key);
        if pl.packed {
            return point_probe_packed(seg, col, pl, key, h, &mut f);
        }
        let mut p = cpoint_pos(h, pl.nslots, pl.exact);
        let max_steps = pl.nslots / 8 + 1;
        let mut win = [0u64; 8];
        for steps in 0.. {
            if steps > max_steps {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has no empty slot."
                )));
            }
            let m = 8u32.min(pl.nslots - p);
            seg_read_impl(
                seg,
                pl.at + u64::from(p) * 8,
                (m as usize) * 8,
                win.as_mut_ptr().cast(),
            )?;
            let mut stop = false;
            for (j, &slot) in win.iter().take(m as usize).enumerate() {
                if slot == SIFT_CPOINT_EMPTY {
                    stop = true;
                    break;
                }
                let matched = if pl.tids {
                    cpoint_tid_slot_is(slot, h)
                } else {
                    cpoint_slot_is(slot, h)
                };
                if matched {
                    f(slot, p + (j as u32))?;
                }
            }
            if stop {
                break;
            }
            p = if p + m == pl.nslots { 0 } else { p + m };
        }
        Ok(())
    }
}
fn tid_push(a: &mut TidAccC, key: u64) -> Result<(), SiftError> {
    unsafe {
        let seg = a.seg;
        let sb = ((key >> 16) as u32) >> SIFT_SB_SHIFT;
        let u = if a.seen && sb == a.last_sb {
            a.last_u
        } else {
            let u = sift_cseg_unit_of_sb(seg, sb);
            if u >= (*seg).nsb {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {} lists the address {key:x}, which is in no unit of the segment.",
                    a.col
                )));
            }
            a.last_sb = sb;
            a.last_u = u;
            a.seen = true;
            u
        };
        let off = (key & 0xFFFF) as u32;
        if u64::from(off) >= SIFT_CPOINT_TID_MAXOFF || off == 0 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} lists the address {key:x}, which is in no unit of the segment.",
                a.col
            )));
        }
        if !a.keep.is_null() {
            let keep_bit = (*a.keep.add((u / 64) as usize) >> (u % 64)) & 1;
            if keep_bit == 0 {
                return Ok(());
            }
        }
        if a.n == a.cap {
            let new_cap = if a.t.is_null() { 16 } else { a.cap * 2 };
            let bytes = (new_cap as usize) * size_of::<u64>();
            a.t = crate::common::regrow_huge_in(ptr::null_mut(), a.t.cast(), bytes)?.cast();
            a.cap = new_cap;
        }
        *a.t.add(a.n as usize) = key;
        a.n += 1;
        Ok(())
    }
}
pub(crate) fn seg_tid_slot_read_impl(a: &mut TidAccC, slot: u64) -> Result<(), SiftError> {
    unsafe {
        let pl = &*a.pl;
        let pay = tid_payload(slot);
        a.slots += 1;
        if (pay & 0xFFFF) != SIFT_CPOINT_TID_LIST {
            if a.limit != 0 && a.n + 1 > a.limit {
                a.over = true;
            } else {
                tid_push(a, pay)?;
            }
            return Ok(());
        }
        if (pay >> 48) != 0 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} has a list at word {} of {}.",
                a.col,
                pay >> 16,
                pl.words
            )));
        }
        let room = if a.limit != 0 {
            a.limit.saturating_sub(a.n)
        } else {
            u32::MAX
        };
        let (mut cnt, mut nwords) = (0u32, 0u32);
        let codes = seg_point_list_read_vec(SegPointListReadVecArgs {
            seg: a.seg,
            col: a.col,
            pl,
            off: (pay >> 16) as u32,
            max: (1u64 << 41) - 1,
            room,
            cnt_out: &mut cnt,
            nwords_out: Some(&mut nwords),
        })?;
        a.words += nwords;
        let Some(codes) = codes else {
            a.over = true;
            return Ok(());
        };
        for code in codes {
            tid_push(a, cpoint_tid_key(code))?;
            if !a.keep.is_null() && a.last_u > a.last_keep {
                break;
            }
        }
        Ok(())
    }
}
pub(crate) struct PointTidsImplArgs<'a0, 'a1> {
    pub(crate) seg: *mut SiftColSegmentC,
    pub(crate) col: c_int,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: c_int,
    pub(crate) keep: *const u64,
    pub(crate) limit: u32,
    pub(crate) seen: *mut u64,
    pub(crate) tids_out: &'a0 mut *mut u64,
    pub(crate) ntids_out: &'a1 mut u32,
}
pub(crate) unsafe fn point_tids_impl(
    PointTidsImplArgs {
        seg,
        col,
        keys,
        nkeys,
        keep,
        limit,
        seen,
        tids_out,
        ntids_out,
    }: PointTidsImplArgs<'_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let pl_arr = seg_points_read_impl(seg)?;
        if pl_arr.is_null() {
            return Ok(false);
        }
        let pl = &*pl_arr.add(col as usize);
        if pl.nslots == 0 || !pl.tids {
            return Ok(false);
        }
        let nsb = (*seg).nsb;
        let mut a = TidAccC {
            seg,
            col,
            _pad0: 0,
            pl,
            t: ptr::null_mut(),
            n: 0,
            cap: 0,
            limit,
            over: false,
            _pad1: [0; 3],
            words: 0,
            slots: 0,
            last_sb: 0,
            last_u: 0,
            seen: false,
            some: false,
            _pad2: [0; 6],
            keep,
            last_keep: 0,
            _pad3: 0,
            slot_seen: seen,
        };
        if !keep.is_null() {
            let nw = nsb.div_ceil(64);
            let (full, rem) = (nsb / 64, nsb % 64);
            for w in 0..nw {
                let raw = *keep.add(w as usize);
                let bits = if w == full {
                    raw & ((1u64 << rem) - 1)
                } else {
                    raw
                };
                if bits != 0 {
                    a.last_keep = w * 64 + 63 - bits.leading_zeros();
                    a.some = true;
                }
            }
            if !a.some {
                *tids_out = ptr::null_mut();
                *ntids_out = 0;
                return Ok(true);
            }
        }
        for k in 0..(nkeys as usize) {
            if a.over {
                break;
            }
            let key = *keys.add(k);
            point_probe(seg, col, pl, key, |slot, pos| {
                if !a.slot_seen.is_null() {
                    let word = a.slot_seen.add((pos / 64) as usize);
                    let bit = 1u64 << (pos % 64);
                    if (*word & bit) != 0 {
                        return Ok(());
                    }
                    *word |= bit;
                }
                if !a.over {
                    seg_tid_slot_read_impl(&mut a, slot)?;
                }
                Ok(())
            })?;
        }
        if a.over {
            if !a.t.is_null() {
                host_free(a.t);
            }
            return Ok(false);
        }
        let u = if a.slots > 1 && a.n > 0 {
            let sl = core::slice::from_raw_parts_mut(a.t, a.n as usize);
            sl.sort_unstable();
            let mut prev: Option<u64> = None;
            let mut out = 0usize;
            for idx in 0..sl.len() {
                let val = sl[idx];
                if prev != Some(val) {
                    sl[out] = val;
                    out += 1;
                    prev = Some(val);
                }
            }
            out as u32
        } else {
            a.n
        };
        *tids_out = a.t;
        *ntids_out = u;
        Ok(true)
    }
}
/* ---------- FFI entrypoints ---------- */
#[derive(Debug)]
pub struct SiftRsSegPointListReadArgs<'a0, 'a1, 'a2, 'a3> {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub pl: &'a0 PointLeafC,
    pub off: u32,
    pub max: u64,
    pub room: u32,
    pub cnt: &'a1 mut u32,
    pub nwords: &'a2 mut u32,
    pub out: &'a3 mut *mut u64,
}
pub unsafe fn sift_rs_seg_point_list_read(
    SiftRsSegPointListReadArgs {
        seg,
        col,
        pl,
        off,
        max,
        room,
        cnt,
        nwords,
        out,
    }: SiftRsSegPointListReadArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (mut c, mut nw) = (0u32, 0u32);
        let vec = seg_point_list_read_vec(SegPointListReadVecArgs {
            seg,
            col,
            pl,
            off,
            max,
            room,
            cnt_out: &mut c,
            nwords_out: Some(&mut nw),
        })?;
        {
            *cnt = c;
            *nwords = nw;
            if let Some(v) = vec {
                let cx = sift_r3_mcxt_current();
                let dst: *mut u64 =
                    host_alloc(cx, v.len().max(1) * size_of::<u64>(), 8, false).cast();
                sift_pg_base::guard::write_slice(dst, v.as_ref());
                *out = dst;
            } else {
                *out = ptr::null_mut();
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_seg_point_list_count(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    off: u32,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let c = seg_point_list_count_impl(seg, col, pl, off)?;
        *out = c;
        Ok(())
    }
}
pub fn sift_rs_seg_tid_slot_read(a: &mut TidAccC, slot: u64) -> Result<(), SiftError> {
    seg_tid_slot_read_impl(&mut *a, slot)
}
pub(crate) unsafe fn sift_rs_cseg_point_rows(
    seg: *mut SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    rows_out: &mut *mut u32,
    nrows_out: &mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(pl) = row_point_leaf(seg, col)? else {
            *out = false;
            return Ok(());
        };
        let s = &*seg;
        let last = &*s.sbdir.add((s.nsb - 1) as usize);
        let total = (last.rank_base + u64::from(last.nrows)) as u32;
        let mut r: Vec<u32> = Vec::with_capacity(16);
        let mut over = false;
        for k in 0..(nkeys as usize) {
            if over {
                break;
            }
            let key = *keys.add(k);
            point_probe(seg, col, pl, key, |slot, _pos| {
                if over {
                    return Ok(());
                }
                let payload = slot as u32;
                if payload == SIFT_CPOINT_DENSE as u32 {
                    over = true;
                    return Ok(());
                }
                let start = r.len();
                if (payload & SIFT_CPOINT_LIST as u32) != 0 && pl.zrows {
                    let mut cnt = 0u32;
                    let room = SIFT_CPOINT_MAX_ROWS.saturating_sub(r.len() as u32);
                    let code = seg_point_list_read_vec(SegPointListReadVecArgs {
                        seg,
                        col,
                        pl,
                        off: payload & !SIFT_CPOINT_LIST as u32,
                        max: u64::from(total - 1),
                        room,
                        cnt_out: &mut cnt,
                        nwords_out: None,
                    })?;
                    let Some(code) = code else {
                        over = true;
                        return Ok(());
                    };
                    if r.len() + code.len() > (SIFT_CPOINT_MAX_ROWS as usize) {
                        over = true;
                        return Ok(());
                    }
                    for c in code {
                        r.push(c as u32);
                    }
                } else if (payload & SIFT_CPOINT_LIST as u32) != 0 {
                    let off = payload & !SIFT_CPOINT_LIST as u32;
                    let cnt = seg_point_list_count_impl(seg, col, pl, off)?;
                    if r.len() + (cnt as usize) > (SIFT_CPOINT_MAX_ROWS as usize) {
                        over = true;
                        return Ok(());
                    }
                    r.resize(start + (cnt as usize), 0);
                    let at = pl.at + u64::from(pl.nslots) * 8 + u64::from(off + 1) * 4;
                    seg_read_impl(seg, at, (cnt as usize) * 4, r[start..].as_mut_ptr().cast())?;
                } else {
                    if r.len() + 1 > (SIFT_CPOINT_MAX_ROWS as usize) {
                        over = true;
                        return Ok(());
                    }
                    r.push(payload);
                }
                for &row in &r[start..] {
                    if row >= total {
                        return Err(seg_corrupt(format!(
                            "The point directory of leaf {col} lists row {row} of {total}."
                        )));
                    }
                }
                Ok(())
            })?;
        }
        if over {
            *out = false;
            return Ok(());
        }
        r.sort_unstable();
        r.dedup();
        copy_slice_to_host_out(&r, 4, rows_out, nrows_out, out);
        let _ = host_realloc;
        Ok(())
    }
}
pub(super) unsafe fn copy_slice_to_host_out<T: Copy>(
    items: &[T],
    align: usize,
    out_ptr: *mut *mut T,
    out_len: *mut u32,
    out_ok: *mut bool,
) {
    unsafe {
        let cx = sift_r3_mcxt_current();
        let dst: *mut T = host_alloc(cx, items.len().max(1) * size_of::<T>(), align, false).cast();
        sift_pg_base::guard::write_slice(dst, items.as_ref());
        *out_ptr = dst;
        *out_len = items.len() as u32;
        *out_ok = true;
    }
}
pub(super) unsafe fn point_leaf_field(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: &mut SiftErrBuf,
    field: fn(&PointLeafC) -> u32,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let pl = seg_points_read_impl(seg)?;
            *out = if pl.is_null() {
                0
            } else {
                field(&*pl.add(col as usize))
            };
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
unsafe fn row_point_leaf<'a>(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<Option<&'a PointLeafC>, SiftError> {
    unsafe {
        let pl_arr = seg_points_read_impl(seg)?;
        if pl_arr.is_null() {
            return Ok(None);
        }
        let pl = &*pl_arr.add(col as usize);
        Ok((pl.nslots != 0 && !pl.tids).then_some(pl))
    }
}
pub unsafe fn sift_rs_cseg_point_ndense(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { point_leaf_field(seg, col, out, err, |pl| pl.ndense) }
}
pub unsafe fn sift_rs_cseg_point_has(
    seg: *mut SiftColSegmentC,
    col: c_int,
    key: i64,
    row: u32,
    dense_out: &mut bool,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let Some(pl) = row_point_leaf(seg, col)? else {
            *out = false;
            return Ok(());
        };
        let (mut found, mut dense) = (false, false);
        let base = pl.at + u64::from(pl.nslots) * 8;
        point_probe(seg, col, pl, key, |slot, _pos| {
            let payload = slot as u32;
            if payload == SIFT_CPOINT_DENSE as u32 {
                found = true;
                dense = true;
                return Ok(());
            }
            if (payload & SIFT_CPOINT_LIST as u32) == 0 {
                found |= payload == row;
                return Ok(());
            }
            let off = payload & !SIFT_CPOINT_LIST as u32;
            if pl.zrows {
                let mut cnt = 0u32;
                let code = seg_point_list_read_vec(SegPointListReadVecArgs {
                    seg,
                    col,
                    pl,
                    off,
                    max: SIFT_CPOINT_SEG_ROWS - 1,
                    room: u32::MAX,
                    cnt_out: &mut cnt,
                    nwords_out: None,
                })?
                .unwrap_or_default();
                found |= code.binary_search(&u64::from(row)).is_ok();
                return Ok(());
            }
            let cnt = seg_point_list_count_impl(seg, col, pl, off)?;
            let (mut lo, mut hi) = (0u32, cnt);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let mut v = 0u32;
                seg_read_impl(
                    seg,
                    base + u64::from(off + 1 + mid) * 4,
                    4,
                    (&raw mut v).cast(),
                )?;
                if v < row {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo < cnt {
                let mut v = 0u32;
                seg_read_impl(
                    seg,
                    base + u64::from(off + 1 + lo) * 4,
                    4,
                    (&raw mut v).cast(),
                )?;
                found |= v == row;
            }
            Ok(())
        })?;
        *dense_out = dense;
        *out = found;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_point_is_tid(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let pl = seg_points_read_impl(seg)?;
        *out = !pl.is_null() && (*pl.add(col as usize)).nslots != 0 && (*pl.add(col as usize)).tids;
        Ok(())
    }
}
pub(crate) struct SiftRsCsegPointTidsArgs<'a0, 'a1> {
    pub(crate) seg: *mut SiftColSegmentC,
    pub(crate) col: c_int,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: c_int,
    pub(crate) keep: *const u64,
    pub(crate) tids: &'a0 mut *mut u64,
    pub(crate) ntids: &'a1 mut u32,
    pub(crate) out: *mut bool,
}
pub(crate) unsafe fn sift_rs_cseg_point_tids(
    SiftRsCsegPointTidsArgs {
        seg,
        col,
        keys,
        nkeys,
        keep,
        tids,
        ntids,
        out,
    }: SiftRsCsegPointTidsArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = point_tids_impl(PointTidsImplArgs {
            seg,
            col,
            keys,
            nkeys,
            keep,
            limit: SIFT_CPOINT_MAX_ROWS,
            seen: ptr::null_mut(),
            tids_out: tids,
            ntids_out: ntids,
        })?;
        *out = ok;
        Ok(())
    }
}
