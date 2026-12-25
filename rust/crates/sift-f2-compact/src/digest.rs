//! Format 2.5 Bit-58 (`SIFT_F25_COL_LINEAGE_DIGEST`) 128-bit per-column content
//! digests, rewritten-granule lineage matching (`digest.c`), and `CLNG` compaction
//! lineage wire codecs (`lineage.{h,c}`).

use sift_f2_l0::{ColValues, PartSpec, RowBuf};
use sift_f2_manifest::cd_att_bit;
use sift_f2_part::{
    GranuleColDigest, GranuleState, GranuleStateHeader, GranuleStateSec, SIFT_GRANULE_STATE_MAGIC,
    SIFT_GRANULE_STATE_VERSION, SIFT_GSTATE_DV_SETTLED, SIFT_GSTATE_EXACT_DIGEST,
    SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV, SIFT_GSTATE_HASH_SEED0, SIFT_GSTATE_HASH_SEED1,
    SIFT_GSTATE_HDR_FOLDED, SIFT_GSTATE_NO_DV_SLICE,
};
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_STATE_COL_LINEAGE,
    SIFT_XFORM_STATE_GRAN_FOLD, SiftTransformColDigest, TransformEventWire,
    xform_state_unpack_cols,
};
use sift_granule::ColKind;
use sift_host::{Host, SiftError};

use crate::alloc::{ByteReader, corrupt};
use crate::hybrid::{HybClassItem, HybridOutGran};

// ---------------------------------------------------------------------------
// `CLNG` Wire Structures (`lineage.h`)
// ---------------------------------------------------------------------------

pub const SIFT_COMPACT_LINEAGE_MAGIC: u32 = 0x474E_4C43; // "CLNG"
pub const SIFT_COMPACT_LINEAGE_VERSION: u16 = 1;
pub const SIFT_COMPACT_LINEAGE_DICT_CAP: u64 = 2u64 << 20;

pub const SIFT_CLNG_WHOLE_PARTS: u32 = 1u32 << 0;
pub const SIFT_CLNG_GRANULE_MAP: u32 = 1u32 << 1;
pub const SIFT_CLNG_GRANULE_CONCAT: u32 = 1u32 << 2;
pub const SIFT_CLNG_DICT_IDENTITY: u32 = 1u32 << 3;
pub const SIFT_CLNG_DICT_REMAPPED: u32 = 1u32 << 4;
pub const SIFT_CLNG_DELTA_FOLDED: u32 = 1u32 << 5;
pub const SIFT_CLNG_DV_EXCISED: u32 = 1u32 << 6;

pub const SIFT_CLNG_SRC_FOLDED: u32 = 1u32 << 0;
pub const SIFT_CLNG_SRC_DICT_IDENTITY: u32 = 1u32 << 1;

pub const SIFT_CLNG_GRAN_EXACT: u32 = 1u32 << 0;
pub const SIFT_CLNG_GRAN_DV_EXCISED: u32 = 1u32 << 1;
pub const SIFT_CLNG_GRAN_FOLDED: u32 = 1u32 << 2;
pub const SIFT_CLNG_GRAN_COL_LINEAGE: u32 = 1u32 << 3;

pub const SIFT_CLNG_DICT_UNMAPPED: u32 = 1u32 << 0;

/// 56-byte compaction lineage header (`SiftCompactLineageHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageHdr {
    pub magic: u32,
    pub version: u16,
    pub reserved: u16,
    pub flags: u32,
    pub nsources: u32,
    pub ngranules: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub pad: u32,
    pub folded_att_bloom: u64,
    pub folded_delta_gen: u64,
    pub out_nrows: u64,
}

const _: () = assert!(core::mem::size_of::<CompactLineageHdr>() == 56);

/// 40-byte compaction lineage source entry (`SiftCompactLineageSrc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageSrc {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub live_rows: u64,
    pub ndead: u32,
    pub ngranules: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<CompactLineageSrc>() == 40);

/// 16-byte per-granule lineage entry (`SiftCompactLineageGran`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageGran {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<CompactLineageGran>() == 16);

/// 16-byte per-dictionary remap entry (`SiftCompactLineageDict`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageDict {
    pub src_idx: u16,
    pub leaf: u16,
    pub ncodes: u32,
    pub off: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<CompactLineageDict>() == 16);

/// Resolved compaction lineage view consumed by `sift-f2-derived` / `sift-f2-preagg`
/// (`SiftCompactLineageView`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageView {
    pub hdr: CompactLineageHdr,
    pub sources: Vec<CompactLineageSrc>,
    pub grans: Vec<CompactLineageGran>,
    pub dicts: Vec<CompactLineageDict>,
    pub codes: Vec<u32>,
    /// Per-output-granule changed/folded attnum bloom (`TRME` v2 bit 58).
    pub gran_att_bloom: Option<Vec<u64>>,
    /// Per-granule folded column digests synthesized from a v2 event.
    pub event_folded_gs: Option<GranuleStateSec>,
    pub legacy_join: bool,
}

impl CompactLineageView {
    /// Looks up the dictionary remap for `(src_idx, leaf)` (`sift_compact_lineage_dict_map`).
    /// Returns `(map_slice, unmapped)`.
    pub fn dict_map(&self, src_idx: u32, leaf: u16) -> (Option<&[u32]>, bool) {
        if (self.hdr.flags & SIFT_CLNG_DICT_IDENTITY) != 0 {
            return (None, false);
        }
        if let Some(src) = self.sources.get(src_idx as usize)
            && (src.flags & SIFT_CLNG_SRC_DICT_IDENTITY) != 0
        {
            return (None, false);
        }
        for d in &self.dicts {
            if u32::from(d.src_idx) == src_idx && d.leaf == leaf {
                if (d.flags & SIFT_CLNG_DICT_UNMAPPED) != 0 {
                    return (None, true);
                }
                let start = d.off as usize;
                let end = start + d.ncodes as usize;
                return (self.codes.get(start..end), false);
            }
        }
        if self.dicts.is_empty()
            && (self.hdr.flags & SIFT_CLNG_DICT_IDENTITY) == 0
            && (self.hdr.flags & SIFT_CLNG_DICT_REMAPPED) != 0
            && !self.legacy_join
        {
            return (None, true);
        }
        (None, false)
    }

    /// Returns `true` when `grans` is a verbatim sequential concatenation of all source granules.
    pub fn gmap_is_concat(&self) -> bool {
        if (self.hdr.flags & SIFT_CLNG_WHOLE_PARTS) == 0
            || (self.hdr.flags & SIFT_CLNG_GRANULE_MAP) == 0
            || self.grans.is_empty()
        {
            return false;
        }
        let mut at = 0usize;
        for (i, s) in self.sources.iter().enumerate() {
            let sg = s.ngranules as usize;
            if sg == 0 || sg > self.grans.len().saturating_sub(at) {
                return false;
            }
            for k in 0..sg {
                let g = &self.grans[at];
                if (g.flags & SIFT_CLNG_GRAN_EXACT) == 0
                    || g.src_idx != i as u32
                    || g.src_granule != k as u32
                {
                    return false;
                }
                at += 1;
            }
        }
        at == self.grans.len()
    }

    /// Serializes this view into wire-exact `CLNG` v1 bytes.
    pub fn encode_clng(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            56 + self.sources.len() * 40
                + self.grans.len() * 16
                + self.dicts.len() * 16
                + self.codes.len() * 4,
        );
        let push32 = |o: &mut Vec<u8>, xs: &[u32]| {
            for &x in xs {
                o.extend_from_slice(&x.to_le_bytes());
            }
        };
        let push64 = |o: &mut Vec<u8>, xs: &[u64]| {
            for &x in xs {
                o.extend_from_slice(&x.to_le_bytes());
            }
        };
        out.extend_from_slice(&SIFT_COMPACT_LINEAGE_MAGIC.to_le_bytes());
        out.extend_from_slice(&SIFT_COMPACT_LINEAGE_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        push32(
            &mut out,
            &[
                self.hdr.flags,
                self.sources.len() as u32,
                self.grans.len() as u32,
                self.dicts.len() as u32,
                self.codes.len() as u32,
                0,
            ],
        );
        push64(
            &mut out,
            &[
                self.hdr.folded_att_bloom,
                self.hdr.folded_delta_gen,
                self.hdr.out_nrows,
            ],
        );
        for s in &self.sources {
            push64(&mut out, &[s.src_gen, s.dv_gen, s.live_rows]);
            push32(&mut out, &[s.ndead, s.ngranules, s.flags, s.reserved]);
        }
        for g in &self.grans {
            push32(&mut out, &[g.src_idx, g.src_granule, g.flags, g.reserved]);
        }
        for d in &self.dicts {
            out.extend_from_slice(&d.src_idx.to_le_bytes());
            out.extend_from_slice(&d.leaf.to_le_bytes());
            push32(&mut out, &[d.ncodes, d.off, d.flags]);
        }
        push32(&mut out, &self.codes);
        out
    }

    /// Decodes and validates wire-exact `CLNG` v1 bytes.
    pub fn decode_clng(raw: &[u8]) -> Result<Self, SiftError> {
        let mut r = ByteReader::new(raw, "CLNG");
        let (magic, version) =
            r.expect_magic_version(SIFT_COMPACT_LINEAGE_MAGIC, SIFT_COMPACT_LINEAGE_VERSION)?;
        let hdr = CompactLineageHdr {
            magic,
            version,
            reserved: r.u16()?,
            flags: r.u32()?,
            nsources: r.u32()?,
            ngranules: r.u32()?,
            ndicts: r.u32()?,
            ncodes: r.u32()?,
            pad: r.u32()?,
            folded_att_bloom: r.u64()?,
            folded_delta_gen: r.u64()?,
            out_nrows: r.u64()?,
        };
        let body = u64::from(hdr.nsources) * 40
            + u64::from(hdr.ngranules) * 16
            + u64::from(hdr.ndicts) * 16
            + u64::from(hdr.ncodes) * 4;
        if body != r.remaining() as u64 || hdr.nsources == 0 {
            return Err(corrupt("CLNG section length mismatch"));
        }
        let sources = r.read_vec(hdr.nsources, |cur| {
            Ok(CompactLineageSrc {
                src_gen: cur.u64()?,
                dv_gen: cur.u64()?,
                live_rows: cur.u64()?,
                ndead: cur.u32()?,
                ngranules: cur.u32()?,
                flags: cur.u32()?,
                reserved: cur.u32()?,
            })
        })?;
        let grans = r.read_vec(hdr.ngranules, |cur| {
            Ok(CompactLineageGran {
                src_idx: cur.u32()?,
                src_granule: cur.u32()?,
                flags: cur.u32()?,
                reserved: cur.u32()?,
            })
        })?;
        let ncodes = hdr.ncodes;
        let dicts = r.read_vec(hdr.ndicts, |cur| {
            let d = CompactLineageDict {
                src_idx: cur.u16()?,
                leaf: cur.u16()?,
                ncodes: cur.u32()?,
                off: cur.u32()?,
                flags: cur.u32()?,
            };
            if u64::from(d.off) + u64::from(d.ncodes) > u64::from(ncodes) {
                return Err(corrupt("CLNG dictionary remap out of range"));
            }
            Ok(d)
        })?;
        let codes = r.read_vec(ncodes, ByteReader::u32)?;
        let mut view = Self {
            hdr,
            sources,
            grans,
            dicts,
            codes,
            gran_att_bloom: None,
            event_folded_gs: None,
            legacy_join: false,
        };
        if (view.hdr.flags & SIFT_CLNG_GRANULE_CONCAT) == 0 && view.gmap_is_concat() {
            view.hdr.flags |= SIFT_CLNG_GRANULE_CONCAT;
        }
        Ok(view)
    }
}

// ---------------------------------------------------------------------------
// Format 2.5 Bit-58 Per-Column 128-bit Content Digests (`digest.c`)
// ---------------------------------------------------------------------------

#[inline]
fn digest_mix<H: Host>(host: &H, h0: &mut u64, h1: &mut u64, data: &[u8]) {
    *h0 = host.hash_bytes_ext(data, *h0);
    *h1 = host.hash_bytes_ext(data, *h1);
}

/// Computes one 128-bit per-column content digest matching `digest_one_col` in `digest.c`.
pub fn digest_one_col<H: Host>(
    host: &H,
    rb: &RowBuf,
    col: usize,
    attnum: i16,
) -> Option<SiftTransformColDigest> {
    if rb.is_child(col) {
        return None;
    }
    let c = &rb.cols[col];
    if c.has_tags && c.tags.iter().any(|&t| t != 0) {
        return None;
    }
    let nrows = rb.len();
    let mut h0 =
        SIFT_GSTATE_HASH_SEED0 ^ (u64::from(attnum as u16).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let mut h1 = SIFT_GSTATE_HASH_SEED1 ^ (((nrows as u64) << 32) | (nrows as u32 as u64));
    let kind_byte = [rb.kinds[col] as u8];
    digest_mix(host, &mut h0, &mut h1, &kind_byte);

    if nrows > 0 {
        let null_bytes: Vec<u8> = c.isnull.iter().map(|&b| u8::from(b)).collect();
        digest_mix(host, &mut h0, &mut h1, &null_bytes);
        match (&rb.kinds[col], &c.values) {
            (ColKind::Int, ColValues::Int(vals)) => {
                for (r, &v) in vals.iter().enumerate() {
                    let x = if c.isnull[r] { 0i64 } else { v };
                    digest_mix(host, &mut h0, &mut h1, &x.to_le_bytes());
                }
            }
            (ColKind::F8, ColValues::F8(vals)) => {
                for (r, &v) in vals.iter().enumerate() {
                    let x = if c.isnull[r] { 0.0f64 } else { v };
                    digest_mix(host, &mut h0, &mut h1, &x.to_bits().to_le_bytes());
                }
            }
            (ColKind::Str, ColValues::Str(vals)) => {
                for (r, s) in vals.iter().enumerate() {
                    if c.isnull[r] {
                        continue;
                    }
                    let len = s.len() as u32;
                    digest_mix(host, &mut h0, &mut h1, &len.to_le_bytes());
                    if !s.is_empty() {
                        digest_mix(host, &mut h0, &mut h1, s);
                    }
                }
            }
            _ => return None,
        }
    }
    if h0 == 0 && h1 == 0 {
        h0 = 1;
    }
    Some(SiftTransformColDigest {
        attnum,
        reserved: [0; 3],
        hash_lo: h0,
        hash_hi: h1,
    })
}

/// Computes per-column 128-bit content digests for all columns of `rb` (`sift_col_digest_rowbuf`).
pub fn digest_rowbuf_cols<H: Host>(
    host: &H,
    rb: &RowBuf,
    spec: &PartSpec,
) -> Option<Vec<SiftTransformColDigest>> {
    if rb.is_empty() || spec.ncols() == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(spec.ncols());
    for c in 0..spec.ncols() {
        let attnum = (c + 1) as i16;
        out.push(digest_one_col(host, rb, c, attnum)?);
    }
    Some(out)
}

/// Matches rewritten output granules 1:1 to source granules via per-column content digests
/// and populates `col_diff_bloom` (`sift_hybrid_match_col_lineage`).
pub fn match_col_lineage(
    items: &[HybClassItem],
    epoch_id: i64,
    kb: usize,
    ncols: usize,
    out: &mut [HybridOutGran],
) {
    if ncols == 0 || out.is_empty() || items.is_empty() {
        return;
    }
    let mut used = vec![false; items.len()];
    for og in out.iter_mut() {
        if og.is_pass || og.out_col_digests.is_none() || og.gd.nrows == 0 {
            continue;
        }
        let found = if og.has_lineage_src {
            items.iter().enumerate().find_map(|(i, it)| {
                (!used[i]
                    && it.rewrite
                    && it.part_idx == og.src_part
                    && it.granule == og.src_g
                    && it.src_col_digests.is_some()
                    && it.src_nrows == u32::from(og.gd.nrows))
                .then_some(i)
            })
        } else {
            let mut single: Option<usize> = None;
            let mut ambiguous = false;
            for (i, it) in items.iter().enumerate() {
                if used[i]
                    || !it.rewrite
                    || it.epoch_id != epoch_id
                    || it.src_col_digests.is_none()
                    || it.src_nrows != u32::from(og.gd.nrows)
                {
                    continue;
                }
                if kb > 0 && (it.lo[..kb] > og.key_hi[..kb] || og.key_lo[..kb] > it.hi[..kb]) {
                    continue;
                }
                if single.is_some() {
                    ambiguous = true;
                    break;
                }
                single = Some(i);
            }
            if ambiguous { None } else { single }
        };

        let Some(mi) = found else {
            continue;
        };
        let (Some(sd), Some(dd)) = (
            items[mi].src_col_digests.as_ref(),
            og.out_col_digests.as_ref(),
        ) else {
            continue;
        };
        if sd.len() < ncols || dd.len() < ncols {
            continue;
        }
        let mut diff_bloom = 0u64;
        let mut same_cols = 0usize;
        for c in 0..ncols {
            if sd[c].attnum != dd[c].attnum
                || sd[c].hash_lo != dd[c].hash_lo
                || sd[c].hash_hi != dd[c].hash_hi
            {
                diff_bloom |= cd_att_bit(dd[c].attnum);
            } else {
                same_cols += 1;
            }
        }
        if same_cols > 0 && (!og.has_lineage_src || diff_bloom != 0) {
            used[mi] = true;
            og.has_col_lineage = true;
            og.src_part = items[mi].part_idx;
            og.src_g = items[mi].granule;
            og.col_diff_bloom = diff_bloom;
        }
    }
}

/// Synthesizes a [`GranuleStateSec`] carrying per-granule folded column digests from a
/// `TRME` v2 event (`sift_xform_build_folded_gs`).
pub fn build_folded_granule_state(
    ev: &TransformEventWire,
    srcs: &[CompactLineageSrc],
) -> Option<GranuleStateSec> {
    if ev.hdr.version < SIFT_TRANSFORM_VERSION_V2
        || (ev.hdr.flags & SIFT_XFORM_F_COL_LINEAGE) == 0
        || ev.states.is_empty()
    {
        return None;
    }
    let mut src_base = Vec::with_capacity(srcs.len());
    let mut base = 0u32;
    for s in srcs {
        src_base.push(base);
        base = base.saturating_add(s.ngranules);
    }
    let mut entries = Vec::new();
    let mut cols = Vec::new();
    for st in &ev.states {
        if (st.flags & SIFT_XFORM_STATE_GRAN_FOLD) == 0 {
            continue;
        }
        let Some(src) = srcs.get(st.src_idx as usize) else {
            continue;
        };
        if st.granule >= src.ngranules {
            continue;
        }
        let (col_off, col_count) = xform_state_unpack_cols(st.delta_hash_hi);
        let end = (col_off as usize).saturating_add(col_count as usize);
        if col_count == 0 || end > ev.col_digests.len() {
            continue;
        }
        let out_off = cols.len() as u32;
        for cd in &ev.col_digests[col_off as usize..end] {
            cols.push(GranuleColDigest {
                attnum: cd.attnum,
                reserved: [0; 3],
                hash_lo: cd.hash_lo,
                hash_hi: cd.hash_hi,
            });
        }
        let dv_flags = if st.dv_gen != 0 {
            SIFT_GSTATE_HAS_DV | SIFT_GSTATE_DV_SETTLED
        } else {
            0
        };
        entries.push(GranuleState {
            slot: src_base[st.src_idx as usize] + st.granule,
            flags: SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST | dv_flags,
            dv_gen: st.dv_gen,
            delta_cut: st.delta_cut,
            hash_lo: st.delta_hash_lo,
            hash_hi: st.delta_hash_hi,
            ndead: st.ndead,
            dv_slice: SIFT_GSTATE_NO_DV_SLICE,
            col_off: out_off,
            col_count,
        });
    }
    if entries.is_empty() {
        return None;
    }
    Some(GranuleStateSec {
        hdr: GranuleStateHeader {
            magic: SIFT_GRANULE_STATE_MAGIC,
            version: SIFT_GRANULE_STATE_VERSION,
            flags: SIFT_GSTATE_HDR_FOLDED,
            count: entries.len() as u32,
            col_count: cols.len() as u32,
        },
        entries,
        cols,
    })
}

/// Queries the per-granule changed/folded attnum Bloom mask recorded in a `TRME` v2 event
/// (`sift_xform_event_gran_bloom`). Returns `(bloom, found)`.
pub fn event_gran_bloom(ev: &TransformEventWire, src_idx: u32, src_granule: u32) -> (u64, bool) {
    let mut bloom = 0u64;
    let mut found = false;
    if ev.hdr.version >= SIFT_TRANSFORM_VERSION_V2 && (ev.hdr.flags & SIFT_XFORM_F_COL_LINEAGE) != 0
    {
        for st in &ev.states {
            if (st.flags & (SIFT_XFORM_STATE_GRAN_FOLD | SIFT_XFORM_STATE_COL_LINEAGE)) != 0
                && st.src_idx == src_idx
                && st.granule == src_granule
            {
                bloom |= st.delta_hash_lo;
                found = true;
            }
        }
    }
    (bloom, found)
}

/// Initializes per-output-granule Bloom masks from a `TRME` v2 event (`sift_xform_init_gran_blooms`).
pub fn init_gran_blooms(
    ev: &TransformEventWire,
    gmap: &mut [CompactLineageGran],
) -> Option<Vec<u64>> {
    if gmap.is_empty()
        || ev.hdr.version < SIFT_TRANSFORM_VERSION_V2
        || (ev.hdr.flags & SIFT_XFORM_F_COL_LINEAGE) == 0
    {
        return None;
    }
    let mut blooms = vec![0u64; gmap.len()];
    for (g, gm) in gmap.iter_mut().enumerate() {
        if (gm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
            continue;
        }
        let (b, found) = event_gran_bloom(ev, gm.src_idx, gm.src_granule);
        blooms[g] = b;
        if !found
            && (gm.flags & SIFT_CLNG_GRAN_FOLDED) != 0
            && (gm.flags & SIFT_CLNG_GRAN_COL_LINEAGE) == 0
        {
            gm.flags &= !SIFT_CLNG_GRAN_FOLDED;
        }
    }
    Some(blooms)
}
