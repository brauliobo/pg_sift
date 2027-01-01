//! Safe Rust state machine for `SEC_LOOKUP_DEPS` (`src/col/f2/lookup/deps_write.c`).
//!
//! Owns the part-level string pool, pooled/legacy ref transcoding, packed-FK
//! unpacking, v1/v2 slot copying, and header/directory/pool wire assembly.

use std::collections::HashMap;

use crate::le;
use crate::lookup::codecs::SIFT_LDEP_CODEC_FIXED64;
use crate::lookup::codecs::SIFT_LDEP_SLOT_BYPASS;
use crate::lookup::codecs::encode_pooled_deps_ref;
use crate::lookup::codecs::serialize_deps_string_pool;
use crate::lookup::list_deps::SummarizedGranule;
use crate::rup8_u64;
use sift_f2_wire::lookup_deps::{DepRef, DepRefs, LookupDepsHdr, LookupDepsSlot};
use sift_host::SiftError;

pub(crate) const SIFT_LOOKUP_DEPS_MAGIC: u32 = 0x5045_444C;
pub(crate) const SIFT_LOOKUP_DEPS_VERSION: u16 = 1;
pub(crate) const SIFT_LOOKUP_DEPS_VERSION_V2: u16 = 2;

pub(crate) const SIFT_LDEP_HDR_BYPASS_ONLY: u16 = 1;
pub(crate) const SIFT_LDEP_HDR_HAS_REFS: u16 = 2;
pub(crate) const SIFT_LDEP_HDR_HAS_RDEP: u16 = 4;
pub(crate) const SIFT_LDEP_HDR_REFS_POOLED: u16 = 8;

pub(crate) const SIFT_LDEP_CODEC_NONE: u16 = 0;

pub(crate) const SIFT_LDEP_SLOT_FK_COMPLETE: u32 = 2;
pub(crate) const SIFT_LDEP_SLOT_MAP_COMPLETE: u32 = 4;
pub(crate) const SIFT_LDEP_SLOT_HAS_REFS: u32 = 8;
pub(crate) const SIFT_LDEP_SLOT_CANDIDATE_ONLY: u32 = 16;

pub(crate) const DEPS_HDR_BYTES: usize = LookupDepsHdr::WIRE_SIZE;
pub(crate) const DEPS_SLOT_BYTES: usize = LookupDepsSlot::WIRE_SIZE;
pub(crate) const DERIVED_DICT_BYTES: u64 = 32 << 20;

/// Safe Rust mirror of `SiftDerivedGranDeps` (40 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranDepsSummary {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub n_fks: u32,
    pub n_maps: u32,
}

/// Unpacks `bit_pos..bit_pos+bw` from `src` (`ldep_unpack_bits` in `deps.h`).
pub(crate) fn unpack_bits(src: &[u8], bit_pos: u64, bw: u8) -> u64 {
    let mut byte_idx = (bit_pos >> 3) as usize;
    let mut bit_off = (bit_pos & 7) as u32;
    let mut rem = u32::from(bw);
    let mut shift = 0u32;
    let mut out = 0u64;
    while rem > 0 && byte_idx < src.len() {
        let take = rem.min(8 - bit_off);
        let mask = ((1u32 << take) - 1) as u8;
        let chunk = u64::from((src[byte_idx] >> bit_off) & mask);
        out |= chunk << shift;
        byte_idx += 1;
        shift += take;
        rem -= take;
        bit_off = 0;
    }
    out
}

/// Decodes `nfks` packed FK values starting from `fk_src` (`[bw, packed_bits...]`).
pub fn unpack_packed_fks(fk_src: &[u8], fk_min: i64, nfks: u32) -> Vec<i64> {
    if nfks == 0 || fk_src.is_empty() {
        return Vec::new();
    }
    let bw = fk_src[0];
    let bits = &fk_src[1..];
    let mut out = Vec::with_capacity(nfks as usize);
    for i in 0..nfks {
        let off = if bw == 0 { 0 } else { unpack_bits(bits, u64::from(i) * u64::from(bw), bw) };
        out.push((fk_min as u64).wrapping_add(off) as i64);
    }
    out
}

const POOLED_REF_VARINTS: u64 = 5;

/// Output of copying one v2/v1 slot into the writer (`sift_deps_writer_copy_slot`).
#[derive(Clone, Debug, Default)]
pub struct SlotAppendData {
    pub spool_bytes: Vec<u8>,
    pub rdep_fks: Vec<i64>,
    pub rdep_maps: Vec<u64>,
}

/// Output of finalizing the `SEC_LOOKUP_DEPS` section (`sift_deps_writer_finish`).
#[derive(Clone, Debug, Default)]
pub struct DepsFinishPlan {
    pub pool_wire: Vec<u8>,
    pub rdep_pad: usize,
    pub total_len: u64,
    pub any_refs: bool,
    pub has_rdep: bool,
}

/// Pure-Rust `SEC_LOOKUP_DEPS` writer state machine (`SiftLookupDepsWriter`).
#[derive(Clone, Debug)]
pub struct DepsWriterEngine {
    pub ngranules: u32,
    pub n_out: u16,
    pub pooled: bool,
    pub spec: u64,
    pub max_bytes: u64,
    pub dir_end: u64,
    pub slots: Vec<LookupDepsSlot>,
    pool_map: HashMap<Vec<u8>, u32>,
    pool_order: Vec<Vec<u8>>,
    pub pool_bytes: u64,
    pub any_dep: bool,
    pub any_refs: bool,
    pub has_rdep: bool,
    varint_puts: u64,
    pub hdr_bytes: [u8; DEPS_HDR_BYTES],
    pub slots_bytes: Vec<u8>,
}

/// Appends the `len` bytes of `src` at `at` to the spool and returns them, when the section holds them.
fn copy_words<'a>(spool: &mut Vec<u8>, src: &'a [u8], at: usize, len: u64) -> Option<&'a [u8]> {
    let words = src.get(at..at + len as usize)?;
    spool.extend_from_slice(words);
    Some(words)
}

impl DepsWriterEngine {
    pub fn new(ng: u32, n_out: u16, pooled: bool, spec: u64, max_alloc_size: u64) -> Self {
        let dir_end = (DEPS_HDR_BYTES as u64) + u64::from(ng) * (DEPS_SLOT_BYTES as u64);
        let max_bytes = max_alloc_size.saturating_sub(dir_end);
        Self {
            ngranules: ng,
            n_out,
            pooled,
            spec,
            max_bytes,
            dir_end,
            slots: vec![LookupDepsSlot::default(); (ng as usize).max(1)],
            pool_map: HashMap::new(),
            pool_order: Vec::new(),
            pool_bytes: 0,
            any_dep: false,
            any_refs: false,
            has_rdep: false,
            varint_puts: 0,
            hdr_bytes: [0u8; DEPS_HDR_BYTES],
            slots_bytes: Vec::new(),
        }
    }

    /// Varints encoded since the last call (`varint_put.visits`).
    pub fn take_varint_puts(&mut self) -> u64 {
        std::mem::take(&mut self.varint_puts)
    }

    pub(crate) fn pool_disk_bytes(&self) -> u64 {
        if !self.pooled {
            return 0;
        }
        self.pool_bytes + 8 + 16 + 4
    }

    pub fn used_bytes(&self, spool_len: u64) -> u64 {
        spool_len.saturating_add(self.pool_disk_bytes())
    }

    pub fn mark_candidate(&mut self, g: u32) {
        if g >= self.ngranules {
            return;
        }
        self.any_dep = true;
        self.slots[g as usize] = LookupDepsSlot { flags: SIFT_LDEP_SLOT_CANDIDATE_ONLY, ..LookupDepsSlot::default() };
    }

    pub fn mark_bypass(&mut self, g: u32) {
        if g >= self.ngranules {
            return;
        }
        self.slots[g as usize] = LookupDepsSlot { flags: SIFT_LDEP_SLOT_BYPASS, ..LookupDepsSlot::default() };
    }

    fn intern_str(&mut self, s: Option<&[u8]>) -> Option<u32> {
        let Some(bytes) = s else {
            return Some(0);
        };
        if let Some(&id) = self.pool_map.get(bytes) {
            return Some(id + 1);
        }
        let add = (bytes.len() as u64) + 4;
        if self.pool_bytes.saturating_add(add) > DERIVED_DICT_BYTES {
            return None;
        }
        let id = u32::try_from(self.pool_order.len()).ok()?;
        if id >= u32::MAX - 1 {
            return None;
        }
        let owned = bytes.to_vec();
        self.pool_map.insert(owned.clone(), id);
        self.pool_order.push(owned);
        self.pool_bytes += add;
        Some(id + 1)
    }

    fn transcode_refs(&mut self, refs: DepRefs<'_>) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut prev_fk = 0i64;
        for read in refs {
            let DepRef { fk, keys: [k0, k1], outs } = read.ok()?;
            let used = |i: usize| outs[i].filter(|_| usize::from(self.n_out) > i);
            let strings = [k0, k1, used(0), used(1)];
            if self.pooled {
                let mut codes = [0; 4];
                for (code, string) in codes.iter_mut().zip(strings) {
                    *code = self.intern_str(string)?;
                }
                encode_pooled_deps_ref(&mut out, fk.wrapping_sub(prev_fk), codes);
                prev_fk = fk;
                self.varint_puts += POOLED_REF_VARINTS;
            } else {
                out.extend_from_slice(&fk.to_le_bytes());
                for string in strings {
                    out.extend_from_slice(&string.map_or(u32::MAX, |s| s.len() as u32).to_le_bytes());
                }
                strings.iter().flatten().for_each(|s| out.extend_from_slice(s));
            }
        }
        Some(out)
    }

    fn prepare_refs_bytes(&mut self, fixed_sz: u64, spool_len: u64, refs: DepRefs<'_>) -> Option<Vec<u8>> {
        let enc = if !refs.bytes().is_empty() && (self.pooled || refs.is_pooled()) {
            self.transcode_refs(refs)?
        } else {
            refs.bytes().to_vec()
        };
        let total = fixed_sz.checked_add(enc.len() as u64)?;
        let used = spool_len.saturating_add(self.pool_disk_bytes());
        if total > self.max_bytes || used > self.max_bytes - total {
            return None;
        }
        Some(enc)
    }

    /// Adds one granule's deps + refs and returns bytes to write to spool (empty = candidate-only).
    pub fn add_granule(
        &mut self,
        g: u32,
        spool_len: u64,
        gd: GranDepsSummary,
        fks: &[i64],
        maps: &[i64],
        refs: DepRefs<'_>,
    ) -> Vec<u8> {
        if g >= self.ngranules {
            return Vec::new();
        }
        self.any_dep = true;
        let fks_sz = u64::from(gd.n_fks) * 8;
        let maps_sz = u64::from(gd.n_maps) * 8;
        let Some(enc_refs) = self.prepare_refs_bytes(fks_sz + maps_sz, spool_len, refs) else {
            self.mark_candidate(g);
            return Vec::new();
        };

        let mut off = spool_len;
        let mut out = Vec::with_capacity((fks_sz + maps_sz) as usize + enc_refs.len());
        let mut s = LookupDepsSlot {
            fk_min: gd.fk_min,
            fk_max: gd.fk_max,
            fk_bloom: gd.fk_bloom,
            map_bloom: gd.map_bloom,
            nfks: gd.n_fks,
            nmaps: gd.n_maps,
            fk_codec: if gd.n_fks > 0 { SIFT_LDEP_CODEC_FIXED64 } else { SIFT_LDEP_CODEC_NONE },
            map_codec: if gd.n_maps > 0 { SIFT_LDEP_CODEC_FIXED64 } else { SIFT_LDEP_CODEC_NONE },
            flags: SIFT_LDEP_SLOT_FK_COMPLETE
                | SIFT_LDEP_SLOT_MAP_COMPLETE
                | if !enc_refs.is_empty() { SIFT_LDEP_SLOT_HAS_REFS } else { 0 },
            ..LookupDepsSlot::default()
        };
        if fks_sz > 0 {
            s.fk_off = off as u32;
            for &v in fks.iter().take(gd.n_fks as usize) {
                out.extend_from_slice(&v.to_le_bytes());
            }
            off += fks_sz;
        }
        if maps_sz > 0 {
            s.map_off = off as u32;
            for &v in maps.iter().take(gd.n_maps as usize) {
                out.extend_from_slice(&v.to_le_bytes());
            }
            off += maps_sz;
        }
        if !enc_refs.is_empty() {
            s.refs_off = off as u32;
            s.refs_len = enc_refs.len() as u32;
            out.extend_from_slice(&enc_refs);
            self.any_refs = true;
        }
        self.slots[g as usize] = s;
        out
    }

    /// Fast-path copy of a v2 slot (`!recompute_routes`), unpacking packed FKs if needed.
    pub fn copy_v2_slot(
        &mut self,
        dst_g: u32,
        spool_len: u64,
        src_slot: LookupDepsSlot,
        src_data: &[u8],
        refs: DepRefs<'_>,
        want_rdep: bool,
    ) -> SlotAppendData {
        if dst_g >= self.ngranules {
            return SlotAppendData::default();
        }
        self.any_dep = true;
        if (src_slot.flags & SIFT_LDEP_SLOT_CANDIDATE_ONLY) != 0 {
            self.mark_candidate(dst_g);
            return SlotAppendData::default();
        }
        let fks_sz = u64::from(src_slot.nfks) * 8;
        let maps_sz = if src_slot.map_codec == SIFT_LDEP_CODEC_FIXED64 { u64::from(src_slot.nmaps) * 8 } else { 0 };
        let Some(enc_refs) = self.prepare_refs_bytes(fks_sz + maps_sz, spool_len, refs) else {
            self.mark_candidate(dst_g);
            return SlotAppendData::default();
        };

        let mut dst = src_slot;
        dst.fk_off = 0;
        dst.map_off = 0;
        dst.refs_off = 0;
        dst.refs_len = 0;
        let mut off = spool_len;
        let mut res = SlotAppendData {
            spool_bytes: Vec::with_capacity((fks_sz + maps_sz) as usize + enc_refs.len()),
            rdep_fks: Vec::new(),
            rdep_maps: Vec::new(),
        };

        if fks_sz > 0 {
            dst.fk_off = off as u32;
            let a = src_slot.fk_off as usize;
            if src_slot.fk_codec == SIFT_LDEP_CODEC_FIXED64 {
                let Some(fk_bytes) = copy_words(&mut res.spool_bytes, src_data, a, fks_sz) else {
                    self.mark_candidate(dst_g);
                    return SlotAppendData::default();
                };
                if want_rdep {
                    res.rdep_fks = (0..src_slot.nfks as usize).map(|i| le::i64_at(fk_bytes, i * 8)).collect();
                }
            } else {
                dst.fk_codec = SIFT_LDEP_CODEC_FIXED64;
                if a >= src_data.len() {
                    self.mark_candidate(dst_g);
                    return SlotAppendData::default();
                }
                let unpacked = unpack_packed_fks(&src_data[a..], src_slot.fk_min, src_slot.nfks);
                for &fk in &unpacked {
                    res.spool_bytes.extend_from_slice(&fk.to_le_bytes());
                }
                if want_rdep {
                    res.rdep_fks = unpacked;
                }
            }
            off += fks_sz;
        }
        if maps_sz > 0 {
            dst.map_off = off as u32;
            let a = src_slot.map_off as usize;
            let Some(mp_bytes) = copy_words(&mut res.spool_bytes, src_data, a, maps_sz) else {
                self.mark_candidate(dst_g);
                return SlotAppendData::default();
            };
            if want_rdep {
                res.rdep_maps = (0..src_slot.nmaps as usize).map(|i| le::u64_at(mp_bytes, i * 8)).collect();
            }
            off += maps_sz;
        }
        if !enc_refs.is_empty() {
            dst.refs_off = off as u32;
            dst.refs_len = enc_refs.len() as u32;
            res.spool_bytes.extend_from_slice(&enc_refs);
            self.any_refs = true;
        } else {
            dst.flags &= !SIFT_LDEP_SLOT_HAS_REFS;
        }
        self.slots[dst_g as usize] = dst;
        res
    }

    /// Copies what an old format 2 list says about a granule, without looking up its routes again.
    pub fn copy_v1_slot(
        &mut self,
        dst_g: u32,
        spool_len: u64,
        src: &SummarizedGranule<'_>,
        refs: DepRefs<'_>,
        want_rdep: bool,
    ) -> SlotAppendData {
        let (fks, maps): (Vec<_>, Vec<_>) = (src.fks().collect(), src.maps().collect());
        let spool_bytes = self.add_granule(dst_g, spool_len, src.head, &fks, &maps, refs);
        if want_rdep {
            SlotAppendData { spool_bytes, rdep_fks: fks, rdep_maps: maps.into_iter().map(|m| m as u64).collect() }
        } else {
            SlotAppendData { spool_bytes, ..SlotAppendData::default() }
        }
    }

    /// Returns candidate-only granule indices in `0..ng` (to record in `RdepBuilder`).
    pub fn candidate_granules(&self, ng: u32) -> Vec<u32> {
        let out: Vec<_> = (0..ng.min(self.slots.len() as u32))
            .filter_map(|g| ((self.slots[g as usize].flags & SIFT_LDEP_SLOT_CANDIDATE_ONLY) != 0).then(|| g))
            .collect();
        out
    }

    /// Serializes string pool (if pooled & any_refs) and clears pool state.
    pub fn take_pool_wire(&mut self, ng: u32, spool_len: u64) -> Vec<u8> {
        let dir_end = (DEPS_HDR_BYTES as u64) + u64::from(ng) * (DEPS_SLOT_BYTES as u64);
        if !self.pooled || !self.any_refs {
            return Vec::new();
        }
        let cur = dir_end + spool_len;
        let slices: Vec<&[u8]> = self.pool_order.iter().map(Vec::as_slice).collect();
        let wire = serialize_deps_string_pool(&slices, cur);
        self.pool_map.clear();
        self.pool_order.clear();
        self.pool_bytes = 0;
        wire
    }

    /// Finalizes header + slot directory offsets and returns total length and rdep padding.
    pub fn finalize(&mut self, ng: u32, data_bytes: u64, rdep_len: u64) -> Result<DepsFinishPlan, SiftError> {
        let dir_end = (DEPS_HDR_BYTES as u64) + u64::from(ng) * (DEPS_SLOT_BYTES as u64);
        self.ngranules = ng;
        self.dir_end = dir_end;
        self.has_rdep = rdep_len > 0;

        let version = if self.pooled { SIFT_LOOKUP_DEPS_VERSION_V2 } else { SIFT_LOOKUP_DEPS_VERSION };
        let flags = (if !self.any_dep { SIFT_LDEP_HDR_BYPASS_ONLY } else { 0 })
            | (if self.any_refs { SIFT_LDEP_HDR_HAS_REFS } else { 0 })
            | (if self.pooled && self.any_refs { SIFT_LDEP_HDR_REFS_POOLED } else { 0 })
            | (if rdep_len > 0 { SIFT_LDEP_HDR_HAS_RDEP } else { 0 });

        let header = LookupDepsHdr {
            magic: SIFT_LOOKUP_DEPS_MAGIC,
            version,
            flags,
            ngranules: ng,
            directory_off: DEPS_HDR_BYTES as u32,
            spec: self.spec,
            data_bytes,
        };
        header.encode(&mut self.hdr_bytes)?;

        let dir_end_u32 = dir_end as u32;
        self.slots_bytes.resize((ng as usize) * DEPS_SLOT_BYTES, 0);
        for g in 0..(ng as usize) {
            let s = &mut self.slots[g];
            if s.flags == 0 {
                s.flags = SIFT_LDEP_SLOT_BYPASS;
            } else {
                if s.fk_codec == SIFT_LDEP_CODEC_FIXED64 && s.nfks > 0 {
                    s.fk_off = s.fk_off.wrapping_add(dir_end_u32);
                }
                if s.map_codec == SIFT_LDEP_CODEC_FIXED64 && s.nmaps > 0 {
                    s.map_off = s.map_off.wrapping_add(dir_end_u32);
                }
                if s.refs_len > 0 {
                    s.refs_off = s.refs_off.wrapping_add(dir_end_u32);
                }
            }
            s.encode(&mut self.slots_bytes[g * DEPS_SLOT_BYTES..(g + 1) * DEPS_SLOT_BYTES])?;
        }

        let (rdep_pad, total_len) = if rdep_len > 0 {
            let aligned = rup8_u64(dir_end + data_bytes);
            ((aligned - (dir_end + data_bytes)) as usize, aligned + rdep_len)
        } else {
            (0, dir_end + data_bytes)
        };

        let (any_refs, has_rdep) = (self.any_refs, self.has_rdep);
        Ok(DepsFinishPlan { pool_wire: Vec::new(), rdep_pad, total_len, any_refs, has_rdep })
    }

    /// Reads header and/or slot directory bytes into `dst` starting at section offset `off`,
    /// returning `(bytes_written, remaining_spool_offset, remaining_spool_len)`.
    pub fn fill_prefix(&self, off: u64, dst: &mut [u8]) -> (usize, u64, usize) {
        let mut pos = off;
        let mut written = 0usize;
        let total = dst.len();
        if written < total && pos < DEPS_HDR_BYTES as u64 {
            let take = (total - written).min(DEPS_HDR_BYTES - pos as usize);
            dst[written..written + take].copy_from_slice(&self.hdr_bytes[pos as usize..pos as usize + take]);
            written += take;
            pos += take as u64;
        }
        if written < total && pos < self.dir_end {
            let soff = (pos - DEPS_HDR_BYTES as u64) as usize;
            let take = (total - written).min((self.dir_end - pos) as usize);
            dst[written..written + take].copy_from_slice(&self.slots_bytes[soff..soff + take]);
            written += take;
            pos += take as u64;
        }
        let rem = total - written;
        let sp_off = pos.saturating_sub(self.dir_end);
        (written, sp_off, rem)
    }
}
