//! Validated `LDEP` ver 1/2 reader, pooled-ref decoder, granule pruning, and
//! embedded `RDEP` dirty-granule propagation (`deps.c`, `deps_refs.c`, `read_rdep.c`).

use sift_host::SiftError;

use crate::rdep::{
    RdepReader, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
    SIFT_RDEP_DOMAIN_LOOKUP_MAP, align8, svarint_get, varint_get,
};
use crate::record::{i64_at, u32_at, u64_at};

use super::{
    DepsRefRec, LookupDepsHdr, LookupDepsSlot, LookupDirtyView, SIFT_LDEP_CODEC_BLOOM_ONLY,
    SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF,
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_HAS_REFS,
    SIFT_LDEP_HDR_KNOWN_FLAGS, SIFT_LDEP_HDR_REFS_POOLED, SIFT_LDEP_SLOT_BYPASS,
    SIFT_LDEP_SLOT_CANDIDATE_ONLY, SIFT_LDEP_SLOT_FK_COMPLETE, SIFT_LDEP_SLOT_KNOWN_FLAGS,
    SIFT_LDEP_SLOT_MAP_COMPLETE, SIFT_LOOKUP_DEPS_MAGIC, SIFT_LOOKUP_DEPS_VERSION,
    SIFT_LOOKUP_DEPS_VERSION_V2, decode_packed_fk, ldep_packed_bytes, lookup_bloom_mask,
    lookup_spec_valid,
};

/// Validated reader over a `SEC_LOOKUP_DEPS` (`LDEP` ver 1/2) section.
#[derive(Copy, Clone, Debug)]
pub struct LookupDepsReader<'a> {
    data: &'a [u8],
    hdr: LookupDepsHdr,
    dir_end: usize,
    payload_end: usize,
    pool_nstrings: u32,
    pool_offs_start: usize,
    pool_bytes_start: usize,
    rdep_off: Option<usize>,
}

impl<'a> LookupDepsReader<'a> {
    pub fn open(data: &'a [u8], expected_spec: Option<u64>) -> Result<Self, SiftError> {
        let hdr = LookupDepsHdr::decode(data)?;
        if hdr.magic != SIFT_LOOKUP_DEPS_MAGIC
            || (hdr.version != SIFT_LOOKUP_DEPS_VERSION
                && hdr.version != SIFT_LOOKUP_DEPS_VERSION_V2)
            || (hdr.flags & !SIFT_LDEP_HDR_KNOWN_FLAGS) != 0
            || hdr.directory_off as usize != LookupDepsHdr::WIRE_SIZE
            || !lookup_spec_valid(hdr.spec)
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid LDEP section header".to_owned(),
                detail: format!("magic=0x{:08x} ver={}", hdr.magic, hdr.version),
            });
        }
        if let Some(exp) = expected_spec
            && hdr.spec != exp
        {
            return Err(SiftError::CorruptIndex {
                msg: "LDEP spec mismatch".to_owned(),
                detail: format!("found=0x{:016x} expected=0x{exp:016x}", hdr.spec),
            });
        }
        let dir_end = LookupDepsHdr::WIRE_SIZE
            .checked_add(
                (hdr.ngranules as usize)
                    .checked_mul(LookupDepsSlot::WIRE_SIZE)
                    .ok_or_else(|| SiftError::CorruptIndex {
                        msg: "LDEP directory overflow".to_owned(),
                        detail: String::new(),
                    })?,
            )
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "LDEP directory overflow".to_owned(),
                detail: String::new(),
            })?;
        let has_rdep = (hdr.flags & SIFT_LDEP_HDR_HAS_RDEP) != 0;
        if dir_end > data.len()
            || (has_rdep && hdr.data_bytes > (data.len() - dir_end) as u64)
            || (!has_rdep && hdr.data_bytes != (data.len() - dir_end) as u64)
        {
            return Err(SiftError::CorruptIndex {
                msg: "LDEP data_bytes out of bounds".to_owned(),
                detail: String::new(),
            });
        }
        let mut payload_end = dir_end + hdr.data_bytes as usize;
        let mut pool_nstrings = 0u32;
        let mut pool_offs_start = 0usize;
        let mut pool_bytes_start = 0usize;
        if (hdr.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 {
            if hdr.version < SIFT_LOOKUP_DEPS_VERSION_V2
                || (hdr.flags & SIFT_LDEP_HDR_HAS_REFS) == 0
                || hdr.data_bytes < 16
            {
                return Err(SiftError::CorruptIndex {
                    msg: "invalid pooled LDEP header".to_owned(),
                    detail: String::new(),
                });
            }
            let tr_off = payload_end - 16;
            let pool_off = u64_at(data, tr_off) as usize;
            let pool_len = u64_at(data, tr_off + 8) as usize;
            if pool_off < dir_end
                || (pool_off & 3) != 0
                || pool_len < 8
                || pool_off + pool_len != tr_off
            {
                return Err(SiftError::CorruptIndex {
                    msg: "invalid LDEP string pool bounds".to_owned(),
                    detail: String::new(),
                });
            }
            pool_nstrings = u32_at(data, pool_off);
            let hdr_bytes = 4 + (pool_nstrings as usize + 1) * 4;
            if hdr_bytes > pool_len {
                return Err(SiftError::CorruptIndex {
                    msg: "LDEP string pool offset table truncated".to_owned(),
                    detail: String::new(),
                });
            }
            pool_offs_start = pool_off + 4;
            pool_bytes_start = pool_off + hdr_bytes;
            let str_bytes = pool_len - hdr_bytes;
            if u32_at(data, pool_offs_start) != 0
                || u32_at(data, pool_offs_start + (pool_nstrings as usize) * 4) as usize
                    != str_bytes
            {
                return Err(SiftError::CorruptIndex {
                    msg: "LDEP string pool offsets inconsistent".to_owned(),
                    detail: String::new(),
                });
            }
            for i in 0..pool_nstrings as usize {
                let a = u32_at(data, pool_offs_start + i * 4);
                let b = u32_at(data, pool_offs_start + (i + 1) * 4);
                if a > b {
                    return Err(SiftError::CorruptIndex {
                        msg: "LDEP string pool offsets not monotonic".to_owned(),
                        detail: String::new(),
                    });
                }
            }
            payload_end = pool_off;
        }

        let rdep_off = if has_rdep {
            let off = align8(dir_end + hdr.data_bytes as usize);
            if off >= data.len() {
                return Err(SiftError::CorruptIndex {
                    msg: "LDEP embedded RDEP missing".to_owned(),
                    detail: String::new(),
                });
            }
            let _ = RdepReader::open(&data[off..], true)?;
            Some(off)
        } else {
            None
        };

        let reader = Self {
            data,
            hdr,
            dir_end,
            payload_end,
            pool_nstrings,
            pool_offs_start,
            pool_bytes_start,
            rdep_off,
        };
        for g in 0..hdr.ngranules {
            reader.validate_slot(g)?;
        }
        Ok(reader)
    }

    #[inline]
    pub const fn header(&self) -> LookupDepsHdr {
        self.hdr
    }

    pub fn slot(&self, g: u32) -> Result<LookupDepsSlot, SiftError> {
        if g >= self.hdr.ngranules {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP granule {g} out of range"),
                detail: String::new(),
            });
        }
        let off = LookupDepsHdr::WIRE_SIZE + (g as usize) * LookupDepsSlot::WIRE_SIZE;
        LookupDepsSlot::decode(&self.data[off..off + LookupDepsSlot::WIRE_SIZE])
    }

    pub fn rdep(&self) -> Result<Option<RdepReader<'a>>, SiftError> {
        match self.rdep_off {
            Some(off) => Ok(Some(RdepReader::open(&self.data[off..], false)?)),
            None => Ok(None),
        }
    }

    fn validate_slot(&self, g: u32) -> Result<(), SiftError> {
        let s = self.slot(g)?;
        if (s.flags & !SIFT_LDEP_SLOT_KNOWN_FLAGS) != 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} has unknown flags"),
                detail: String::new(),
            });
        }
        if (s.flags & SIFT_LDEP_SLOT_BYPASS) != 0 {
            if s.flags != SIFT_LDEP_SLOT_BYPASS
                || s.fk_codec != SIFT_LDEP_CODEC_NONE
                || s.map_codec != SIFT_LDEP_CODEC_NONE
                || s.nfks != 0
                || s.nmaps != 0
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!("LDEP bypass slot {g} carries non-bypass fields"),
                    detail: String::new(),
                });
            }
            return Ok(());
        }
        if s.nfks > 0 && s.fk_min > s.fk_max {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} has inverted fk bounds"),
                detail: String::new(),
            });
        }
        let range_ok = |off: u32, len: usize| -> bool {
            len == 0 || ((off as usize) >= self.dir_end && (off as usize) + len <= self.payload_end)
        };
        match s.fk_codec {
            SIFT_LDEP_CODEC_NONE | SIFT_LDEP_CODEC_BLOOM_ONLY => {}
            SIFT_LDEP_CODEC_FIXED64 => {
                if s.nfks == 0 || !range_ok(s.fk_off, s.nfks as usize * 8) {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("LDEP slot {g} fixed64 fk list out of bounds"),
                        detail: String::new(),
                    });
                }
            }
            SIFT_LDEP_CODEC_PACKED_OFF => {
                if self.hdr.version < SIFT_LOOKUP_DEPS_VERSION_V2
                    || s.nfks == 0
                    || (s.fk_off as usize) < self.dir_end
                    || (s.fk_off as usize) >= self.payload_end
                {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("LDEP slot {g} packed fk list invalid"),
                        detail: String::new(),
                    });
                }
                let bw = self.data[s.fk_off as usize];
                if bw > 63
                    || (bw == 0 && s.fk_min != s.fk_max)
                    || !range_ok(s.fk_off, ldep_packed_bytes(s.nfks, bw))
                {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("LDEP slot {g} packed fk bit-width invalid"),
                        detail: String::new(),
                    });
                }
            }
            _ => {
                return Err(SiftError::CorruptIndex {
                    msg: format!("LDEP slot {g} invalid fk_codec"),
                    detail: String::new(),
                });
            }
        }
        if s.map_codec == SIFT_LDEP_CODEC_FIXED64
            && (s.nmaps == 0 || !range_ok(s.map_off, s.nmaps as usize * 8))
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} map list out of bounds"),
                detail: String::new(),
            });
        }
        if !range_ok(s.refs_off, s.refs_len as usize) {
            return Err(SiftError::CorruptIndex {
                msg: format!("LDEP slot {g} refs span out of bounds"),
                detail: String::new(),
            });
        }
        Ok(())
    }

    pub fn decode_granule_fks(&self, g: u32) -> Result<Vec<i64>, SiftError> {
        let s = self.slot(g)?;
        let n = s.nfks as usize;
        match s.fk_codec {
            SIFT_LDEP_CODEC_FIXED64 => {
                let mut out = Vec::with_capacity(n);
                let base = s.fk_off as usize;
                for i in 0..n {
                    out.push(i64_at(self.data, base + i * 8));
                }
                Ok(out)
            }
            SIFT_LDEP_CODEC_PACKED_OFF => {
                let mut out = Vec::with_capacity(n);
                let packed = &self.data[s.fk_off as usize..];
                for i in 0..n {
                    out.push(decode_packed_fk(packed, s.fk_min, i));
                }
                Ok(out)
            }
            _ => Ok(Vec::new()),
        }
    }

    pub fn decode_granule_maps(&self, g: u32) -> Result<Vec<i64>, SiftError> {
        let s = self.slot(g)?;
        if s.map_codec != SIFT_LDEP_CODEC_FIXED64 {
            return Ok(Vec::new());
        }
        let n = s.nmaps as usize;
        let mut out = Vec::with_capacity(n);
        let base = s.map_off as usize;
        for i in 0..n {
            out.push(i64_at(self.data, base + i * 8));
        }
        Ok(out)
    }

    fn pool_lookup(&self, code: u64) -> Result<Option<Vec<u8>>, SiftError> {
        if code == 0 {
            return Ok(None);
        }
        if code > u64::from(self.pool_nstrings) {
            return Err(SiftError::CorruptIndex {
                msg: "LDEP pooled ref string id out of range".to_owned(),
                detail: String::new(),
            });
        }
        let id = (code - 1) as usize;
        let start = u32_at(self.data, self.pool_offs_start + id * 4) as usize;
        let end = u32_at(self.data, self.pool_offs_start + (id + 1) * 4) as usize;
        Ok(Some(
            self.data[self.pool_bytes_start + start..self.pool_bytes_start + end].to_vec(),
        ))
    }

    pub fn decode_granule_refs(&self, g: u32, n_out: usize) -> Result<Vec<DepsRefRec>, SiftError> {
        let s = self.slot(g)?;
        if s.refs_len == 0 {
            return Ok(Vec::new());
        }
        let slice = &self.data[s.refs_off as usize..s.refs_off as usize + s.refs_len as usize];
        let pooled = (self.hdr.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
        let mut out = Vec::new();
        let mut pos = 0usize;
        if pooled {
            let mut prev_fk = 0i64;
            while pos < slice.len() {
                let delta =
                    svarint_get(slice, &mut pos).ok_or_else(|| SiftError::CorruptIndex {
                        msg: "LDEP truncated pooled ref delta".to_owned(),
                        detail: String::new(),
                    })?;
                let fk = prev_fk.wrapping_add(delta);
                prev_fk = fk;
                let mut codes = [0u64; 4];
                for c in &mut codes {
                    *c = varint_get(slice, &mut pos).ok_or_else(|| SiftError::CorruptIndex {
                        msg: "LDEP truncated pooled ref code".to_owned(),
                        detail: String::new(),
                    })?;
                }
                out.push(DepsRefRec {
                    fk,
                    keys: [self.pool_lookup(codes[0])?, self.pool_lookup(codes[1])?],
                    outs: [self.pool_lookup(codes[2])?, self.pool_lookup(codes[3])?],
                });
            }
        } else {
            while pos < slice.len() {
                if slice.len() - pos < 24 {
                    return Err(SiftError::CorruptIndex {
                        msg: "LDEP truncated verbatim ref".to_owned(),
                        detail: String::new(),
                    });
                }
                let fk = i64_at(slice, pos);
                let kl = [u32_at(slice, pos + 8), u32_at(slice, pos + 12)];
                let ol = [u32_at(slice, pos + 16), u32_at(slice, pos + 20)];
                pos += 24;
                let mut keys: [Option<Vec<u8>>; 2] = [None, None];
                let mut outs: [Option<Vec<u8>>; 2] = [None, None];
                for i in 0..2 {
                    if kl[i] != u32::MAX {
                        let len = kl[i] as usize;
                        if slice.len() - pos < len {
                            return Err(SiftError::CorruptIndex {
                                msg: "LDEP truncated ref key".to_owned(),
                                detail: String::new(),
                            });
                        }
                        keys[i] = Some(slice[pos..pos + len].to_vec());
                        pos += len;
                    }
                }
                for i in 0..n_out.min(2) {
                    if ol[i] != u32::MAX {
                        let len = ol[i] as usize;
                        if slice.len() - pos < len {
                            return Err(SiftError::CorruptIndex {
                                msg: "LDEP truncated ref out".to_owned(),
                                detail: String::new(),
                            });
                        }
                        outs[i] = Some(slice[pos..pos + len].to_vec());
                        pos += len;
                    }
                }
                out.push(DepsRefRec { fk, keys, outs });
            }
        }
        Ok(out)
    }

    /// Evaluates whether granule `g` is provably unaffected by `dirty`
    /// (`sift_lookup_deps_pruned`).
    pub fn is_granule_pruned(&self, g: u32, dirty: &LookupDirtyView) -> Result<bool, SiftError> {
        if (self.hdr.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0 {
            return Ok(true);
        }
        let s = self.slot(g)?;
        if (s.flags & SIFT_LDEP_SLOT_BYPASS) != 0 {
            return Ok(true);
        }
        if (s.flags & SIFT_LDEP_SLOT_CANDIDATE_ONLY) != 0 {
            return Ok(dirty.entity_unchanged && dirty.lookup_unchanged);
        }

        if !dirty.entity_unchanged {
            if !dirty.entity_exact || dirty.entity_unkeyed_add {
                return Ok(false);
            }
            if (s.flags & SIFT_LDEP_SLOT_FK_COMPLETE) == 0 {
                return Ok(false);
            }
            if s.nfks > 0
                && range_overlaps_sorted(&dirty.entity_ids, s.fk_min, s.fk_max)
                && bloom_may_match(s.fk_bloom, &dirty.entity_ids, dirty.entity_bloom_union)
            {
                if s.fk_codec == SIFT_LDEP_CODEC_BLOOM_ONLY {
                    return Ok(false);
                }
                let fks = self.decode_granule_fks(g)?;
                if sorted_i64_intersect(&fks, &dirty.entity_ids) {
                    return Ok(false);
                }
            }
        }

        if !dirty.lookup_unchanged {
            if !dirty.lookup_exact {
                return Ok(false);
            }
            if (s.flags & SIFT_LDEP_SLOT_MAP_COMPLETE) == 0 {
                return Ok(false);
            }
            if s.nmaps > 0 && bloom_may_match(s.map_bloom, &dirty.map_hashes, dirty.map_bloom_union)
            {
                if s.map_codec == SIFT_LDEP_CODEC_BLOOM_ONLY {
                    return Ok(false);
                }
                let maps = self.decode_granule_maps(g)?;
                if sorted_i64_intersect(&maps, &dirty.map_hashes) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Computes exact dirty-granule indices via embedded `RDEP`.
    pub fn rdep_dirty_granules(
        &self,
        dirty: &LookupDirtyView,
    ) -> Result<Option<Vec<u32>>, SiftError> {
        let Some(rdep) = self.rdep()? else {
            return Ok(None);
        };
        if !dirty.entity_unchanged && (!dirty.entity_exact || dirty.entity_unkeyed_add) {
            return Ok(None);
        }
        if !dirty.lookup_unchanged && !dirty.lookup_exact {
            return Ok(None);
        }
        let mut dirty_set = vec![false; self.hdr.ngranules as usize];
        if !dirty.entity_unchanged || !dirty.lookup_unchanged {
            let _ = rdep.lookup_hash(
                SIFT_RDEP_DOMAIN_CANDIDATE_ONLY,
                self.hdr.spec,
                0,
                None,
                |g| {
                    if (g as usize) < dirty_set.len() {
                        dirty_set[g as usize] = true;
                    }
                },
            )?;
        }
        if !dirty.entity_unchanged {
            for &fk in &dirty.entity_ids {
                let _ =
                    rdep.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, self.hdr.spec, fk, |g| {
                        if (g as usize) < dirty_set.len() {
                            dirty_set[g as usize] = true;
                        }
                    })?;
            }
        }
        if !dirty.lookup_unchanged {
            for &mh in &dirty.map_hashes {
                let _ = rdep.lookup_hash(
                    SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                    self.hdr.spec,
                    mh as u64,
                    None,
                    |g| {
                        if (g as usize) < dirty_set.len() {
                            dirty_set[g as usize] = true;
                        }
                    },
                )?;
            }
        }
        let out: Vec<u32> = dirty_set
            .into_iter()
            .enumerate()
            .filter_map(|(i, d)| d.then_some(i as u32))
            .collect();
        Ok(Some(out))
    }
}

fn range_overlaps_sorted(keys: &[i64], lo: i64, hi: i64) -> bool {
    if keys.is_empty() || lo > hi {
        return false;
    }
    if keys[keys.len() - 1] < lo || keys[0] > hi {
        return false;
    }
    let idx = keys.partition_point(|&k| k < lo);
    idx < keys.len() && keys[idx] <= hi
}

fn bloom_may_match(bloom: u64, keys: &[i64], union_mask: u64) -> bool {
    if bloom == 0 || keys.is_empty() {
        return false;
    }
    if union_mask != 0 && (bloom & union_mask) == 0 {
        return false;
    }
    if keys.len() > 32 {
        return true;
    }
    keys.iter().any(|&k| {
        let m = lookup_bloom_mask(k as u64);
        (bloom & m) == m
    })
}

fn sorted_i64_intersect(a: &[i64], b: &[i64]) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a[a.len() - 1] < b[0] || b[b.len() - 1] < a[0] {
        return false;
    }
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            return true;
        }
        if a[i] < b[j] {
            i += 1;
        } else {
            j += 1;
        }
    }
    false
}
