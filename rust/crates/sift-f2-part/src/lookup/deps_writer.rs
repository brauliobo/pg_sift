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
use crate::rdep::varint_get;
use crate::rup8_u64;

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

pub(crate) const DEPS_HDR_BYTES: usize = 32;
pub(crate) const DEPS_SLOT_BYTES: usize = 64;
pub(crate) const GRAN_DEPS_BYTES: usize = 40;
pub(crate) const DERIVED_DICT_BYTES: u64 = 32 << 20;

/// Safe Rust mirror of `SiftLookupDepsSlot` (64 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DepsSlot {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub nfks: u32,
    pub nmaps: u32,
    pub fk_off: u32,
    pub map_off: u32,
    pub refs_off: u32,
    pub refs_len: u32,
    pub fk_codec: u16,
    pub map_codec: u16,
    pub flags: u32,
}

impl DepsSlot {
    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i64_at(dst, 0, self.fk_min);
        le::put_i64_at(dst, 8, self.fk_max);
        le::put_u64_at(dst, 16, self.fk_bloom);
        le::put_u64_at(dst, 24, self.map_bloom);
        le::put_u32_at(dst, 32, self.nfks);
        le::put_u32_at(dst, 36, self.nmaps);
        le::put_u32_at(dst, 40, self.fk_off);
        le::put_u32_at(dst, 44, self.map_off);
        le::put_u32_at(dst, 48, self.refs_off);
        le::put_u32_at(dst, 52, self.refs_len);
        le::put_u16_at(dst, 56, self.fk_codec);
        le::put_u16_at(dst, 58, self.map_codec);
        le::put_u32_at(dst, 60, self.flags);
    }
}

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

/// Source string pool view when transcoding pooled refs.
#[derive(Copy, Clone, Debug, Default)]
pub struct SrcStringPool<'a> {
    pub nstrings: u32,
    pub offs: &'a [u32],
    pub bytes: &'a [u8],
}

impl<'a> SrcStringPool<'a> {
    fn get(&self, code: u32) -> Option<Option<&'a [u8]>> {
        if code == 0 {
            return Some(None);
        }
        let id = (code - 1) as usize;
        if id >= self.nstrings as usize || id + 1 >= self.offs.len() {
            return None;
        }
        let a = self.offs[id] as usize;
        let b = self.offs[id + 1] as usize;
        if b < a || b > self.bytes.len() {
            return None;
        }
        Some(Some(&self.bytes[a..b]))
    }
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
        let off = if bw == 0 {
            0
        } else {
            unpack_bits(bits, u64::from(i) * u64::from(bw), bw)
        };
        out.push((fk_min as u64).wrapping_add(off) as i64);
    }
    out
}

fn decode_svarint(buf: &[u8], pos: &mut usize) -> Option<i64> {
    let zz = varint_get(buf, pos)?;
    Some(((zz >> 1) ^ (0u64.wrapping_sub(zz & 1))) as i64)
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
#[derive(Clone, Debug)]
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
    pub slots: Vec<DepsSlot>,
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

#[derive(Debug)]
pub struct AddGranuleArgs<'a0, 'a1, 'a2, 'a3> {
    pub g: u32,
    pub spool_len: u64,
    pub gd: GranDepsSummary,
    pub fks: &'a0 [i64],
    pub maps: &'a1 [i64],
    pub refs_data: &'a2 [u8],
    pub src_pooled: bool,
    pub src_n_out: u16,
    pub src_pool: SrcStringPool<'a3>,
}
#[derive(Debug)]
pub struct CopyV2SlotArgs<'a0, 'a1> {
    pub dst_g: u32,
    pub spool_len: u64,
    pub src_slot: DepsSlot,
    pub src_data: &'a0 [u8],
    pub src_pooled: bool,
    pub src_n_out: u16,
    pub src_pool: SrcStringPool<'a1>,
    pub want_rdep: bool,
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
            slots: vec![DepsSlot::default(); (ng as usize).max(1)],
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
        self.slots[g as usize] = DepsSlot {
            flags: SIFT_LDEP_SLOT_CANDIDATE_ONLY,
            ..DepsSlot::default()
        };
    }

    pub fn mark_bypass(&mut self, g: u32) {
        if g >= self.ngranules {
            return;
        }
        self.slots[g as usize] = DepsSlot {
            flags: SIFT_LDEP_SLOT_BYPASS,
            ..DepsSlot::default()
        };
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

    fn transcode_refs(
        &mut self,
        refs_data: &[u8],
        src_pooled: bool,
        src_n_out: u16,
        src_pool: SrcStringPool<'_>,
    ) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        let mut prev_fk_in = 0i64;
        let mut prev_fk_out = 0i64;

        while pos < refs_data.len() {
            let (fk, k0, k1, o0, o1) = if src_pooled {
                let delta = decode_svarint(refs_data, &mut pos)?;
                let fk = (prev_fk_in as u64).wrapping_add(delta as u64) as i64;
                prev_fk_in = fk;
                let c0 = u32::try_from(varint_get(refs_data, &mut pos)?).ok()?;
                let c1 = u32::try_from(varint_get(refs_data, &mut pos)?).ok()?;
                let c2 = u32::try_from(varint_get(refs_data, &mut pos)?).ok()?;
                let c3 = u32::try_from(varint_get(refs_data, &mut pos)?).ok()?;
                (
                    fk,
                    src_pool.get(c0)?,
                    src_pool.get(c1)?,
                    src_pool.get(c2)?,
                    src_pool.get(c3)?,
                )
            } else {
                if pos + 24 > refs_data.len() {
                    return None;
                }
                let fk = le::i64_at(refs_data, pos);
                let kl0 = le::u32_at(refs_data, pos + 8);
                let kl1 = le::u32_at(refs_data, pos + 12);
                let ol0 = le::u32_at(refs_data, pos + 16);
                let ol1 = le::u32_at(refs_data, pos + 20);
                pos += 24;
                let mut take_opt = |l: u32| -> Option<Option<&[u8]>> {
                    if l == u32::MAX {
                        return Some(None);
                    }
                    let lu = l as usize;
                    if pos + lu > refs_data.len() {
                        return None;
                    }
                    let sl = &refs_data[pos..pos + lu];
                    pos += lu;
                    Some(Some(sl))
                };
                let k0 = take_opt(kl0)?;
                let k1 = take_opt(kl1)?;
                let o0 = if src_n_out >= 1 { take_opt(ol0)? } else { None };
                let o1 = if src_n_out >= 2 { take_opt(ol1)? } else { None };
                (fk, k0, k1, o0, o1)
            };

            let o0_use = if self.n_out >= 1 { o0 } else { None };
            let o1_use = if self.n_out >= 2 { o1 } else { None };

            if self.pooled {
                let codes = [
                    self.intern_str(k0)?,
                    self.intern_str(k1)?,
                    self.intern_str(o0_use)?,
                    self.intern_str(o1_use)?,
                ];
                let fk_delta = (fk as u64).wrapping_sub(prev_fk_out as u64) as i64;
                prev_fk_out = fk;
                encode_pooled_deps_ref(&mut out, fk_delta, codes);
                self.varint_puts += POOLED_REF_VARINTS;
            } else {
                let len_or_max = |opt: Option<&[u8]>| opt.map_or(u32::MAX, |s| s.len() as u32);
                out.extend_from_slice(&fk.to_le_bytes());
                out.extend_from_slice(&len_or_max(k0).to_le_bytes());
                out.extend_from_slice(&len_or_max(k1).to_le_bytes());
                out.extend_from_slice(&len_or_max(o0_use).to_le_bytes());
                out.extend_from_slice(&len_or_max(o1_use).to_le_bytes());
                if let Some(s) = k0 {
                    out.extend_from_slice(s);
                }
                if let Some(s) = k1 {
                    out.extend_from_slice(s);
                }
                if let Some(s) = o0_use {
                    out.extend_from_slice(s);
                }
                if let Some(s) = o1_use {
                    out.extend_from_slice(s);
                }
            }
        }
        Some(out)
    }

    fn prepare_refs_bytes(
        &mut self,
        fixed_sz: u64,
        spool_len: u64,
        refs_data: &[u8],
        src_pooled: bool,
        src_n_out: u16,
        src_pool: SrcStringPool<'_>,
    ) -> Option<Vec<u8>> {
        let enc: Vec<u8> = if !refs_data.is_empty() && (self.pooled || src_pooled) {
            self.transcode_refs(refs_data, src_pooled, src_n_out, src_pool)?
        } else {
            refs_data.to_vec()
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
        AddGranuleArgs {
            g,
            spool_len,
            gd,
            fks,
            maps,
            refs_data,
            src_pooled,
            src_n_out,
            src_pool,
        }: AddGranuleArgs<'_, '_, '_, '_>,
    ) -> Vec<u8> {
        if g >= self.ngranules {
            return Vec::new();
        }
        self.any_dep = true;
        let fks_sz = u64::from(gd.n_fks) * 8;
        let maps_sz = u64::from(gd.n_maps) * 8;
        let Some(enc_refs) = self.prepare_refs_bytes(
            fks_sz + maps_sz,
            spool_len,
            refs_data,
            src_pooled,
            src_n_out,
            src_pool,
        ) else {
            self.mark_candidate(g);
            return Vec::new();
        };

        let mut off = spool_len;
        let mut out = Vec::with_capacity((fks_sz + maps_sz) as usize + enc_refs.len());
        let mut s = DepsSlot {
            fk_min: gd.fk_min,
            fk_max: gd.fk_max,
            fk_bloom: gd.fk_bloom,
            map_bloom: gd.map_bloom,
            nfks: gd.n_fks,
            nmaps: gd.n_maps,
            fk_codec: if gd.n_fks > 0 {
                SIFT_LDEP_CODEC_FIXED64
            } else {
                SIFT_LDEP_CODEC_NONE
            },
            map_codec: if gd.n_maps > 0 {
                SIFT_LDEP_CODEC_FIXED64
            } else {
                SIFT_LDEP_CODEC_NONE
            },
            flags: SIFT_LDEP_SLOT_FK_COMPLETE
                | SIFT_LDEP_SLOT_MAP_COMPLETE
                | if !enc_refs.is_empty() {
                    SIFT_LDEP_SLOT_HAS_REFS
                } else {
                    0
                },
            ..DepsSlot::default()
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
        CopyV2SlotArgs {
            dst_g,
            spool_len,
            src_slot,
            src_data,
            src_pooled,
            src_n_out,
            src_pool,
            want_rdep,
        }: CopyV2SlotArgs<'_, '_>,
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
        let maps_sz = if src_slot.map_codec == SIFT_LDEP_CODEC_FIXED64 {
            u64::from(src_slot.nmaps) * 8
        } else {
            0
        };
        let src_refs = if src_slot.refs_len > 0 {
            let a = src_slot.refs_off as usize;
            let b = a.saturating_add(src_slot.refs_len as usize);
            if b <= src_data.len() {
                &src_data[a..b]
            } else {
                self.mark_candidate(dst_g);
                return SlotAppendData::default();
            }
        } else {
            &[]
        };
        let Some(enc_refs) = self.prepare_refs_bytes(
            fks_sz + maps_sz,
            spool_len,
            src_refs,
            src_pooled,
            src_n_out,
            src_pool,
        ) else {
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
                let b = a + fks_sz as usize;
                if b > src_data.len() {
                    self.mark_candidate(dst_g);
                    return SlotAppendData::default();
                }
                let fk_bytes = &src_data[a..b];
                res.spool_bytes.extend_from_slice(fk_bytes);
                if want_rdep {
                    res.rdep_fks.reserve(src_slot.nfks as usize);
                    for i in 0..src_slot.nfks as usize {
                        res.rdep_fks.push(le::i64_at(fk_bytes, i * 8));
                    }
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
            let b = a + maps_sz as usize;
            if b > src_data.len() {
                self.mark_candidate(dst_g);
                return SlotAppendData::default();
            }
            let mp_bytes = &src_data[a..b];
            res.spool_bytes.extend_from_slice(mp_bytes);
            if want_rdep {
                res.rdep_maps.reserve(src_slot.nmaps as usize);
                for i in 0..src_slot.nmaps as usize {
                    res.rdep_maps.push(le::u64_at(mp_bytes, i * 8));
                }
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

    /// Fast-path copy of a legacy v1 ref span (`SIFT_DERIVED_LIST_DEPS` without recompute).
    pub fn copy_v1_slot(
        &mut self,
        dst_g: u32,
        spool_len: u64,
        span: &[u8],
        src_n_out: u16,
        want_rdep: bool,
    ) -> SlotAppendData {
        if dst_g >= self.ngranules || span.len() < GRAN_DEPS_BYTES {
            self.mark_candidate(dst_g);
            return SlotAppendData::default();
        }
        let gd = GranDepsSummary {
            fk_min: le::i64_at(span, 0),
            fk_max: le::i64_at(span, 8),
            fk_bloom: le::u64_at(span, 16),
            map_bloom: le::u64_at(span, 24),
            n_fks: le::u32_at(span, 32),
            n_maps: le::u32_at(span, 36),
        };
        let fks_sz = (gd.n_fks as usize).saturating_mul(8);
        let maps_sz = (gd.n_maps as usize).saturating_mul(8);
        let prefix = GRAN_DEPS_BYTES
            .saturating_add(fks_sz)
            .saturating_add(maps_sz);
        if prefix >= span.len() {
            self.mark_candidate(dst_g);
            return SlotAppendData::default();
        }
        let mut fks = Vec::with_capacity(gd.n_fks as usize);
        for i in 0..(gd.n_fks as usize) {
            fks.push(le::i64_at(span, GRAN_DEPS_BYTES + i * 8));
        }
        let mut maps = Vec::with_capacity(gd.n_maps as usize);
        for i in 0..(gd.n_maps as usize) {
            maps.push(le::i64_at(span, GRAN_DEPS_BYTES + fks_sz + i * 8));
        }
        let refs_slice = &span[prefix..];
        let spool_bytes = self.add_granule(AddGranuleArgs {
            g: dst_g,
            spool_len,
            gd,
            fks: &fks,
            maps: &maps,
            refs_data: refs_slice,
            src_pooled: false,
            src_n_out,
            src_pool: SrcStringPool::default(),
        });
        let rdep_fks = if want_rdep { fks } else { Vec::new() };
        let rdep_maps = if want_rdep {
            maps.into_iter().map(|m| m as u64).collect()
        } else {
            Vec::new()
        };
        SlotAppendData {
            spool_bytes,
            rdep_fks,
            rdep_maps,
        }
    }

    /// Returns candidate-only granule indices in `0..ng` (to record in `RdepBuilder`).
    pub fn candidate_granules(&self, ng: u32) -> Vec<u32> {
        let mut out = Vec::new();
        for g in 0..ng.min(self.slots.len() as u32) {
            if (self.slots[g as usize].flags & SIFT_LDEP_SLOT_CANDIDATE_ONLY) != 0 {
                out.push(g);
            }
        }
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
    pub fn finalize(&mut self, ng: u32, data_bytes: u64, rdep_len: u64) -> DepsFinishPlan {
        let dir_end = (DEPS_HDR_BYTES as u64) + u64::from(ng) * (DEPS_SLOT_BYTES as u64);
        self.ngranules = ng;
        self.dir_end = dir_end;
        self.has_rdep = rdep_len > 0;

        let version = if self.pooled {
            SIFT_LOOKUP_DEPS_VERSION_V2
        } else {
            SIFT_LOOKUP_DEPS_VERSION
        };
        let flags = (if !self.any_dep {
            SIFT_LDEP_HDR_BYPASS_ONLY
        } else {
            0
        }) | (if self.any_refs {
            SIFT_LDEP_HDR_HAS_REFS
        } else {
            0
        }) | (if self.pooled && self.any_refs {
            SIFT_LDEP_HDR_REFS_POOLED
        } else {
            0
        }) | (if rdep_len > 0 {
            SIFT_LDEP_HDR_HAS_RDEP
        } else {
            0
        });

        le::put_u32_at(&mut self.hdr_bytes, 0, SIFT_LOOKUP_DEPS_MAGIC);
        le::put_u16_at(&mut self.hdr_bytes, 4, version);
        le::put_u16_at(&mut self.hdr_bytes, 6, flags);
        le::put_u32_at(&mut self.hdr_bytes, 8, ng);
        le::put_u32_at(&mut self.hdr_bytes, 12, DEPS_HDR_BYTES as u32);
        le::put_u64_at(&mut self.hdr_bytes, 16, self.spec);
        le::put_u64_at(&mut self.hdr_bytes, 24, data_bytes);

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
            s.encode(&mut self.slots_bytes[g * DEPS_SLOT_BYTES..(g + 1) * DEPS_SLOT_BYTES]);
        }

        let (rdep_pad, total_len) = if rdep_len > 0 {
            let aligned = rup8_u64(dir_end + data_bytes);
            (
                (aligned - (dir_end + data_bytes)) as usize,
                aligned + rdep_len,
            )
        } else {
            (0, dir_end + data_bytes)
        };

        DepsFinishPlan {
            pool_wire: Vec::new(),
            rdep_pad,
            total_len,
            any_refs: self.any_refs,
            has_rdep: self.has_rdep,
        }
    }

    /// Reads header and/or slot directory bytes into `dst` starting at section offset `off`,
    /// returning `(bytes_written, remaining_spool_offset, remaining_spool_len)`.
    pub fn fill_prefix(&self, off: u64, dst: &mut [u8]) -> (usize, u64, usize) {
        let mut pos = off;
        let mut written = 0usize;
        let total = dst.len();
        if written < total && pos < DEPS_HDR_BYTES as u64 {
            let take = (total - written).min(DEPS_HDR_BYTES - pos as usize);
            dst[written..written + take]
                .copy_from_slice(&self.hdr_bytes[pos as usize..pos as usize + take]);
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
