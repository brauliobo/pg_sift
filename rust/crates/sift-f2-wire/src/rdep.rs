//! Format 2.4 shared reverse-dependency postings directory (`RDEP` v1)
//! matching `src/col/f2/rdep.{h,c}`.
//!
//! Maps `(domain, binding_id, canonical_dep_key) -> sorted u32 slice IDs`
//! using the smallest of 4 adaptive representations:
//! - `SIFT_RDEP_ENC_SINGLETON` (0): inline in `post_off`, 0 extra bytes
//! - `SIFT_RDEP_ENC_DELTA` (1): varint count + delta-varint slice IDs
//! - `SIFT_RDEP_ENC_RUNS` (2): varint nruns + `(gap, rlen - 1)` varint pairs
//! - `SIFT_RDEP_ENC_BITMAP` (3): varint base + varint nbits + packed bitset

use core::ffi::CStr;
use sift_host::SiftError;

use crate::le;

use sift_host::{corrupt_index as corrupt, invalid_param as invalid};

#[inline]
const fn rup8(n: usize) -> usize {
    (n + 7) & !7
}

pub const SIFT_RDEP_MAGIC: u32 = 0x5045_4452; // "RDEP"
pub const SIFT_RDEP_VERSION: u16 = 1;

pub const SIFT_RDEP_DOMAIN_CANDIDATE_ONLY: u8 = 0;
pub const SIFT_RDEP_DOMAIN_LOOKUP_ENTITY: u8 = 1;
pub const SIFT_RDEP_DOMAIN_LOOKUP_MAP: u8 = 2;
pub const SIFT_RDEP_DOMAIN_SCOPE_MEMBER: u8 = 3;

pub const SIFT_RDEP_ENC_SINGLETON: u8 = 0;
pub const SIFT_RDEP_ENC_DELTA: u8 = 1;
pub const SIFT_RDEP_ENC_RUNS: u8 = 2;
pub const SIFT_RDEP_ENC_BITMAP: u8 = 3;

const RDEP_MAX_CANON_KEY: usize = u16::MAX as usize;
const RDEP_BITMAP_MAX_BITS: u32 = 1u32 << 24;

/// 32-byte `RDEP` directory header (`SiftRdepDirHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RdepDirHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentries: u32,
    pub max_slice: u32,
    pub entries_off: u32,
    pub key_data_off: u32,
    pub post_data_off: u32,
    pub total_bytes: u32,
}

const _: () = assert!(core::mem::size_of::<RdepDirHdr>() == 32);

impl RdepDirHdr {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("RDEP directory header is truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            nentries: le::u32_at(b, 8),
            max_slice: le::u32_at(b, 12),
            entries_off: le::u32_at(b, 16),
            key_data_off: le::u32_at(b, 20),
            post_data_off: le::u32_at(b, 24),
            total_bytes: le::u32_at(b, 28),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.nentries);
        le::put_u32_at(dst, 12, self.max_slice);
        le::put_u32_at(dst, 16, self.entries_off);
        le::put_u32_at(dst, 20, self.key_data_off);
        le::put_u32_at(dst, 24, self.post_data_off);
        le::put_u32_at(dst, 28, self.total_bytes);
    }
}

/// 32-byte `RDEP` directory entry (`SiftRdepEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RdepEntry {
    pub binding_id: u64,
    pub key_hash: u64,
    pub key_off: u32,
    pub key_len: u16,
    pub domain: u8,
    pub enc: u8,
    pub post_off: u32,
    pub post_len: u32,
}

const _: () = assert!(core::mem::size_of::<RdepEntry>() == 32);

impl RdepEntry {
    pub const WIRE_SIZE: usize = 32;

    fn parse(b: &[u8; Self::WIRE_SIZE]) -> Self {
        Self {
            binding_id: le::u64_at(b, 0),
            key_hash: le::u64_at(b, 8),
            key_off: le::u32_at(b, 16),
            key_len: le::u16_at(b, 20),
            domain: b[22],
            enc: b[23],
            post_off: le::u32_at(b, 24),
            post_len: le::u32_at(b, 28),
        }
    }

    const fn sort_key(&self) -> (u8, u64, u64) {
        (self.domain, self.binding_id, self.key_hash)
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.binding_id);
        le::put_u64_at(dst, 8, self.key_hash);
        le::put_u32_at(dst, 16, self.key_off);
        le::put_u16_at(dst, 20, self.key_len);
        dst[22] = self.domain;
        dst[23] = self.enc;
        le::put_u32_at(dst, 24, self.post_off);
        le::put_u32_at(dst, 28, self.post_len);
    }
}

/// Order-preserving unsigned key encoding of `i64` (`sift_rdep_i64_key`).
#[inline]
pub const fn rdep_i64_key(v: i64) -> u64 {
    (v as u64) ^ (1u64 << 63)
}

use sift_abi::varint::varint_len as varint_size;

/// Encodes `v` as LEB128 varint into `out`, returning bytes written (`sift_varint_put`).
pub fn varint_put(out: &mut Vec<u8>, v: u64) -> usize {
    let start = out.len();
    sift_abi::varint::put_varint(out, v);
    out.len() - start
}

/// Decodes one LEB128 varint from `buf[*pos..]` (`sift_varint_get`).
pub use crate::meas_mask::get_varint_u64_checked as varint_get;

/// Encodes up to 3 optional byte slices into a canonical composite key
/// (`sift_rdep_encode_composite`).
pub fn encode_composite_key(p0: Option<&[u8]>, p1: Option<&[u8]>, p2: Option<&[u8]>) -> Result<Vec<u8>, SiftError> {
    let parts = [p0, p1, p2];
    let need: usize = 12 + parts.iter().filter_map(|p| p.map(<[u8]>::len)).sum::<usize>();
    if need > RDEP_MAX_CANON_KEY {
        return Err(invalid("RDEP composite canonical key exceeds 65535 bytes"));
    }
    let mut out = Vec::with_capacity(need);
    for p in parts {
        match p {
            Some(bytes) => {
                out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                out.extend_from_slice(bytes);
            }
            None => {
                out.extend_from_slice(&u32::MAX.to_le_bytes());
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
struct RdepRec {
    domain: u8,
    binding_id: u64,
    key_hash: u64,
    key: Vec<u8>,
    slice_id: u32,
}

/// Builder for `RDEP` v1 reverse-dependency postings (`SiftRdepBuilder`).
#[derive(Clone, Debug, Default)]
pub struct RdepBuilder {
    recs: Vec<RdepRec>,
    max_bytes: u64,
    approx_bytes: u64,
    overflow: bool,
}

impl RdepBuilder {
    pub fn new(max_bytes: u64) -> Self {
        Self { recs: Vec::new(), max_bytes, approx_bytes: 0, overflow: false }
    }

    #[inline]
    pub const fn overflowed(&self) -> bool {
        self.overflow
    }

    pub fn add_hash(&mut self, domain: u8, binding_id: u64, key_hash: u64, slice_id: u32) {
        self.add_raw(domain, binding_id, key_hash, Vec::new(), slice_id);
    }

    pub fn add_i64(&mut self, domain: u8, binding_id: u64, key: i64, slice_id: u32) {
        self.add_hash(domain, binding_id, rdep_i64_key(key), slice_id);
    }

    pub fn add_composite(
        &mut self,
        domain: u8,
        binding_id: u64,
        key_hash: u64,
        p0: Option<&[u8]>,
        p1: Option<&[u8]>,
        p2: Option<&[u8]>,
        slice_id: u32,
    ) {
        let Ok(canon) = encode_composite_key(p0, p1, p2) else {
            self.overflow = true;
            return;
        };
        self.add_raw(domain, binding_id, key_hash, canon, slice_id);
    }

    fn add_raw(&mut self, domain: u8, binding_id: u64, key_hash: u64, key: Vec<u8>, slice_id: u32) {
        if self.overflow {
            return;
        }
        let add = 32u64 + key.len() as u64;
        if self.max_bytes > 0 && self.approx_bytes.saturating_add(add) > self.max_bytes {
            self.overflow = true;
            return;
        }
        self.approx_bytes += add;
        self.recs.push(RdepRec { domain, binding_id, key_hash, key, slice_id });
    }

    /// Serializes the `RDEP` v1 directory, selecting the smallest posting
    /// encoding for each distinct key (`sift_rdep_builder_finish`).
    pub fn finish(mut self, max_slice: u32) -> Result<Option<Vec<u8>>, SiftError> {
        if self.overflow || self.recs.is_empty() {
            return Ok(None);
        }
        sift_host::sort::sort_by(&mut self.recs, &mut |a, b| {
            a.domain
                .cmp(&b.domain)
                .then_with(|| a.binding_id.cmp(&b.binding_id))
                .then_with(|| a.key_hash.cmp(&b.key_hash))
                .then_with(|| a.key.len().cmp(&b.key.len()))
                .then_with(|| a.key.cmp(&b.key))
                .then_with(|| a.slice_id.cmp(&b.slice_id))
        });

        let mut entries: Vec<RdepEntry> = Vec::new();
        let mut kbuf: Vec<u8> = Vec::new();
        let mut pbuf: Vec<u8> = Vec::new();
        let mut slices: Vec<u32> = Vec::new();

        for grp in self.recs.chunk_by(|a, b| same_key(a, b)) {
            let first = &grp[0];
            slices.clear();
            for rec in grp {
                if slices.last().copied() != Some(rec.slice_id) {
                    slices.push(rec.slice_id);
                }
            }
            let key_off = if first.key.is_empty() {
                0
            } else {
                let off = u32::try_from(kbuf.len()).map_err(|_| invalid("RDEP key buffer overflows u32"))?;
                kbuf.extend_from_slice(&first.key);
                off
            };
            let mut entry = RdepEntry {
                binding_id: first.binding_id,
                key_hash: first.key_hash,
                key_off,
                key_len: first.key.len() as u16,
                domain: first.domain,
                enc: 0,
                post_off: 0,
                post_len: 0,
            };
            encode_posting(&slices, &mut entry, &mut pbuf)?;
            entries.push(entry);
        }

        let entries_off = RdepDirHdr::WIRE_SIZE;
        let key_data_off = entries_off + entries.len() * RdepEntry::WIRE_SIZE;
        let post_data_off = rup8(key_data_off + kbuf.len());
        let total = rup8(post_data_off + pbuf.len());
        let total_u32 = u32::try_from(total).map_err(|_| invalid("RDEP total_bytes overflows u32"))?;

        let hdr = RdepDirHdr {
            magic: SIFT_RDEP_MAGIC,
            version: SIFT_RDEP_VERSION,
            flags: 0,
            nentries: entries.len() as u32,
            max_slice,
            entries_off: entries_off as u32,
            key_data_off: key_data_off as u32,
            post_data_off: post_data_off as u32,
            total_bytes: total_u32,
        };
        let mut out = vec![0u8; total];
        hdr.encode(&mut out[..RdepDirHdr::WIRE_SIZE]);
        for (idx, e) in entries.iter().enumerate() {
            let off = entries_off + idx * RdepEntry::WIRE_SIZE;
            e.encode(&mut out[off..off + RdepEntry::WIRE_SIZE]);
        }
        out[key_data_off..key_data_off + kbuf.len()].copy_from_slice(&kbuf);
        out[post_data_off..post_data_off + pbuf.len()].copy_from_slice(&pbuf);
        Ok(Some(out))
    }
}

fn same_key(a: &RdepRec, b: &RdepRec) -> bool {
    a.domain == b.domain && a.binding_id == b.binding_id && a.key_hash == b.key_hash && a.key == b.key
}

fn next_run(slices: &[u32], idx: &mut usize) -> (u32, u32) {
    let mut i = *idx;
    let start = slices[i];
    let mut end = start + 1;
    while i + 1 < slices.len() && slices[i + 1] == end {
        end += 1;
        i += 1;
    }
    *idx = i + 1;
    (start, end)
}

fn encode_posting(slices: &[u32], entry: &mut RdepEntry, post: &mut Vec<u8>) -> Result<(), SiftError> {
    if slices.len() == 1 {
        entry.enc = SIFT_RDEP_ENC_SINGLETON;
        entry.post_off = slices[0];
        entry.post_len = 0;
        return Ok(());
    }
    let n = slices.len();
    let mut delta_sz = varint_size(n as u64) + varint_size(u64::from(slices[0]));
    for w in slices.windows(2) {
        delta_sz += varint_size(u64::from(w[1] - w[0] - 1));
    }

    let mut runs_body = 0usize;
    let mut nruns = 0u64;
    for_each_run(slices, |gap, span_m1| {
        runs_body += varint_size(gap) + varint_size(span_m1);
        nruns += 1;
    });
    let runs_sz = varint_size(nruns) + runs_body;

    let base = slices[0];
    let span = u64::from(slices[n - 1] - base) + 1;
    let bm_ok = span <= u64::from(RDEP_BITMAP_MAX_BITS);
    let nbits = span as u32;
    let nbytes = (nbits as usize).div_ceil(8);
    let bm_sz = varint_size(u64::from(base)) + varint_size(u64::from(nbits)) + nbytes;

    let start_off = u32::try_from(post.len()).map_err(|_| invalid("RDEP posting buffer overflows u32"))?;
    entry.post_off = start_off;

    if bm_ok && bm_sz <= delta_sz && bm_sz <= runs_sz {
        entry.enc = SIFT_RDEP_ENC_BITMAP;
        varint_put(post, u64::from(base));
        varint_put(post, u64::from(nbits));
        let bm_start = post.len();
        post.resize(bm_start + nbytes, 0);
        for &s in slices {
            let bit = (s - base) as usize;
            post[bm_start + (bit >> 3)] |= 1u8 << (bit & 7);
        }
        entry.post_len = bm_sz as u32;
    } else if runs_sz <= delta_sz {
        entry.enc = SIFT_RDEP_ENC_RUNS;
        varint_put(post, nruns);
        for_each_run(slices, |gap, span_m1| {
            varint_put(post, gap);
            varint_put(post, span_m1);
        });
        entry.post_len = runs_sz as u32;
    } else {
        entry.enc = SIFT_RDEP_ENC_DELTA;
        varint_put(post, n as u64);
        varint_put(post, u64::from(slices[0]));
        for w in slices.windows(2) {
            varint_put(post, u64::from(w[1] - w[0] - 1));
        }
        entry.post_len = delta_sz as u32;
    }
    Ok(())
}

/// Damage found in a stored directory; the text completes "The ... is damaged: %s."
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RdepDamage(pub &'static CStr);

impl From<RdepDamage> for SiftError {
    fn from(damage: RdepDamage) -> Self {
        corrupt(format!("The reverse dependency directory is damaged: {}.", damage.0.to_string_lossy()))
    }
}

const BAD_POSTING: RdepDamage = RdepDamage(c"a reverse dependency posting is malformed");

fn slice_id(v: Option<u64>) -> Result<u32, RdepDamage> {
    v.and_then(|v| u32::try_from(v).ok()).ok_or(BAD_POSTING)
}

fn decode_posting(e: &RdepEntry, post_base: &[u8], mut cb: impl FnMut(u32)) -> Result<(), RdepDamage> {
    if e.enc == SIFT_RDEP_ENC_SINGLETON {
        cb(if e.post_len == 0 { e.post_off } else { return Err(BAD_POSTING) });
        return Ok(());
    }
    let bytes = post_base.get(e.post_off as usize..).and_then(|b| b.get(..e.post_len as usize)).ok_or(BAD_POSTING)?;
    let mut pos = 0usize;
    let mut next = || varint_get(bytes, &mut pos).ok_or(BAD_POSTING);
    match e.enc {
        SIFT_RDEP_ENC_DELTA => {
            let count = next()?;
            let mut at = slice_id(Some(next()?))?;
            cb(at);
            for _ in 1..count {
                at = slice_id(next()?.checked_add(u64::from(at) + 1))?;
                cb(at);
            }
            if count == 0 || pos != bytes.len() { Err(BAD_POSTING) } else { Ok(()) }
        }
        SIFT_RDEP_ENC_RUNS => {
            let nruns = next()?;
            let mut min_start = 0u64;
            for _ in 0..nruns {
                let first = slice_id(next()?.checked_add(min_start))?;
                let last = slice_id(next()?.checked_add(u64::from(first)))?;
                (first..=last).for_each(&mut cb);
                min_start = u64::from(last) + 2;
            }
            if nruns == 0 || pos != bytes.len() { Err(BAD_POSTING) } else { Ok(()) }
        }
        SIFT_RDEP_ENC_BITMAP => {
            let (base, nbits) = (slice_id(Some(next()?))?, next()?);
            let bits = &bytes[pos..];
            if nbits == 0 || bits.len() as u64 != nbits.div_ceil(8) || nbits - 1 > u64::from(u32::MAX - base) {
                return Err(BAD_POSTING);
            }
            for (at, &byte) in (0u64..).step_by(8).zip(bits) {
                let mut left = byte;
                while left != 0 {
                    let bit = at + u64::from(left.trailing_zeros());
                    if bit < nbits {
                        cb(base + bit as u32);
                    }
                    left &= left - 1;
                }
            }
            Ok(())
        }
        _ => Err(BAD_POSTING),
    }
}

/// Zero-copy reader for an `RDEP` v1 reverse-dependency directory.
#[derive(Copy, Clone, Debug)]
pub struct RdepDir<'a> {
    entries: &'a [[u8; RdepEntry::WIRE_SIZE]],
    key_base: &'a [u8],
    post_base: &'a [u8],
}

impl<'a> RdepDir<'a> {
    /// Checks the header and the bounds of the tables, not the entries.
    pub fn open(data: &'a [u8]) -> Result<Self, RdepDamage> {
        let hdr = RdepDirHdr::decode(data)
            .map_err(|_| RdepDamage(c"the reverse dependency directory header is truncated"))?;
        if hdr.magic != SIFT_RDEP_MAGIC
            || hdr.version != SIFT_RDEP_VERSION
            || hdr.flags != 0
            || hdr.entries_off as usize != RdepDirHdr::WIRE_SIZE
            || hdr.total_bytes as usize > data.len()
            || (hdr.total_bytes as usize) < RdepDirHdr::WIRE_SIZE
        {
            return Err(RdepDamage(c"the reverse dependency directory header has invalid fields"));
        }
        let entries_end = u64::from(hdr.entries_off) + u64::from(hdr.nentries) * (RdepEntry::WIRE_SIZE as u64);
        if entries_end > u64::from(hdr.total_bytes) {
            return Err(RdepDamage(c"the reverse dependency entry table exceeds the section"));
        }
        if u64::from(hdr.key_data_off) != entries_end
            || hdr.post_data_off < hdr.key_data_off
            || hdr.post_data_off > hdr.total_bytes
        {
            return Err(RdepDamage(c"the reverse dependency offsets are invalid"));
        }
        Ok(Self {
            entries: data[hdr.entries_off as usize..hdr.key_data_off as usize].as_chunks().0,
            key_base: &data[hdr.key_data_off as usize..hdr.post_data_off as usize],
            post_base: &data[hdr.post_data_off as usize..hdr.total_bytes as usize],
        })
    }

    /// Opens the directory and checks every entry, posting and the order of the keys.
    pub fn open_checked(data: &'a [u8]) -> Result<Self, RdepDamage> {
        let dir = Self::open(data)?;
        let mut prev = None;
        for e in dir.entries() {
            if e.enc > SIFT_RDEP_ENC_BITMAP {
                return Err(RdepDamage(c"a reverse dependency entry has an unknown encoding"));
            }
            let key = (e.key_off as usize)
                .checked_add(usize::from(e.key_len))
                .and_then(|end| dir.key_base.get(if e.key_len == 0 { 0..0 } else { e.key_off as usize..end }))
                .ok_or(RdepDamage(c"a reverse dependency canonical key lies outside the directory"))?;
            decode_posting(&e, dir.post_base, |_| ())?;
            let at = Some((e.sort_key(), e.key_len, key));
            if prev >= at {
                return Err(RdepDamage(c"the reverse dependency directory is not strictly sorted"));
            }
            prev = at;
        }
        Ok(dir)
    }

    fn entries(&self) -> impl Iterator<Item = RdepEntry> + use<'a> {
        self.entries.iter().map(RdepEntry::parse)
    }

    /// Gives `cb` every slice that depends on the key, and returns the number of postings read.
    pub fn lookup(
        &self,
        domain: u8,
        binding_id: u64,
        key_hash: u64,
        mut cb: impl FnMut(u32),
    ) -> Result<u32, RdepDamage> {
        let want = (domain, binding_id, key_hash);
        let first = self.entries.partition_point(|b| RdepEntry::parse(b).sort_key() < want);
        let mut postings = 0;
        for e in self.entries[first..].iter().map(RdepEntry::parse).take_while(|e| e.sort_key() == want) {
            decode_posting(&e, self.post_base, &mut cb)?;
            postings += 1;
        }
        Ok(postings)
    }

    /// Looks up an `i64` key.
    pub fn lookup_i64(&self, domain: u8, binding_id: u64, key: i64, cb: impl FnMut(u32)) -> Result<u32, RdepDamage> {
        self.lookup(domain, binding_id, rdep_i64_key(key), cb)
    }

    /// Iterates every `(domain, binding_id, key_hash, slice_id)` tuple.
    pub fn for_each(&self, mut cb: impl FnMut(u8, u64, u64, u32)) -> Result<(), RdepDamage> {
        self.entries()
            .try_for_each(|e| decode_posting(&e, self.post_base, |sid| cb(e.domain, e.binding_id, e.key_hash, sid)))
    }

    /// Iterates every distinct key entry.
    pub fn for_each_key(&self, mut cb: impl FnMut(u8, u64, u64)) {
        self.entries().for_each(|e| cb(e.domain, e.binding_id, e.key_hash));
    }
}

fn for_each_run(slices: &[u32], mut f: impl FnMut(u64, u64)) {
    let mut i = 0usize;
    let mut prev_end = 0u32;
    let mut r = 0u64;
    while i != slices.len() {
        let (start, end) = next_run(slices, &mut i);
        let gap = if r == 0 { u64::from(start) } else { u64::from(start - prev_end - 1) };
        f(gap, u64::from(end - start - 1));
        prev_end = end;
        r += 1;
    }
}
