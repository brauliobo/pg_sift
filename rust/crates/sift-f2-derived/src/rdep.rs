//! Format 2.4 shared reverse dependency postings directory (`RDEP` v1)
//! matching `src/col/f2/rdep.{h,c}`.
//!
//! Maps `(domain, binding_id, canonical_dep_key) -> sorted u32 slice IDs` using
//! the smallest of 4 adaptive representations:
//! - `SIFT_RDEP_ENC_SINGLETON` (inline in `RdepEntry.post_off`, 0 extra bytes)
//! - `SIFT_RDEP_ENC_DELTA` (varint count + delta-varint slice IDs)
//! - `SIFT_RDEP_ENC_RUNS` (varint nruns + `(gap, rlen - 1)` varint pairs)
//! - `SIFT_RDEP_ENC_BITMAP` (varint base + varint nbits + packed bitset)

use core::cmp::Ordering;

use sift_host::SiftError;

pub(crate) const SIFT_RDEP_MAGIC: u32 = 0x5045_4452; // "RDEP"
pub(crate) const SIFT_RDEP_VERSION: u16 = 1;

pub const SIFT_RDEP_DOMAIN_CANDIDATE_ONLY: u8 = 0;
pub const SIFT_RDEP_DOMAIN_LOOKUP_ENTITY: u8 = 1;
pub const SIFT_RDEP_DOMAIN_LOOKUP_MAP: u8 = 2;

pub(crate) const SIFT_RDEP_ENC_SINGLETON: u8 = 0;
pub(crate) const SIFT_RDEP_ENC_DELTA: u8 = 1;
pub(crate) const SIFT_RDEP_ENC_RUNS: u8 = 2;
pub(crate) const SIFT_RDEP_ENC_BITMAP: u8 = 3;

#[inline]
pub(crate) const fn rdep_i64_key(v: i64) -> u64 {
    (v as u64) ^ (1u64 << 63)
}

pub use sift_abi::align::align8;

#[inline]
pub(crate) const fn varint_size(mut v: u64) -> usize {
    let mut n = 1usize;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

pub use sift_abi::varint::put_varint as varint_put;
pub use sift_f2_wire::meas_mask::get_varint_u64_checked as varint_get;

pub(crate) fn svarint_put(dst: &mut Vec<u8>, v: i64) {
    varint_put(dst, sift_abi::varint::zigzag(v));
}

pub fn svarint_get(data: &[u8], pos: &mut usize) -> Option<i64> {
    varint_get(data, pos).map(sift_abi::varint::unzigzag)
}

/// 32-byte `SiftRdepDirHdr` mirroring `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RdepDirHdr {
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
}

crate::wire_io::impl_le_codec!(RdepDirHdr, RdepDirHdr::WIRE_SIZE, {
    magic,
    version,
    flags,
    nentries,
    max_slice,
    entries_off,
    key_data_off,
    post_data_off,
    total_bytes,
});

/// 32-byte `SiftRdepEntry` mirroring `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RdepEntry {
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
}

crate::wire_io::impl_le_codec!(RdepEntry, RdepEntry::WIRE_SIZE, {
    binding_id,
    key_hash,
    key_off,
    key_len,
    domain,
    enc,
    post_off,
    post_len,
});

#[derive(Clone, Debug)]
struct RdepRec {
    domain: u8,
    binding_id: u64,
    key_hash: u64,
    key_off: u32,
    key_len: u16,
    slice_id: u32,
}

/// Builder for Format 2.4 `RDEP` reverse dependency postings directories.
#[derive(Clone, Debug, Default)]
pub(crate) struct RdepBuilder {
    recs: Vec<RdepRec>,
    keys: Vec<u8>,
    max_bytes: usize,
    overflow: bool,
}

impl RdepBuilder {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            recs: Vec::new(),
            keys: Vec::new(),
            max_bytes,
            overflow: false,
        }
    }

    pub fn add_hash(&mut self, domain: u8, binding_id: u64, key_hash: u64, slice_id: u32) {
        if self.overflow {
            return;
        }
        if self.max_bytes > 0 && (self.recs.len() + 1) * 32 + self.keys.len() > self.max_bytes {
            self.overflow = true;
            return;
        }
        self.recs.push(RdepRec {
            domain,
            binding_id,
            key_hash,
            key_off: 0,
            key_len: 0,
            slice_id,
        });
    }

    pub fn add_i64(&mut self, domain: u8, binding_id: u64, key: i64, slice_id: u32) {
        self.add_hash(domain, binding_id, rdep_i64_key(key), slice_id);
    }

    /// Serializes the adaptive `RDEP` directory into a single byte vector.
    /// Returns `None` if empty or overflowed.
    pub fn finish(&mut self, max_slice: u32) -> Result<Option<Vec<u8>>, SiftError> {
        if self.overflow || self.recs.is_empty() {
            return Ok(None);
        }
        let keys_ref = &self.keys;
        sift_host::sort::sort_by(&mut self.recs[..], &mut |x, y| {
            x.domain
                .cmp(&y.domain)
                .then_with(|| x.binding_id.cmp(&y.binding_id))
                .then_with(|| x.key_hash.cmp(&y.key_hash))
                .then_with(|| x.key_len.cmp(&y.key_len))
                .then_with(|| {
                    if x.key_len > 0 {
                        let a = &keys_ref
                            [x.key_off as usize..x.key_off as usize + usize::from(x.key_len)];
                        let b = &keys_ref
                            [y.key_off as usize..y.key_off as usize + usize::from(y.key_len)];
                        a.cmp(b)
                    } else {
                        Ordering::Equal
                    }
                })
                .then_with(|| x.slice_id.cmp(&y.slice_id))
        });

        let mut entries: Vec<RdepEntry> = Vec::new();
        let mut kbuf: Vec<u8> = Vec::new();
        let mut pbuf: Vec<u8> = Vec::new();
        let mut slices: Vec<u32> = Vec::new();

        let mut i = 0usize;
        while i < self.recs.len() {
            let first = &self.recs[i];
            let first_key = &self.keys
                [first.key_off as usize..first.key_off as usize + usize::from(first.key_len)];
            slices.clear();
            while i < self.recs.len() {
                let cur = &self.recs[i];
                if cur.domain != first.domain
                    || cur.binding_id != first.binding_id
                    || cur.key_hash != first.key_hash
                    || cur.key_len != first.key_len
                {
                    break;
                }
                if cur.key_len > 0 {
                    let cur_key = &self.keys
                        [cur.key_off as usize..cur.key_off as usize + usize::from(cur.key_len)];
                    if cur_key != first_key {
                        break;
                    }
                }
                if slices.last().copied() != Some(cur.slice_id) {
                    slices.push(cur.slice_id);
                }
                i += 1;
            }
            let mut e = RdepEntry {
                binding_id: first.binding_id,
                key_hash: first.key_hash,
                key_off: 0,
                key_len: first.key_len,
                domain: first.domain,
                enc: 0,
                post_off: 0,
                post_len: 0,
            };
            if first.key_len > 0 {
                e.key_off = kbuf.len() as u32;
                kbuf.extend_from_slice(first_key);
            }
            encode_posting(&slices, &mut e, &mut pbuf);
            entries.push(e);
        }

        let entries_off = RdepDirHdr::WIRE_SIZE;
        let key_data_off = entries_off + entries.len() * RdepEntry::WIRE_SIZE;
        let post_data_off = align8(key_data_off + kbuf.len());
        let total = align8(post_data_off + pbuf.len());
        if total > u32::MAX as usize {
            return Ok(None);
        }
        let hdr = RdepDirHdr {
            magic: SIFT_RDEP_MAGIC,
            version: SIFT_RDEP_VERSION,
            flags: 0,
            nentries: entries.len() as u32,
            max_slice,
            entries_off: entries_off as u32,
            key_data_off: key_data_off as u32,
            post_data_off: post_data_off as u32,
            total_bytes: total as u32,
        };
        let mut out = vec![0u8; total];
        hdr.encode(&mut out[..RdepDirHdr::WIRE_SIZE])?;
        for (idx, e) in entries.iter().enumerate() {
            let off = entries_off + idx * RdepEntry::WIRE_SIZE;
            e.encode(&mut out[off..off + RdepEntry::WIRE_SIZE])?;
        }
        if !kbuf.is_empty() {
            out[key_data_off..key_data_off + kbuf.len()].copy_from_slice(&kbuf);
        }
        if !pbuf.is_empty() {
            out[post_data_off..post_data_off + pbuf.len()].copy_from_slice(&pbuf);
        }
        Ok(Some(out))
    }
}

fn next_run(slices: &[u32], i: &mut usize) -> (u32, u32) {
    let start = slices[*i];
    let mut end = start + 1;
    while *i + 1 < slices.len() && slices[*i + 1] == end {
        end += 1;
        *i += 1;
    }
    *i += 1;
    (start, end)
}

fn encode_posting(slices: &[u32], e: &mut RdepEntry, post: &mut Vec<u8>) {
    if slices.len() == 1 {
        e.enc = SIFT_RDEP_ENC_SINGLETON;
        e.post_off = slices[0];
        e.post_len = 0;
        return;
    }

    let mut delta_sz = varint_size(slices.len() as u64) + varint_size(u64::from(slices[0]));
    for w in slices.windows(2) {
        delta_sz += varint_size(u64::from(w[1] - w[0] - 1));
    }

    let for_each_run = |emit: &mut dyn FnMut(u64, u64)| {
        let mut prev_end = 0u32;
        let mut first = true;
        let mut idx = 0usize;
        while idx < slices.len() {
            let (start, end) = next_run(slices, &mut idx);
            let gap = if first {
                u64::from(start)
            } else {
                u64::from(start - prev_end - 1)
            };
            emit(gap, u64::from(end - start - 1));
            prev_end = end;
            first = false;
        }
    };

    let mut nruns = 0u64;
    let mut rbody = 0usize;
    for_each_run(&mut |gap, len| {
        rbody += varint_size(gap) + varint_size(len);
        nruns += 1;
    });
    let runs_sz = varint_size(nruns) + rbody;

    let base = slices[0];
    let nbits = (slices[slices.len() - 1] - base) + 1;
    let nbytes = (nbits as usize).div_ceil(8);
    let bm_sz = varint_size(u64::from(base)) + varint_size(u64::from(nbits)) + nbytes;

    e.post_off = post.len() as u32;
    let start_len = post.len();
    if bm_sz <= delta_sz && bm_sz <= runs_sz && nbits <= (1u32 << 24) {
        e.enc = SIFT_RDEP_ENC_BITMAP;
        varint_put(post, u64::from(base));
        varint_put(post, u64::from(nbits));
        let bm_off = post.len();
        post.resize(bm_off + nbytes, 0);
        for &s in slices {
            let bit = (s - base) as usize;
            post[bm_off + (bit >> 3)] |= 1u8 << (bit & 7);
        }
    } else if runs_sz <= delta_sz {
        e.enc = SIFT_RDEP_ENC_RUNS;
        varint_put(post, nruns);
        for_each_run(&mut |gap, len| {
            varint_put(post, gap);
            varint_put(post, len);
        });
    } else {
        e.enc = SIFT_RDEP_ENC_DELTA;
        varint_put(post, slices.len() as u64);
        varint_put(post, u64::from(slices[0]));
        for w in slices.windows(2) {
            varint_put(post, u64::from(w[1] - w[0] - 1));
        }
    }
    e.post_len = (post.len() - start_len) as u32;
}
