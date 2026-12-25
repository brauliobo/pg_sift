//! Format 2.4 shared reverse-dependency postings directory (`RDEP` v1)
//! matching `src/col/f2/rdep.{h,c}`.
//!
//! Maps `(domain, binding_id, canonical_dep_key) -> sorted u32 slice IDs`
//! using the smallest of 4 adaptive representations:
//! - `SIFT_RDEP_ENC_SINGLETON` (0): inline in `post_off`, 0 extra bytes
//! - `SIFT_RDEP_ENC_DELTA` (1): varint count + delta-varint slice IDs
//! - `SIFT_RDEP_ENC_RUNS` (2): varint nruns + `(gap, rlen - 1)` varint pairs
//! - `SIFT_RDEP_ENC_BITMAP` (3): varint base + varint nbits + packed bitset

use core::cmp::Ordering;

use sift_host::SiftError;

use crate::{corrupt, invalid, le, range_within, rup8};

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

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        let Some((head, _)) = b.split_at_checked(Self::WIRE_SIZE) else {
            return Err(corrupt("SiftRdepEntry truncated"));
        };
        Ok(Self {
            binding_id: le::u64_at(head, 0),
            key_hash: le::u64_at(head, 8),
            key_off: le::u32_at(head, 16),
            key_len: le::u16_at(head, 20),
            domain: head[22],
            enc: head[23],
            post_off: le::u32_at(head, 24),
            post_len: le::u32_at(head, 28),
        })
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
pub use sift_f2_wire::meas_mask::get_varint_u64_checked as varint_get;

/// Encodes up to 3 optional byte slices into a canonical composite key
/// (`sift_rdep_encode_composite`).
pub fn encode_composite_key(
    p0: Option<&[u8]>,
    p1: Option<&[u8]>,
    p2: Option<&[u8]>,
) -> Result<Vec<u8>, SiftError> {
    let parts = [p0, p1, p2];
    let need: usize = 12
        + parts
            .iter()
            .filter_map(|p| p.map(<[u8]>::len))
            .sum::<usize>();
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
        Self {
            recs: Vec::new(),
            max_bytes,
            approx_bytes: 0,
            overflow: false,
        }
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
        self.recs.push(RdepRec {
            domain,
            binding_id,
            key_hash,
            key,
            slice_id,
        });
    }

    /// Serializes the `RDEP` v1 directory, selecting the smallest posting
    /// encoding for each distinct key (`sift_rdep_builder_finish`).
    pub fn finish(mut self, max_slice: u32) -> Result<Option<Vec<u8>>, SiftError> {
        if self.overflow || self.recs.is_empty() {
            return Ok(None);
        }
        self.recs.sort_by(|a, b| {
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

        let mut i = 0usize;
        while i < self.recs.len() {
            let first = &self.recs[i];
            slices.clear();
            while i < self.recs.len() && same_key(first, &self.recs[i]) {
                let sid = self.recs[i].slice_id;
                if slices.last().copied() != Some(sid) {
                    slices.push(sid);
                }
                i += 1;
            }
            let key_off = if first.key.is_empty() {
                0
            } else {
                let off = u32::try_from(kbuf.len())
                    .map_err(|_| invalid("RDEP key buffer overflows u32"))?;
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
        let total_u32 =
            u32::try_from(total).map_err(|_| invalid("RDEP total_bytes overflows u32"))?;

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
    a.domain == b.domain
        && a.binding_id == b.binding_id
        && a.key_hash == b.key_hash
        && a.key == b.key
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

fn encode_posting(
    slices: &[u32],
    entry: &mut RdepEntry,
    post: &mut Vec<u8>,
) -> Result<(), SiftError> {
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
    let mut prev_end = 0u32;
    let mut i = 0usize;
    while i < n {
        let (start, end) = next_run(slices, &mut i);
        let gap = if nruns == 0 {
            u64::from(start)
        } else {
            u64::from(start - prev_end - 1)
        };
        runs_body += varint_size(gap) + varint_size(u64::from(end - start - 1));
        prev_end = end;
        nruns += 1;
    }
    let runs_sz = varint_size(nruns) + runs_body;

    let base = slices[0];
    let span = u64::from(slices[n - 1] - base) + 1;
    let bm_ok = span <= u64::from(RDEP_BITMAP_MAX_BITS);
    let nbits = span as u32;
    let nbytes = (nbits as usize).div_ceil(8);
    let bm_sz = varint_size(u64::from(base)) + varint_size(u64::from(nbits)) + nbytes;

    let start_off =
        u32::try_from(post.len()).map_err(|_| invalid("RDEP posting buffer overflows u32"))?;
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
        let mut idx = 0usize;
        let mut r = 0u64;
        let mut p_end = 0u32;
        while idx < n {
            let (start, end) = next_run(slices, &mut idx);
            let gap = if r == 0 {
                u64::from(start)
            } else {
                u64::from(start - p_end - 1)
            };
            varint_put(post, gap);
            varint_put(post, u64::from(end - start - 1));
            p_end = end;
            r += 1;
        }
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

fn decode_posting(
    e: &RdepEntry,
    post_base: &[u8],
    mut cb: impl FnMut(u32),
) -> Result<(), SiftError> {
    if e.enc == SIFT_RDEP_ENC_SINGLETON {
        if e.post_len != 0 {
            return Err(corrupt("RDEP singleton posting has non-zero post_len"));
        }
        cb(e.post_off);
        return Ok(());
    }
    if e.post_len == 0
        || !range_within(
            u64::from(e.post_off),
            u64::from(e.post_len),
            post_base.len() as u64,
        )
    {
        return Err(corrupt("RDEP posting slice out of bounds"));
    }
    let slice = &post_base[e.post_off as usize..(e.post_off + e.post_len) as usize];
    let mut pos = 0usize;

    match e.enc {
        SIFT_RDEP_ENC_DELTA => {
            let cnt = varint_get(slice, &mut pos)
                .filter(|&c| c > 0)
                .ok_or_else(|| corrupt("RDEP delta count malformed"))?;
            let mut prev = 0u64;
            for i in 0..cnt {
                let d = varint_get(slice, &mut pos)
                    .ok_or_else(|| corrupt("RDEP delta entry truncated"))?;
                prev = if i == 0 {
                    d
                } else {
                    prev.checked_add(1)
                        .and_then(|v| v.checked_add(d))
                        .ok_or_else(|| corrupt("RDEP delta overflow"))?
                };
                if prev > u64::from(u32::MAX) {
                    return Err(corrupt("RDEP delta slice_id exceeds u32"));
                }
                cb(prev as u32);
            }
            if pos != slice.len() {
                return Err(corrupt("RDEP delta posting has trailing bytes"));
            }
            Ok(())
        }
        SIFT_RDEP_ENC_RUNS => {
            let nruns = varint_get(slice, &mut pos)
                .filter(|&c| c > 0)
                .ok_or_else(|| corrupt("RDEP runs count malformed"))?;
            let mut prev = 0u64;
            for r in 0..nruns {
                let gap =
                    varint_get(slice, &mut pos).ok_or_else(|| corrupt("RDEP run gap truncated"))?;
                let rlen_m1 =
                    varint_get(slice, &mut pos).ok_or_else(|| corrupt("RDEP run len truncated"))?;
                let start = if r == 0 {
                    gap
                } else {
                    prev.checked_add(1)
                        .and_then(|v| v.checked_add(gap))
                        .ok_or_else(|| corrupt("RDEP run start overflow"))?
                };
                let rlen = rlen_m1
                    .checked_add(1)
                    .ok_or_else(|| corrupt("RDEP run length overflow"))?;
                if start > u64::from(u32::MAX) || rlen > u64::from(u32::MAX) - start + 1 {
                    return Err(corrupt("RDEP run exceeds u32"));
                }
                for q in 0..rlen {
                    cb((start + q) as u32);
                }
                prev = start + rlen;
            }
            if pos != slice.len() {
                return Err(corrupt("RDEP runs posting has trailing bytes"));
            }
            Ok(())
        }
        SIFT_RDEP_ENC_BITMAP => {
            let base =
                varint_get(slice, &mut pos).ok_or_else(|| corrupt("RDEP bitmap base truncated"))?;
            let nbits = varint_get(slice, &mut pos)
                .filter(|&b| b > 0)
                .ok_or_else(|| corrupt("RDEP bitmap nbits malformed"))?;
            let nbytes = nbits.div_ceil(8);
            if (slice.len() - pos) as u64 != nbytes
                || base > u64::from(u32::MAX)
                || nbits > u64::from(u32::MAX) - base + 1
            {
                return Err(corrupt("RDEP bitmap length invalid"));
            }
            let bits = &slice[pos..];
            for (bi, &byte) in bits.iter().enumerate() {
                let mut v = byte;
                while v != 0 {
                    let bit = v.trailing_zeros() as u64;
                    let idx = (bi as u64) * 8 + bit;
                    if idx < nbits {
                        cb((base + idx) as u32);
                    }
                    v &= v - 1;
                }
            }
            Ok(())
        }
        _ => Err(corrupt("RDEP unknown posting encoding")),
    }
}

/// Zero-copy validated reader for an `RDEP` v1 reverse-dependency directory.
#[derive(Clone, Debug)]
pub struct RdepDir<'a> {
    pub hdr: RdepDirHdr,
    entries: Vec<RdepEntry>,
    key_base: &'a [u8],
    post_base: &'a [u8],
}

impl<'a> RdepDir<'a> {
    /// Validates the header and offset boundaries (`sift_rdep_validate_header`).
    pub fn open(data: &'a [u8]) -> Result<Self, SiftError> {
        let hdr = RdepDirHdr::decode(data)?;
        if hdr.magic != SIFT_RDEP_MAGIC
            || hdr.version != SIFT_RDEP_VERSION
            || hdr.flags != 0
            || hdr.entries_off as usize != RdepDirHdr::WIRE_SIZE
            || (hdr.total_bytes as usize) > data.len()
            || (hdr.total_bytes as usize) < RdepDirHdr::WIRE_SIZE
        {
            return Err(corrupt("RDEP directory header has invalid fields"));
        }
        let entries_bytes = u64::from(hdr.nentries) * (RdepEntry::WIRE_SIZE as u64);
        let entries_end = u64::from(hdr.entries_off) + entries_bytes;
        if entries_end > u64::from(hdr.total_bytes)
            || u64::from(hdr.key_data_off) != entries_end
            || hdr.post_data_off < hdr.key_data_off
            || hdr.post_data_off > hdr.total_bytes
        {
            return Err(corrupt("RDEP directory offsets are invalid"));
        }
        let mut entries = Vec::with_capacity(hdr.nentries as usize);
        for i in 0..(hdr.nentries as usize) {
            let off = hdr.entries_off as usize + i * RdepEntry::WIRE_SIZE;
            entries.push(RdepEntry::decode(&data[off..off + RdepEntry::WIRE_SIZE])?);
        }
        Ok(Self {
            hdr,
            entries,
            key_base: &data[hdr.key_data_off as usize..hdr.post_data_off as usize],
            post_base: &data[hdr.post_data_off as usize..hdr.total_bytes as usize],
        })
    }

    /// Full deep validation of sorting, key bounds, and every posting (`sift_rdep_validate`).
    pub fn verify(data: &'a [u8]) -> Result<Self, SiftError> {
        let dir = Self::open(data)?;
        for i in 0..dir.entries.len() {
            let e = &dir.entries[i];
            if e.enc > SIFT_RDEP_ENC_BITMAP {
                return Err(corrupt("RDEP entry has unknown encoding"));
            }
            if e.key_len > 0
                && !range_within(
                    u64::from(e.key_off),
                    u64::from(e.key_len),
                    dir.key_base.len() as u64,
                )
            {
                return Err(corrupt("RDEP canonical key lies outside directory"));
            }
            decode_posting(e, dir.post_base, |_| {})?;
            if i > 0 {
                let prev = &dir.entries[i - 1];
                let ord = prev
                    .domain
                    .cmp(&e.domain)
                    .then_with(|| prev.binding_id.cmp(&e.binding_id))
                    .then_with(|| prev.key_hash.cmp(&e.key_hash))
                    .then_with(|| prev.key_len.cmp(&e.key_len))
                    .then_with(|| {
                        if prev.key_len > 0 {
                            let pk = &dir.key_base[prev.key_off as usize
                                ..prev.key_off as usize + usize::from(prev.key_len)];
                            let ek = &dir.key_base
                                [e.key_off as usize..e.key_off as usize + usize::from(e.key_len)];
                            pk.cmp(ek)
                        } else {
                            Ordering::Equal
                        }
                    });
                if ord != Ordering::Less {
                    return Err(corrupt("RDEP directory is not strictly sorted"));
                }
            }
        }
        Ok(dir)
    }

    #[inline]
    pub fn entries(&self) -> &[RdepEntry] {
        &self.entries
    }

    /// Looks up all slice IDs for an `i64` key (`sift_rdep_lookup_i64`).
    pub fn lookup_i64(&self, domain: u8, binding_id: u64, key: i64) -> Result<Vec<u32>, SiftError> {
        self.lookup_hash(domain, binding_id, rdep_i64_key(key), None)
    }

    /// Looks up all slice IDs for `(domain, binding_id, key_hash, optional canon_key)`.
    pub fn lookup_hash(
        &self,
        domain: u8,
        binding_id: u64,
        key_hash: u64,
        canon: Option<&[u8]>,
    ) -> Result<Vec<u32>, SiftError> {
        let lo = self.entries.partition_point(|e| {
            (e.domain, e.binding_id, e.key_hash) < (domain, binding_id, key_hash)
        });
        let mut out = Vec::new();
        for e in &self.entries[lo..] {
            if (e.domain, e.binding_id, e.key_hash) != (domain, binding_id, key_hash) {
                break;
            }
            if let Some(want) = canon {
                if usize::from(e.key_len) != want.len() {
                    continue;
                }
                let kstart = e.key_off as usize;
                if &self.key_base[kstart..kstart + want.len()] != want {
                    continue;
                }
            } else if e.key_len != 0 {
                continue;
            }
            decode_posting(e, self.post_base, |sid| out.push(sid))?;
        }
        Ok(out)
    }

    /// Looks up all slice IDs matching `(domain, binding_id, key_hash)` regardless of canonical key bytes
    /// (matching `sift_rdep_lookup_hash(..., canon=NULL, 0)`).
    pub fn lookup_hash_any_key(
        &self,
        domain: u8,
        binding_id: u64,
        key_hash: u64,
    ) -> Result<Vec<u32>, SiftError> {
        let lo = self.entries.partition_point(|e| {
            (e.domain, e.binding_id, e.key_hash) < (domain, binding_id, key_hash)
        });
        let mut out = Vec::new();
        for e in &self.entries[lo..] {
            if (e.domain, e.binding_id, e.key_hash) != (domain, binding_id, key_hash) {
                break;
            }
            decode_posting(e, self.post_base, |sid| out.push(sid))?;
        }
        Ok(out)
    }

    /// Iterates every `(domain, binding_id, key_hash, slice_id)` tuple (`sift_rdep_for_each`).
    pub fn for_each(&self, mut cb: impl FnMut(u8, u64, u64, u32)) -> Result<(), SiftError> {
        for e in &self.entries {
            decode_posting(e, self.post_base, |sid| {
                cb(e.domain, e.binding_id, e.key_hash, sid);
            })?;
        }
        Ok(())
    }

    /// Iterates every distinct key entry (`sift_rdep_for_each_key`).
    pub fn for_each_key(&self, mut cb: impl FnMut(u8, u64, u64)) {
        for e in &self.entries {
            cb(e.domain, e.binding_id, e.key_hash);
        }
    }
}
