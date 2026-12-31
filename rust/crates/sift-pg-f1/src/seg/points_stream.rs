//! Streams heap addresses from a point directory, either in key chunks or by merging list cursors.
use crate::abi::bm::SIFT_CPOINT_TID_LIST;
use crate::seg::dict::{cseg_dict_perm_read_impl, seg_dict_look_impl};
use crate::seg::points::{
    SIFT_CPOINT_CHUNK_MIN, SIFT_CPOINT_MAX_ROWS, address_leaf, code_list_head, cpoint_tid_key, find_addresses,
    lists_all, point_probe, tid_payload, word_at,
};
use crate::seg::seg_corrupt;
use crate::seg::segment::Segment;
use crate::table::host_helpers::host_free;
use core::ffi::c_int;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
const TCUR_BUF: usize = 2048;
const TCUR_MAX: usize = 8;
const CHUNK_FIRST: usize = 32;
const CHUNK_LAST: usize = 4096;
const CHUNK_ROWS: u64 = 16u64 << 20;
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
impl TidCur {
    fn advance(&mut self, seg: Segment<'_>, col: c_int) -> Result<(), SiftError> {
        if self.remaining == 0 {
            if self.bpos != self.blen || self.unread != 0 {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has a list at word {} that is longer than its addresses.",
                    self.off
                )));
            }
            self.have = false;
            return Ok(());
        }
        if self.blen - self.bpos < 10 && self.unread > 0 {
            let rem = (self.blen - self.bpos) as usize;
            let take = (self.unread as usize).min((self.chunk as usize).min(TCUR_BUF - rem));
            self.buf.copy_within((self.bpos as usize)..(self.blen as usize), 0);
            seg.read(self.at, &mut self.buf[rem..rem + take])?;
            self.at += take as u64;
            self.unread -= take as u32;
            self.bpos = 0;
            self.blen = (rem + take) as u32;
            self.chunk = (self.chunk * 2).min(TCUR_BUF as u32);
        }
        let (mut d, mut shift) = (0u64, 0u32);
        loop {
            if self.bpos >= self.blen || shift > 63 {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {col} has a list at word {} that does not hold its addresses.",
                    self.off
                )));
            }
            let b = self.buf[self.bpos as usize];
            self.bpos += 1;
            d |= u64::from(b & 0x7F) << shift;
            shift += 7;
            if (b & 0x80) == 0 {
                break;
            }
        }
        if (self.taken > 0 && d == 0) || (d >> 41) != 0 || ((self.prev + d) >> 41) != 0 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has a list at word {} that does not hold ascending addresses.",
                self.off
            )));
        }
        self.prev += d;
        self.head = cpoint_tid_key(self.prev);
        self.have = true;
        self.taken += 1;
        self.remaining -= 1;
        Ok(())
    }
}
enum StreamMode<'s> {
    Chunked {
        mcxt: McxtRef<'s>,
        keys: Option<&'s [i64]>,
        pfrom: u32,
        nkeys: usize,
        kpos: usize,
        kchunk: usize,
        buf: &'s mut [u64],
        pbuf: usize,
        seen: &'s mut [u64],
    },
    Merged {
        cur: [Option<&'s mut TidCur>; TCUR_MAX],
        n: usize,
        one: &'s [u64],
        pone: usize,
        last: u64,
        any: bool,
    },
}
#[allow(missing_debug_implementations)]
pub(crate) struct PointStream<'s> {
    seg: Segment<'s>,
    col: c_int,
    mode: StreamMode<'s>,
}
impl<'s> PointStream<'s> {
    fn next_chunk(&mut self) -> Result<bool, SiftError> {
        let StreamMode::Chunked { mcxt, keys, pfrom, nkeys, kpos, kchunk, buf, pbuf, seen } = &mut self.mode else {
            return Ok(false);
        };
        while *kpos < *nkeys {
            let k = (*nkeys - *kpos).min(*kchunk);
            let mut places = Vec::new();
            let chunk_keys: &[i64] = match *keys {
                Some(ks) => &ks[*kpos..*kpos + k],
                None => {
                    let mut codes = vec![0u32; k];
                    // SAFETY: `self.seg` is an open segment, and `codes` has room for `k` codes.
                    unsafe {
                        let l = seg_dict_look_impl(self.seg.as_ptr(), self.col)?;
                        cseg_dict_perm_read_impl(&*l, *pfrom + *kpos as u32, k as u32, codes.as_mut_ptr())?;
                    }
                    codes.sort_unstable();
                    places.extend(codes.into_iter().map(i64::from));
                    &places
                }
            };
            let Some(found) = find_addresses(self.seg, self.col, chunk_keys, None, usize::MAX, Some(seen))? else {
                return Err(seg_corrupt(format!(
                    "sift_col: the directory of heap addresses of leaf {} gave no lookup",
                    self.col
                )));
            };
            *kpos += k;
            *kchunk = (*kchunk * 4).min(CHUNK_LAST);
            let prev = core::mem::take(buf);
            if !prev.is_empty() {
                // SAFETY: non-empty `buf` slices were allocated in `mcxt` via `alloc_slice`.
                unsafe { host_free(prev.as_mut_ptr()) };
            }
            *pbuf = 0;
            if !found.is_empty() {
                *buf = mcxt.alloc_slice(&found)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(crate) fn next(&mut self, out: &mut [u64]) -> Result<u32, SiftError> {
        if matches!(self.mode, StreamMode::Chunked { .. }) {
            let mut n = 0usize;
            loop {
                if n >= out.len() {
                    break;
                }
                let StreamMode::Chunked { buf, pbuf, .. } = &mut self.mode else {
                    break;
                };
                if *pbuf >= buf.len() {
                    if !self.next_chunk()? {
                        break;
                    }
                    continue;
                }
                let take = (out.len() - n).min(buf.len() - *pbuf);
                out[n..n + take].copy_from_slice(&buf[*pbuf..*pbuf + take]);
                *pbuf += take;
                n += take;
            }
            return Ok(n as u32);
        }
        let StreamMode::Merged { cur, n: ncur, one, pone, last, any } = &mut self.mode else {
            return Ok(0);
        };
        let mut n = 0usize;
        loop {
            if n >= out.len() {
                break;
            }
            let mut best: Option<usize> = None;
            let mut head = if *pone < one.len() { one[*pone] } else { u64::MAX };
            for (i, slot) in cur[..*ncur].iter().enumerate() {
                if let Some(c) = slot.as_deref()
                    && c.have
                    && c.head < head
                {
                    best = Some(i);
                    head = c.head;
                }
            }
            if best.is_none() && *pone == one.len() {
                break;
            }
            if !*any || head != *last {
                out[n] = head;
                n += 1;
            }
            *last = head;
            *any = true;
            if let Some(bi) = best {
                if let Some(c) = cur[bi].as_deref_mut() {
                    c.advance(self.seg, self.col)?;
                }
            } else {
                *pone += 1;
            }
        }
        Ok(n as u32)
    }
}
pub(crate) fn point_stream_open<'s>(
    seg: Segment<'s>,
    col: c_int,
    keys: &[i64],
    mcxt: McxtRef<'s>,
) -> Result<Option<&'s mut PointStream<'s>>, SiftError> {
    let Some(leaf) = address_leaf(seg, col)? else {
        return Ok(None);
    };
    if keys.len() >= SIFT_CPOINT_CHUNK_MIN as usize && seg.rows() <= CHUNK_ROWS {
        let keys_copy = mcxt.alloc_slice(keys)?;
        let seen = mcxt.alloc_zeroed_slice((leaf.nslots as usize).div_ceil(64).max(1))?;
        return Ok(Some(mcxt.alloc(PointStream {
            seg,
            col,
            mode: StreamMode::Chunked {
                mcxt,
                keys: Some(keys_copy),
                pfrom: 0,
                nkeys: keys_copy.len(),
                kpos: 0,
                kchunk: CHUNK_FIRST,
                buf: &mut [],
                pbuf: 0,
                seen,
            },
        })?));
    }
    let mut slots = Vec::new();
    let mut nlists = 0usize;
    for &key in keys {
        if nlists > TCUR_MAX {
            break;
        }
        point_probe(seg, col, leaf, key, |slot, _| {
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
        return Ok(None);
    }
    let mut cur: [Option<&'s mut TidCur>; TCUR_MAX] = [None, None, None, None, None, None, None, None];
    let mut ncur = 0usize;
    let mut ones = Vec::new();
    let mut rows = 0u64;
    for slot in slots {
        let pay = tid_payload(slot);
        if (pay & 0xFFFF) != SIFT_CPOINT_TID_LIST {
            ones.push(pay);
            rows += 1;
            continue;
        }
        let off = (pay >> 16) as u32;
        let (count, bytes) = code_list_head(seg, col, leaf, off)?;
        let c = mcxt.alloc(TidCur {
            at: word_at(leaf, off + 2),
            unread: bytes,
            remaining: count,
            taken: 0,
            prev: 0,
            head: 0,
            have: false,
            off,
            bpos: 0,
            blen: 0,
            chunk: 256,
            buf: [0u8; TCUR_BUF + 16],
        })?;
        cur[ncur] = Some(c);
        ncur += 1;
        rows += u64::from(count);
    }
    if rows > u64::from(SIFT_CPOINT_MAX_ROWS) {
        return Ok(None);
    }
    if ones.len() > 1 {
        ones.sort_unstable();
        ones.dedup();
    }
    let one: &'s [u64] = if ones.is_empty() { &[] } else { mcxt.alloc_slice(&ones)? };
    for slot in cur[..ncur].iter_mut() {
        if let Some(c) = slot.as_deref_mut() {
            c.advance(seg, col)?;
        }
    }
    Ok(Some(mcxt.alloc(PointStream {
        seg,
        col,
        mode: StreamMode::Merged { cur, n: ncur, one, pone: 0, last: 0, any: false },
    })?))
}
pub(crate) fn point_stream_open_places<'s>(
    seg: Segment<'s>,
    col: c_int,
    from: u32,
    to: u32,
    mcxt: McxtRef<'s>,
) -> Result<Option<&'s mut PointStream<'s>>, SiftError> {
    let Some(leaf) = address_leaf(seg, col)? else {
        return Ok(None);
    };
    if seg.rows() > CHUNK_ROWS {
        return Ok(None);
    }
    let seen = mcxt.alloc_zeroed_slice((leaf.nslots as usize).div_ceil(64).max(1))?;
    Ok(Some(mcxt.alloc(PointStream {
        seg,
        col,
        mode: StreamMode::Chunked {
            mcxt,
            keys: None,
            pfrom: from,
            nkeys: (to - from) as usize,
            kpos: 0,
            kchunk: CHUNK_FIRST,
            buf: &mut [],
            pbuf: 0,
            seen,
        },
    })?))
}
pub(crate) fn dict_codes(seg: Segment<'_>, col: c_int, from: u32, to: u32, keys: &mut [i64]) -> Result<(), SiftError> {
    let k = to - from;
    let mut codes = vec![0u32; k as usize];
    // SAFETY: `seg` is an open segment, and `codes` has room for `k` codes.
    unsafe {
        let l = seg_dict_look_impl(seg.as_ptr(), col)?;
        cseg_dict_perm_read_impl(&*l, from, k, codes.as_mut_ptr())?;
    }
    for (dst, &c) in keys.iter_mut().zip(&codes) {
        *dst = i64::from(c);
    }
    Ok(())
}
pub(crate) fn check_point_tids(
    seg: Segment<'_>,
    col: c_int,
    keys: &[i64],
    nulls: &[u64],
    tids: &[u64],
    listed: &mut u64,
) -> Result<bool, SiftError> {
    let mut rows = Vec::new();
    for (i, (&k, &t)) in keys.iter().zip(tids).enumerate() {
        let is_null = !nulls.is_empty() && ((nulls[i / 64] >> (i % 64)) & 1) != 0;
        if !is_null {
            rows.push((k, t));
        }
    }
    *listed += rows.len() as u64;
    lists_all(seg, col, rows)
}
