//! Safe keyspool, position reader/cache, and phrase-group filter drivers
//! drained from `src/bm25/bridge/pos.c` into `#![forbid(unsafe_code)]` Rust.

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;

use crate::bitmap::blob::ListEncoder;
use crate::bitmap::{SIFT_LIST_BLOCK, tid_gid};
use crate::posting::SIFT_LIST_RESTART_BLOCKS;
use crate::posting::phrase::{
    keyspool_decode_one, keyspool_encode_into, phrase_match_n, phrase_match2, pos_block_span,
    pos_decode_into, pos_find_record, pos_next_record,
};
use crate::posting::posblk::{PosBlk, SIFT_POS_EVERY, SIFT_POS_SHIFT};

const SIFT_TERM_INLINE: u8 = 0x02;
const SIFT_TERM_POS2: u8 = 0x10;
const SIFT_TERM_POS64: u8 = 0x40;

const POS_WINDOW: usize = 4096;
const POS_SLACK: usize = 8;
const POS_READER_WINDOW: usize = 65_536;
const PHRASE_DRIVE_MIN: usize = 4;

fn corrupt_pos(post_off: u64) -> SiftError {
    SiftError::CorruptIndex {
        msg: format!("sift: position stream of the term blob at {post_off} is malformed"),
        detail: String::new(),
    }
}

/* ---- 1. KeySpool driver ---- */

/// Host spool I/O callbacks for keyspool encoding/decoding.
pub trait KeySpoolHost {
    fn spool_write(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn spool_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError>;
    fn spool_rewind(&mut self) -> Result<(), SiftError>;
    fn spool_len(&self) -> u64;
    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn tf_restarts_rewind(&mut self) -> Result<(), SiftError>;
    fn tf_restarts_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError>;
    fn out_restarts_write(&mut self, data: &[u8]) -> Result<(), SiftError>;
}

/// Encodes `keys` in `SIFT_LIST_BLOCK`-sized chunks into a keyspool.
pub fn keyspool_add_all<H: KeySpoolHost>(
    host: &mut H,
    keys: &[u64],
    last: &mut u64,
    maxoff: &mut u32,
) -> Result<(), SiftError> {
    let mut buf = [0u8; SIFT_LIST_BLOCK * 10];
    let mut i = 0usize;
    while i < keys.len() {
        let k = (keys.len() - i).min(SIFT_LIST_BLOCK);
        let bytes = keyspool_encode_into(&keys[i..i + k], last, maxoff, &mut buf);
        host.spool_write(&buf[..bytes])?;
        i += k;
    }
    Ok(())
}

/// Buffered reader over a keyspool (`SiftKeyRead`).
#[derive(Clone, Debug)]
pub struct KeySpoolReader {
    pub left: u64,
    pub at: usize,
    pub len: usize,
    pub n: u32,
    pub last: u64,
    pub head: u64,
    pub buf: [u8; 1024],
}

impl KeySpoolReader {
    pub fn open<H: KeySpoolHost>(host: &mut H, n: u32) -> Result<Self, SiftError> {
        let left = host.spool_len();
        host.spool_rewind()?;
        let mut r = Self {
            left,
            at: 0,
            len: 0,
            n,
            last: 0,
            head: 0,
            buf: [0; 1024],
        };
        if r.n > 0 {
            r.head = r.read_one(host)?;
        }
        Ok(r)
    }

    fn read_one<H: KeySpoolHost>(&mut self, host: &mut H) -> Result<u64, SiftError> {
        if self.len - self.at < 10 && self.left > 0 {
            let rem = self.len - self.at;
            self.buf.copy_within(self.at..self.len, 0);
            self.len = rem;
            self.at = 0;
            let k = (self.left as usize).min(self.buf.len() - self.len);
            host.spool_read(&mut self.buf[self.len..self.len + k])?;
            self.len += k;
            self.left -= k as u64;
        }
        let mut at = self.at;
        let Some(key) = keyspool_decode_one(&self.buf[..self.len], &mut at, &mut self.last) else {
            return Err(SiftError::Invariant {
                msg: "sift: staged keys of a term end mid key".to_owned(),
            });
        };
        self.at = at;
        Ok(key)
    }

    pub fn next_key<H: KeySpoolHost>(&mut self, host: &mut H) -> Result<u64, SiftError> {
        let key = self.head;
        self.n -= 1;
        if self.n > 0 {
            self.head = self.read_one(host)?;
        }
        Ok(key)
    }

    pub fn next_group<H: KeySpoolHost>(
        &mut self,
        host: &mut H,
        out: &mut [u64],
    ) -> Result<usize, SiftError> {
        if self.n == 0 {
            return Ok(0);
        }
        let first = self.next_key(host)?;
        let gid = tid_gid(first);
        out[0] = first;
        let mut k = 1usize;
        while self.n > 0 && tid_gid(self.head) == gid {
            out[k] = self.next_key(host)?;
            k += 1;
        }
        Ok(k)
    }
}

/// Encodes a keyspool as a LIST posting blob, optionally writing to `sw` and emitting
/// Format 11 `SiftListRestart` records (`sift_keyspool_list_restarts`).
pub fn keyspool_encode_list<H: KeySpoolHost>(
    host: &mut H,
    n: u32,
    maxoff: u32,
    write_sw: bool,
    has_tf_restarts: bool,
    has_out_restarts: bool,
) -> Result<u64, SiftError> {
    let mut enc = ListEncoder::default();
    let mut out = Vec::with_capacity(24 + 9 * SIFT_LIST_BLOCK);
    let head_len = if write_sw {
        enc.write_head(n, maxoff, &mut out);
        host.sw_write(&out)?;
        out.len() as u64
    } else {
        enc.head_len(n, maxoff) as u64
    };
    let mut len = head_len;
    if has_tf_restarts {
        host.tf_restarts_rewind()?;
    }
    let mut r = KeySpoolReader::open(host, n)?;
    let mut blk = [0u64; SIFT_LIST_BLOCK];
    let mut i = 0u64;
    let mut b = 0u32;
    while i < u64::from(n) {
        let k = ((u64::from(n) - i) as usize).min(SIFT_LIST_BLOCK);
        if has_out_restarts && b > 0 && (b as usize).is_multiple_of(SIFT_LIST_RESTART_BLOCKS) {
            let mut tf_raw = [0u8; 8];
            if has_tf_restarts {
                host.tf_restarts_read(&mut tf_raw)?;
            }
            let nib_base = u32::from_le_bytes([tf_raw[0], tf_raw[1], tf_raw[2], tf_raw[3]]);
            let esc_base = u32::from_le_bytes([tf_raw[4], tf_raw[5], tf_raw[6], tf_raw[7]]);
            let mut rec = [0u8; 24];
            rec[0..8].copy_from_slice(&len.to_le_bytes());
            rec[8..16].copy_from_slice(&enc.prev.to_le_bytes());
            rec[16..20].copy_from_slice(&nib_base.to_le_bytes());
            rec[20..24].copy_from_slice(&esc_base.to_le_bytes());
            host.out_restarts_write(&rec)?;
        }
        for slot in blk.iter_mut().take(k) {
            *slot = r.next_key(host)?;
        }
        if write_sw {
            out.clear();
            enc.write_block(&blk[..k], &mut out);
            host.sw_write(&out)?;
            len += out.len() as u64;
        } else {
            len += enc.block_len(&blk[..k]) as u64;
        }
        i += SIFT_LIST_BLOCK as u64;
        b += 1;
    }
    Ok(len)
}

/* ---- 2. Position window, random-access cache, and streaming PosReader ---- */

/// Host I/O hooks for reading a term's position stream.
pub trait PosIoHost {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
    fn on_ckpt_bytes(&mut self, _bytes: u64) {}
}

/// Metadata describing one term's position stream.
#[derive(Copy, Clone, Debug)]
pub struct PosMeta {
    pub post_off: u64,
    pub poslen: u64,
    pub df: u32,
    pub nck: u32,
    pub flags: u8,
}

impl PosMeta {
    #[inline]
    pub const fn ckpt_size(self) -> u64 {
        if (self.flags & SIFT_TERM_POS64) != 0 {
            8
        } else {
            4
        }
    }

    #[inline]
    pub const fn ckpt_bytes(self) -> u64 {
        (self.nck as u64) * self.ckpt_size()
    }

    #[inline]
    pub const fn recs_len(self) -> u64 {
        self.poslen - self.ckpt_bytes()
    }

    fn read_ckpts<H: PosIoHost>(
        self,
        host: &mut H,
        blk: u32,
        n: usize,
    ) -> Result<[u64; 2], SiftError> {
        let sz = self.ckpt_size();
        host.on_ckpt_bytes((n as u64) * sz);
        let mut out = [0u64; 2];
        if (self.flags & SIFT_TERM_POS64) != 0 {
            let mut raw = [0u8; 16];
            host.read_pos(u64::from(blk) * 8, &mut raw[..n * 8])?;
            for (i, slot) in out.iter_mut().take(n).enumerate() {
                *slot = u64::from_le_bytes(raw[i * 8..(i + 1) * 8].try_into().unwrap_or([0; 8]));
            }
        } else {
            let mut raw = [0u8; 8];
            host.read_pos(u64::from(blk) * 4, &mut raw[..n * 4])?;
            for (i, slot) in out.iter_mut().take(n).enumerate() {
                *slot = u64::from(u32::from_le_bytes(
                    raw[i * 4..(i + 1) * 4].try_into().unwrap_or([0; 4]),
                ));
            }
        }
        Ok(out)
    }
}

/// Sliding byte window over a term's position records (`PosWin`).
#[derive(Clone, Debug, Default)]
pub struct PosWindow {
    pub buf: Vec<u8>,
    pub lo: u64,
    pub len: usize,
    pub cap: usize,
}

impl PosWindow {
    pub fn ensure<H: PosIoHost>(
        &mut self,
        host: &mut H,
        meta: PosMeta,
        off: u64,
        want: usize,
    ) -> Result<&[u8], SiftError> {
        let ckbytes = meta.ckpt_bytes();
        let recs = meta.recs_len();
        if off > recs {
            return Err(corrupt_pos(meta.post_off));
        }
        if self.buf.is_empty() || want > self.cap {
            let new_cap = want.max(if self.cap > 0 { self.cap } else { POS_WINDOW });
            self.buf.resize(new_cap + POS_SLACK, 0);
            self.cap = new_cap;
            self.len = 0;
        }
        if self.len == 0
            || off < self.lo
            || (off + (want as u64) > self.lo + (self.len as u64)
                && self.lo + (self.len as u64) < recs)
        {
            let have = ((recs - off) as usize).min(self.cap);
            host.read_pos(ckbytes + off, &mut self.buf[..have])?;
            self.buf[have..have + POS_SLACK].fill(0);
            self.lo = off;
            self.len = have;
        }
        let start = (off - self.lo) as usize;
        Ok(&self.buf[start..self.len])
    }

    pub fn load_posblk<H: PosIoHost>(
        &mut self,
        host: &mut H,
        meta: PosMeta,
        blk: u32,
    ) -> Result<PosBlk, SiftError> {
        let has_next = blk + 1 < meta.nck;
        let ckpt = meta.read_ckpts(host, blk, if has_next { 2 } else { 1 })?;
        let Some((off, len, k)) =
            pos_block_span(ckpt[0], ckpt[1], has_next, meta.recs_len(), meta.df, blk)
        else {
            return Err(corrupt_pos(meta.post_off));
        };
        let slice = self.ensure(host, meta, off, len as usize)?;
        if slice.len() < len as usize {
            return Err(corrupt_pos(meta.post_off));
        }
        PosBlk::open(&slice[..len as usize], k as usize).map_err(|_| corrupt_pos(meta.post_off))
    }
}

/// Per-cursor cached position window & decoded `PosBlk` (`sift_post_positions`).
#[derive(Debug, Default)]
pub struct PosCache {
    pub win: PosWindow,
    pub cblk: u32,
    pub bk: Option<PosBlk>,
}

impl PosCache {
    pub fn positions<H: PosIoHost>(
        &mut self,
        host: &mut H,
        meta: PosMeta,
        inline_pos: &[u8],
        rank: u32,
        out: &mut Vec<u32>,
    ) -> Result<(), SiftError> {
        out.clear();
        if (meta.flags & SIFT_TERM_INLINE) != 0 {
            let Some((roff, rlen, n)) = pos_find_record(inline_pos, rank) else {
                return Err(SiftError::CorruptIndex {
                    msg: "sift: truncated position record".to_owned(),
                    detail: String::new(),
                });
            };
            out.resize(n as usize, 0);
            pos_decode_into(&inline_pos[roff..roff + rlen], out);
            return Ok(());
        }
        if (meta.flags & SIFT_TERM_POS2) != 0 {
            let blk = rank >> SIFT_POS_SHIFT;
            let idx = (rank as usize) & (SIFT_POS_EVERY - 1);
            if self.cblk != blk + 1 || self.bk.is_none() {
                self.bk = Some(self.win.load_posblk(host, meta, blk)?);
                self.cblk = blk + 1;
            }
            let vals = self
                .bk
                .as_ref()
                .ok_or_else(|| corrupt_pos(meta.post_off))?
                .get(idx)
                .map_err(|_| corrupt_pos(meta.post_off))?;
            out.extend_from_slice(&vals);
            return Ok(());
        }
        let recs = meta.recs_len();
        let ckpt = meta.read_ckpts(host, rank >> SIFT_POS_SHIFT, 1)?[0];
        let off = ckpt;
        let skip = rank & ((SIFT_POS_EVERY as u32) - 1);
        let mut want = 512usize;
        loop {
            let req = want.min((recs - off) as usize);
            let slice = self.win.ensure(host, meta, off, req)?;
            if let Some((roff, rlen, n)) = pos_find_record(slice, skip) {
                out.resize(n as usize, 0);
                pos_decode_into(&slice[roff..roff + rlen], out);
                return Ok(());
            }
            if (slice.len() as u64) >= recs - off {
                return Err(corrupt_pos(meta.post_off));
            }
            want = want.saturating_mul(2);
        }
    }
}

/// Sequential position stream reader (`SiftPosReader`).
#[derive(Debug)]
pub struct PosReaderState {
    pub meta: PosMeta,
    pub buf: Vec<u8>,
    pub pos: usize,
    pub len: usize,
    pub next: u64,
    pub recs: u64,
    pub win: PosWindow,
    pub leb: Vec<u8>,
    pub blk: u32,
    pub bk: Option<PosBlk>,
    pub given: u32,
}

impl PosReaderState {
    pub fn open(meta: PosMeta, inline_pos: &[u8]) -> Self {
        if (meta.flags & SIFT_TERM_INLINE) != 0 {
            return Self {
                meta,
                buf: inline_pos.to_vec(),
                pos: 0,
                len: meta.poslen as usize,
                next: meta.poslen,
                recs: meta.poslen,
                win: PosWindow::default(),
                leb: Vec::new(),
                blk: 0,
                bk: None,
                given: 0,
            };
        }
        let recs = meta.recs_len();
        if (meta.flags & SIFT_TERM_POS2) != 0 {
            let win = PosWindow {
                cap: POS_READER_WINDOW.min(recs as usize),
                ..PosWindow::default()
            };
            return Self {
                meta,
                buf: Vec::new(),
                pos: 0,
                len: 0,
                next: 0,
                recs,
                win,
                leb: Vec::new(),
                blk: 0,
                bk: None,
                given: 0,
            };
        }
        Self {
            meta,
            buf: vec![0u8; POS_READER_WINDOW],
            pos: 0,
            len: 0,
            next: 0,
            recs,
            win: PosWindow::default(),
            leb: Vec::new(),
            blk: 0,
            bk: None,
            given: 0,
        }
    }

    fn block_record<H: PosIoHost>(&mut self, host: &mut H, rank: u32) -> Result<&[u8], SiftError> {
        let blk = rank >> SIFT_POS_SHIFT;
        if rank >= self.meta.df {
            return Err(corrupt_pos(self.meta.post_off));
        }
        if self.blk != blk + 1 || self.bk.is_none() {
            self.bk = Some(self.win.load_posblk(host, self.meta, blk)?);
            self.blk = blk + 1;
        }
        let idx = (rank as usize) & (SIFT_POS_EVERY - 1);
        self.leb = self
            .bk
            .as_ref()
            .ok_or_else(|| corrupt_pos(self.meta.post_off))?
            .to_leb_record(idx)
            .map_err(|_| corrupt_pos(self.meta.post_off))?;
        self.given = rank + 1;
        Ok(&self.leb)
    }

    pub fn next_record<H: PosIoHost>(&mut self, host: &mut H) -> Result<&[u8], SiftError> {
        if (self.meta.flags & SIFT_TERM_POS2) != 0 {
            let r = self.given;
            return self.block_record(host, r);
        }
        loop {
            if let Some((consumed, _, _)) = pos_next_record(&self.buf[self.pos..self.len]) {
                let start = self.pos;
                self.pos += consumed;
                self.given += 1;
                return Ok(&self.buf[start..start + consumed]);
            }
            if self.next >= self.recs {
                return Err(corrupt_pos(self.meta.post_off));
            }
            let keep = self.len - self.pos;
            if keep == self.buf.len() {
                let new_cap = (self.buf.len() * 2).max(POS_READER_WINDOW);
                self.buf.resize(new_cap, 0);
            }
            self.buf.copy_within(self.pos..self.len, 0);
            let have = ((self.recs - self.next) as usize).min(self.buf.len() - keep);
            host.read_pos(
                self.meta.ckpt_bytes() + self.next,
                &mut self.buf[keep..keep + have],
            )?;
            self.next += have as u64;
            self.pos = 0;
            self.len = keep + have;
        }
    }

    pub fn record_at<H: PosIoHost>(&mut self, host: &mut H, rank: u32) -> Result<&[u8], SiftError> {
        if (self.meta.flags & SIFT_TERM_POS2) != 0 {
            return self.block_record(host, rank);
        }
        while self.given < rank {
            let _ = self.next_record(host)?;
        }
        self.next_record(host)
    }

    pub fn ckpt_ok<H: PosIoHost>(&self, host: &mut H, rank: u32) -> Result<bool, SiftError> {
        if (self.meta.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS2)) != 0
            || !(rank as usize).is_multiple_of(SIFT_POS_EVERY)
        {
            return Ok(true);
        }
        let ckpt = self
            .meta
            .read_ckpts(host, rank / (SIFT_POS_EVERY as u32), 1)?[0];
        Ok(ckpt == self.next - ((self.len - self.pos) as u64))
    }

    pub fn rest(&self) -> u64 {
        if (self.meta.flags & SIFT_TERM_POS2) != 0 {
            u64::from(self.meta.df - self.given)
        } else {
            ((self.len - self.pos) as u64) + (self.recs - self.next)
        }
    }
}

/* ---- 3. Phrase matching & group filtering ---- */

/// Evaluates an N-term phrase match over `vecs` with target `offs` (`phrase_match`).
#[must_use]
pub fn phrase_eval_match(vecs: &[&[u32]], offs: &[u32]) -> bool {
    let nterms = vecs.len();
    if nterms < 2 {
        return false;
    }
    if nterms == 2 {
        return phrase_match2(vecs[0], offs[0], vecs[1], offs[1]);
    }
    let mut drive = 0usize;
    if vecs[0].len() > PHRASE_DRIVE_MIN {
        for (k, v) in vecs.iter().enumerate().skip(1) {
            if v.len() < vecs[drive].len() {
                drive = k;
            }
        }
    }
    let mut ord_vecs: Vec<&[u32]> = Vec::with_capacity(nterms);
    let mut ord_offs: Vec<u32> = Vec::with_capacity(nterms);
    ord_vecs.push(vecs[drive]);
    ord_offs.push(offs[drive]);
    for k in 0..nterms {
        if k != drive {
            ord_vecs.push(vecs[k]);
            ord_offs.push(offs[k]);
        }
    }
    let mut starts = vec![0u32; ord_vecs[0].len()];
    phrase_match_n(&ord_vecs, &ord_offs, &mut starts)
}

/// Filters every `(page, off)` document in `pages`/`src_off` via `pred(page, off)`,
/// writing compacted surviving offset rows into `dst_buf` and returning `Some(new_pages)`
/// or `None` if no documents survived (`phrase_group`).
pub fn filter_phrase_group<F>(
    pages: [u64; 4],
    w: usize,
    src_off: &[u8],
    dst_buf: &mut [u8],
    mut pred: F,
) -> Result<Option<[u64; 4]>, SiftError>
where
    F: FnMut(i32, i32) -> Result<bool, SiftError>,
{
    if (pages[0] | pages[1] | pages[2] | pages[3]) == 0 {
        return Ok(None);
    }
    let mut out_pages = [0u64; 4];
    let mut src_at = 0usize;
    let mut dst_at = 0usize;
    for (wd, &pw) in pages.iter().enumerate() {
        let mut m = pw;
        while m != 0 {
            let page = (wd * 64 + m.trailing_zeros() as usize) as i32;
            let mut mask = [0u64; SIFT_OFFMASK_WORDS];
            let row = &src_off[src_at..src_at + w];
            for (bi, &byte) in row.iter().enumerate() {
                mask[bi >> 3] |= u64::from(byte) << ((bi & 7) * 8);
            }
            src_at += w;
            let mut any = 0u64;
            for (k, word) in mask.iter_mut().enumerate() {
                let mut b = *word;
                while b != 0 {
                    let bit = b.trailing_zeros() as usize;
                    let off = (k * 64 + bit) as i32;
                    if !pred(page, off)? {
                        *word &= !(1u64 << bit);
                    }
                    b &= b - 1;
                }
                any |= *word;
            }
            if any != 0 {
                out_pages[wd] |= 1u64 << (page & 63);
                for (bi, slot) in dst_buf[dst_at..dst_at + w].iter_mut().enumerate() {
                    *slot = ((mask[bi >> 3] >> ((bi & 7) * 8)) & 0xff) as u8;
                }
                dst_at += w;
            }
            m &= m - 1;
        }
    }
    if (out_pages[0] | out_pages[1] | out_pages[2] | out_pages[3]) == 0 {
        return Ok(None);
    }
    Ok(Some(out_pages))
}
