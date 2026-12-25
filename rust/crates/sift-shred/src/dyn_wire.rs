//! `SEC_DYN_JSONB` wire serialization & deserialization matching
//! `src/col/shred/dyn_io.c` byte-for-byte.

use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_host::{Host, SiftError};

use crate::dyn_jsonb::{
    DYN_WIRE_HDR_SIZE, DynPart, DynResEntry, DynStats, DynSubcol, DynTypeTag, DynVariantSlot,
    DynZone, SIFT_DYN_COMPRESS_MIN, SIFT_DYN_MAGIC, SIFT_DYN_SC_INT8, SIFT_DYN_SC_INT32,
    SIFT_DYN_SC_SLEN_U8, SIFT_DYN_SC_SLEN_U16, SIFT_DYN_SC_SOFF_U16, SIFT_DYN_SC_SOFF_U32,
    SIFT_DYN_SC_UNIFORM_TAG, SIFT_DYN_VERSION, SIFT_DYN_WIRE_COMPACT_BOOL,
    SIFT_DYN_WIRE_COMPACT_RES, SIFT_DYN_WIRE_LZ4, SIFT_DYN_WIRE_ZONES_ONLY, SIFT_DYN_WIRE_ZSTD,
};
use crate::hash::crc32c;

impl DynZone {
    pub(crate) fn write_le(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.imin.to_le_bytes());
        out.extend_from_slice(&self.imax.to_le_bytes());
        out.extend_from_slice(&self.fmin.to_le_bytes());
        out.extend_from_slice(&self.fmax.to_le_bytes());
        out.extend_from_slice(&self.bloom.to_le_bytes());
        out.extend_from_slice(&self.str_min_len.to_le_bytes());
        out.extend_from_slice(&self.str_max_len.to_le_bytes());
        out.extend_from_slice(&self.n_present.to_le_bytes());
        out.extend_from_slice(&self.n_null.to_le_bytes());
        out.extend_from_slice(&self.n_int.to_le_bytes());
        out.extend_from_slice(&self.n_float.to_le_bytes());
        out.extend_from_slice(&self.n_str.to_le_bytes());
        out.extend_from_slice(&self.n_blob.to_le_bytes());
        out.extend_from_slice(&self.type_mask.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub(crate) fn read_le(r: &mut Reader<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            imin: r.i64()?,
            imax: r.i64()?,
            fmin: r.f64()?,
            fmax: r.f64()?,
            bloom: r.u64()?,
            str_min_len: r.u32()?,
            str_max_len: r.u32()?,
            n_present: r.u32()?,
            n_null: r.u32()?,
            n_int: r.u32()?,
            n_float: r.u32()?,
            n_str: r.u32()?,
            n_blob: r.u32()?,
            type_mask: r.u16()?,
            flags: r.u16()?,
            pad: r.u32()?,
        })
    }
}

impl DynVariantSlot {
    pub(crate) fn write_le(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.row.to_le_bytes());
        out.push(self.tag as u8);
        out.push(self.b);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&self.val_u64.to_le_bytes());
        out.extend_from_slice(&self.val_len.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
    }

    pub(crate) fn read_le(r: &mut Reader<'_>) -> Result<Self, SiftError> {
        let row = r.u32()?;
        let (tag, b, val_u64, val_len) = read_dyn_val_fields(r, false, "variant")?;
        Ok(Self {
            row,
            tag,
            b,
            val_u64,
            val_len,
        })
    }
}

fn read_dyn_val_fields(
    r: &mut Reader<'_>,
    has_align_pad: bool,
    kind: &str,
) -> Result<(DynTypeTag, u8, u64, u32), SiftError> {
    let tag_raw = r.u8()?;
    let tag = DynTypeTag::from_u8(tag_raw).ok_or_else(|| SiftError::CorruptData {
        msg: format!("invalid SEC_DYN_JSONB {kind} tag {tag_raw}"),
        detail: String::new(),
    })?;
    let b = r.u8()?;
    let _pad = r.u16()?;
    if has_align_pad {
        let _align_pad = r.u32()?;
    }
    let val_u64 = r.u64()?;
    let val_len = r.u32()?;
    let _tail_pad = r.u32()?;
    Ok((tag, b, val_u64, val_len))
}

impl DynResEntry {
    pub(crate) fn write_le(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key_off.to_le_bytes());
        out.extend_from_slice(&self.key_len.to_le_bytes());
        out.push(self.tag as u8);
        out.push(self.b);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&self.val_u64.to_le_bytes());
        out.extend_from_slice(&self.val_len.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
    }

    pub(crate) fn read_le(r: &mut Reader<'_>) -> Result<Self, SiftError> {
        let key_off = r.u32()?;
        let key_len = r.u32()?;
        let (tag, b, val_u64, val_len) = read_dyn_val_fields(r, true, "residual")?;
        Ok(Self {
            key_off,
            key_len,
            tag,
            b,
            val_u64,
            val_len,
        })
    }
}

impl DynPart {
    /// Serializes the full `SEC_DYN_JSONB` section without compression.
    pub fn serialize(&self) -> Vec<u8> {
        self.serialize_impl::<NoHost>(false, None)
    }

    /// Serializes a zones-only `SEC_DYN_JSONB` section without compression.
    pub fn serialize_zones(&self) -> Vec<u8> {
        self.serialize_impl::<NoHost>(true, None)
    }

    /// Serializes the full `SEC_DYN_JSONB` section with optional zstd/lz4 compression via `host`.
    pub fn serialize_with_host<H: Host>(&self, host: &H) -> Vec<u8> {
        self.serialize_impl(false, Some(host))
    }

    /// Serializes a zones-only `SEC_DYN_JSONB` section with optional compression via `host`.
    pub fn serialize_zones_with_host<H: Host>(&self, host: &H) -> Vec<u8> {
        self.serialize_impl(true, Some(host))
    }

    fn serialize_impl<H: Host>(&self, zones_only: bool, host: Option<&H>) -> Vec<u8> {
        let mut raw = Vec::new();
        let mut flags = SIFT_DYN_WIRE_COMPACT_BOOL
            | if zones_only {
                SIFT_DYN_WIRE_ZONES_ONLY | SIFT_DYN_WIRE_COMPACT_RES
            } else {
                0
            };
        if self.res_entries.is_empty() {
            flags |= SIFT_DYN_WIRE_COMPACT_RES;
        }

        raw.extend_from_slice(&self.key_names);
        if !zones_only {
            raw.extend_from_slice(&self.str_arena);
            raw.extend_from_slice(&self.blob_arena);
            if !self.res_entries.is_empty() {
                for &off in &self.res_row_off {
                    raw.extend_from_slice(&off.to_le_bytes());
                }
                for re in &self.res_entries {
                    re.write_le(&mut raw);
                }
            }
        }

        let nrows = self.stats.nrows as usize;
        for sc in &self.subcols {
            if zones_only {
                write_wire_subcol(
                    &mut raw,
                    sc.name_off,
                    sc.name_len,
                    sc.dominant_tag,
                    0,
                    sc.type_mask,
                    0,
                );
                for z in &sc.zones {
                    z.write_le(&mut raw);
                }
                continue;
            }
            serialize_subcol(&mut raw, sc, nrows);
        }

        let (final_flags, payload) = maybe_compress(raw, flags, host);
        let crc = crc32c(&payload);

        let mut out = Vec::with_capacity(DYN_WIRE_HDR_SIZE + payload.len());
        out.extend_from_slice(&SIFT_DYN_MAGIC.to_le_bytes());
        out.extend_from_slice(&SIFT_DYN_VERSION.to_le_bytes());
        out.extend_from_slice(&final_flags.to_le_bytes());
        for v in [
            self.stats.nrows,
            self.stats.ngranules,
            self.granule_rows,
            self.blob_threshold,
            self.subcols.len() as u32,
            self.stats.n_distinct_keys,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let zlen = |n: usize| if zones_only { 0u64 } else { n as u64 };
        for v in [
            self.key_names.len() as u64,
            zlen(self.str_arena.len()),
            zlen(self.blob_arena.len()),
            zlen(self.res_entries.len()),
            self.stats.raw_input_bytes,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [self.stats.mixed_type_subcols, self.stats.blob_values, crc] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.jsonb_att.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        debug_assert_eq!(out.len(), DYN_WIRE_HDR_SIZE);
        out.extend_from_slice(&payload);
        out
    }

    /// Deserializes an uncompressed `SEC_DYN_JSONB` section (`sift_dyn_deserialize`).
    pub fn deserialize(buf: &[u8]) -> Result<Self, SiftError> {
        Self::deserialize_impl::<NoHost>(buf, None)
    }

    /// Deserializes a `SEC_DYN_JSONB` section, decompressing zstd/lz4 via `host`.
    pub fn deserialize_with_host<H: Host>(buf: &[u8], host: &H) -> Result<Self, SiftError> {
        Self::deserialize_impl(buf, Some(host))
    }

    fn deserialize_impl<H: Host>(buf: &[u8], host: Option<&H>) -> Result<Self, SiftError> {
        if buf.len() < DYN_WIRE_HDR_SIZE {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "SEC_DYN_JSONB buffer truncated: {} bytes < {DYN_WIRE_HDR_SIZE}",
                    buf.len()
                ),
                detail: String::new(),
            });
        }
        let mut hr = Reader::new(&buf[..DYN_WIRE_HDR_SIZE]);
        let magic = hr.u32()?;
        let version = hr.u16()?;
        let flags = hr.u16()?;
        let nrows = hr.u32()?;
        let ngranules = hr.u32()?;
        let granule_rows = hr.u32()?;
        let blob_threshold = hr.u32()?;
        let nsubcols = hr.u32()?;
        let n_distinct_keys = hr.u32()?;
        let key_names_len = hr.u64()?;
        let str_arena_len = hr.u64()?;
        let blob_arena_len = hr.u64()?;
        let n_res_entries = hr.u64()?;
        let raw_input_bytes = hr.u64()?;
        let mixed_type_subcols = hr.u32()?;
        let blob_values = hr.u32()?;
        let expected_crc = hr.u32()?;
        let jsonb_att = hr.i16()?;
        let _pad2 = hr.u16()?;

        if magic != SIFT_DYN_MAGIC {
            return Err(SiftError::CorruptData {
                msg: format!("SEC_DYN_JSONB bad magic: 0x{magic:08x}"),
                detail: String::new(),
            });
        }
        if version != SIFT_DYN_VERSION {
            return Err(SiftError::unsupported(
                format!("SEC_DYN_JSONB unsupported version {version}"),
                "Rebuild the index with a compatible version.",
            ));
        }

        let body_wire = &buf[DYN_WIRE_HDR_SIZE..];
        let actual_crc = crc32c(body_wire);
        if actual_crc != expected_crc {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "SEC_DYN_JSONB CRC32C mismatch: expected 0x{expected_crc:08x}, got 0x{actual_crc:08x}"
                ),
                detail: String::new(),
            });
        }

        let decomp_owned = maybe_decompress(body_wire, flags, host)?;
        let src: &[u8] = decomp_owned.as_deref().unwrap_or(body_wire);

        let mut r = Reader::new(src);
        let key_names = r.bytes(key_names_len as usize)?.to_vec();
        let str_arena = r.bytes(str_arena_len as usize)?.to_vec();
        let blob_arena = r.bytes(blob_arena_len as usize)?.to_vec();

        let zones_only = (flags & SIFT_DYN_WIRE_ZONES_ONLY) != 0;
        let mut res_row_off = Vec::new();
        let mut res_entries = Vec::new();
        let mut residual_bytes = 0u64;

        if !zones_only {
            res_row_off = vec![0u64; nrows as usize + 1];
            if (flags & SIFT_DYN_WIRE_COMPACT_RES) == 0 {
                let mut prev = 0u64;
                for slot in &mut res_row_off {
                    let v = r.u64()?;
                    if v < prev || v > n_res_entries {
                        return Err(SiftError::CorruptData {
                            msg: "SEC_DYN_JSONB res_row_off out of order or out of bounds"
                                .to_owned(),
                            detail: String::new(),
                        });
                    }
                    *slot = v;
                    prev = v;
                }
            }
            let n_res = n_res_entries as usize;
            res_entries.reserve(n_res);
            for _ in 0..n_res {
                let re = DynResEntry::read_le(&mut r)?;
                validate_slice_bounds(
                    u64::from(re.key_off),
                    re.key_len,
                    key_names.len(),
                    "res key",
                )?;
                validate_payload_bounds(
                    re.tag,
                    re.val_u64,
                    re.val_len,
                    str_arena.len(),
                    blob_arena.len(),
                )?;
                residual_bytes += u64::from(re.key_len)
                    + if re.tag.is_varlen() {
                        u64::from(re.val_len)
                    } else {
                        8
                    };
                res_entries.push(re);
            }
        }

        let mut subcols = Vec::with_capacity(nsubcols as usize);
        for _ in 0..nsubcols {
            let sc = deserialize_subcol(
                &mut r,
                flags,
                zones_only,
                nrows,
                ngranules,
                key_names.len(),
                str_arena.len(),
                blob_arena.len(),
            )?;
            subcols.push(sc);
        }

        let stats = DynStats {
            nrows,
            ngranules,
            n_distinct_keys,
            n_subcols: nsubcols,
            raw_input_bytes,
            subcol_bytes: str_arena_len + blob_arena_len,
            residual_bytes,
            blob_bytes: blob_arena_len,
            mixed_type_subcols,
            blob_values,
        };

        Ok(Self {
            stats,
            granule_rows,
            blob_threshold,
            jsonb_att,
            zones_only,
            key_names,
            subcols,
            str_arena,
            blob_arena,
            res_row_off,
            res_entries,
        })
    }
}

fn serialize_subcol(raw: &mut Vec<u8>, sc: &DynSubcol, nrows: usize) {
    let mut sc_flags = 0u8;
    if sc.tags.iter().all(|&t| t == sc.dominant_tag as u8) {
        sc_flags |= SIFT_DYN_SC_UNIFORM_TAG;
    }
    if sc.dominant_tag == DynTypeTag::Int64 && nrows > 0 {
        let mut vmin = i64::MAX;
        let mut vmax = i64::MIN;
        for &v in &sc.iv {
            vmin = vmin.min(v);
            vmax = vmax.max(v);
        }
        if vmin >= i64::from(i8::MIN) && vmax <= i64::from(i8::MAX) {
            sc_flags |= SIFT_DYN_SC_INT8;
        } else if vmin >= i64::from(i32::MIN) && vmax <= i64::from(i32::MAX) {
            sc_flags |= SIFT_DYN_SC_INT32;
        }
    } else if sc.dominant_tag != DynTypeTag::Bool
        && sc.dominant_tag != DynTypeTag::Float64
        && nrows > 0
    {
        let max_off = sc.soff.iter().copied().max().unwrap_or(0);
        let max_len = sc.slen.iter().copied().max().unwrap_or(0);
        if max_off <= u64::from(u16::MAX) {
            sc_flags |= SIFT_DYN_SC_SOFF_U16;
        } else if max_off <= u64::from(u32::MAX) {
            sc_flags |= SIFT_DYN_SC_SOFF_U32;
        }
        if max_len <= u32::from(u8::MAX) {
            sc_flags |= SIFT_DYN_SC_SLEN_U8;
        } else if max_len <= u32::from(u16::MAX) {
            sc_flags |= SIFT_DYN_SC_SLEN_U16;
        }
    }

    write_wire_subcol(
        raw,
        sc.name_off,
        sc.name_len,
        sc.dominant_tag,
        sc_flags,
        sc.type_mask,
        sc.variants.len() as u32,
    );
    if (sc_flags & SIFT_DYN_SC_UNIFORM_TAG) == 0 {
        raw.extend_from_slice(&sc.tags);
    }
    match sc.dominant_tag {
        DynTypeTag::Bool => {
            for &v in &sc.iv {
                raw.push(u8::from(v != 0));
            }
        }
        DynTypeTag::Int64 => {
            if (sc_flags & SIFT_DYN_SC_INT8) != 0 {
                for &v in &sc.iv {
                    raw.push(v as i8 as u8);
                }
            } else if (sc_flags & SIFT_DYN_SC_INT32) != 0 {
                for &v in &sc.iv {
                    raw.extend_from_slice(&(v as i32).to_le_bytes());
                }
            } else {
                for &v in &sc.iv {
                    raw.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        DynTypeTag::Float64 => {
            for &v in &sc.fv {
                raw.extend_from_slice(&v.to_le_bytes());
            }
        }
        _ => {
            if (sc_flags & SIFT_DYN_SC_SOFF_U16) != 0 {
                for &o in &sc.soff {
                    raw.extend_from_slice(&(o as u16).to_le_bytes());
                }
            } else if (sc_flags & SIFT_DYN_SC_SOFF_U32) != 0 {
                for &o in &sc.soff {
                    raw.extend_from_slice(&(o as u32).to_le_bytes());
                }
            } else {
                for &o in &sc.soff {
                    raw.extend_from_slice(&o.to_le_bytes());
                }
            }
            if (sc_flags & SIFT_DYN_SC_SLEN_U8) != 0 {
                for &l in &sc.slen {
                    raw.push(l as u8);
                }
            } else if (sc_flags & SIFT_DYN_SC_SLEN_U16) != 0 {
                for &l in &sc.slen {
                    raw.extend_from_slice(&(l as u16).to_le_bytes());
                }
            } else {
                for &l in &sc.slen {
                    raw.extend_from_slice(&l.to_le_bytes());
                }
            }
        }
    }
    for vs in &sc.variants {
        vs.write_le(raw);
    }
    for z in &sc.zones {
        z.write_le(raw);
    }
}

#[allow(clippy::too_many_arguments)]
fn deserialize_subcol(
    r: &mut Reader<'_>,
    flags: u16,
    zones_only: bool,
    nrows: u32,
    ngranules: u32,
    key_names_len: usize,
    str_arena_len: usize,
    blob_arena_len: usize,
) -> Result<DynSubcol, SiftError> {
    let nr = nrows as usize;
    let ng = ngranules as usize;
    let name_off = r.u32()?;
    let name_len = r.u32()?;
    let dom_raw = r.u8()?;
    let dominant_tag = DynTypeTag::from_u8(dom_raw).ok_or_else(|| SiftError::CorruptData {
        msg: format!("invalid SEC_DYN_JSONB dominant_tag {dom_raw}"),
        detail: String::new(),
    })?;
    let sc_flags = r.u8()?;
    let type_mask = r.u16()?;
    let nvariants = r.u32()?;
    validate_slice_bounds(u64::from(name_off), name_len, key_names_len, "subcol name")?;

    if zones_only {
        let mut zones = Vec::with_capacity(ng);
        for _ in 0..ng {
            zones.push(DynZone::read_le(r)?);
        }
        return Ok(DynSubcol {
            name_off,
            name_len,
            dominant_tag,
            type_mask,
            tags: Vec::new(),
            iv: Vec::new(),
            fv: Vec::new(),
            soff: Vec::new(),
            slen: Vec::new(),
            variants: Vec::new(),
            zones,
        });
    }

    let tags = if (sc_flags & SIFT_DYN_SC_UNIFORM_TAG) != 0 {
        vec![dominant_tag as u8; nr]
    } else {
        r.bytes(nr)?.to_vec()
    };

    let mut iv = Vec::new();
    let mut fv = Vec::new();
    let mut soff = Vec::new();
    let mut slen = Vec::new();

    if dominant_tag == DynTypeTag::Bool && (flags & SIFT_DYN_WIRE_COMPACT_BOOL) != 0 {
        iv = r.bytes(nr)?.iter().map(|&b| i64::from(b != 0)).collect();
    } else if dominant_tag == DynTypeTag::Int64 && (sc_flags & SIFT_DYN_SC_INT8) != 0 {
        iv = r.bytes(nr)?.iter().map(|&b| i64::from(b as i8)).collect();
    } else if dominant_tag == DynTypeTag::Int64 && (sc_flags & SIFT_DYN_SC_INT32) != 0 {
        iv.reserve(nr);
        for _ in 0..nr {
            iv.push(i64::from(r.i32()?));
        }
    } else if dominant_tag == DynTypeTag::Int64 || dominant_tag == DynTypeTag::Bool {
        iv.reserve(nr);
        for _ in 0..nr {
            iv.push(r.i64()?);
        }
    } else if dominant_tag == DynTypeTag::Float64 {
        fv.reserve(nr);
        for _ in 0..nr {
            fv.push(r.f64()?);
        }
    } else {
        soff.reserve(nr);
        slen.reserve(nr);
        if (sc_flags & SIFT_DYN_SC_SOFF_U16) != 0 {
            for _ in 0..nr {
                soff.push(u64::from(r.u16()?));
            }
        } else if (sc_flags & SIFT_DYN_SC_SOFF_U32) != 0 {
            for _ in 0..nr {
                soff.push(u64::from(r.u32()?));
            }
        } else {
            for _ in 0..nr {
                soff.push(r.u64()?);
            }
        }
        if (sc_flags & SIFT_DYN_SC_SLEN_U8) != 0 {
            for &b in r.bytes(nr)? {
                slen.push(u32::from(b));
            }
        } else if (sc_flags & SIFT_DYN_SC_SLEN_U16) != 0 {
            for _ in 0..nr {
                slen.push(u32::from(r.u16()?));
            }
        } else {
            for _ in 0..nr {
                slen.push(r.u32()?);
            }
        }
        for row_i in 0..nr {
            if tags[row_i] == dominant_tag as u8 {
                validate_slice_bounds(soff[row_i], slen[row_i], str_arena_len, "subcol str")?;
            }
        }
    }

    let mut variants = Vec::with_capacity(nvariants as usize);
    for _ in 0..nvariants {
        let vs = DynVariantSlot::read_le(r)?;
        if vs.row >= nrows {
            return Err(SiftError::CorruptData {
                msg: format!("SEC_DYN_JSONB variant row {} >= nrows {nrows}", vs.row),
                detail: String::new(),
            });
        }
        validate_payload_bounds(
            vs.tag,
            vs.val_u64,
            vs.val_len,
            str_arena_len,
            blob_arena_len,
        )?;
        variants.push(vs);
    }

    let mut zones = Vec::with_capacity(ng);
    for _ in 0..ng {
        zones.push(DynZone::read_le(r)?);
    }

    Ok(DynSubcol {
        name_off,
        name_len,
        dominant_tag,
        type_mask,
        tags,
        iv,
        fv,
        soff,
        slen,
        variants,
        zones,
    })
}

fn maybe_compress<H: Host>(raw: Vec<u8>, flags: u16, host: Option<&H>) -> (u16, Vec<u8>) {
    if raw.len() >= SIFT_DYN_COMPRESS_MIN
        && let Some(h) = host
    {
        let mut comp_buf = vec![0u8; raw.len() + 128];
        if let Ok(clen) = h.zstd_compress(&raw, 1, &mut comp_buf)
            && clen > 0
            && clen + 8 < raw.len()
        {
            let mut framed = Vec::with_capacity(8 + clen);
            framed.extend_from_slice(&(raw.len() as u64).to_le_bytes());
            framed.extend_from_slice(&comp_buf[..clen]);
            return (flags | SIFT_DYN_WIRE_ZSTD, framed);
        }
        if let Ok(clen) = h.lz4_compress(&raw, &mut comp_buf)
            && clen > 0
            && clen + 8 < raw.len()
        {
            let mut framed = Vec::with_capacity(8 + clen);
            framed.extend_from_slice(&(raw.len() as u64).to_le_bytes());
            framed.extend_from_slice(&comp_buf[..clen]);
            return (flags | SIFT_DYN_WIRE_LZ4, framed);
        }
    }
    (flags, raw)
}

fn maybe_decompress<H: Host>(
    body_wire: &[u8],
    flags: u16,
    host: Option<&H>,
) -> Result<Option<Vec<u8>>, SiftError> {
    if (flags & (SIFT_DYN_WIRE_ZSTD | SIFT_DYN_WIRE_LZ4)) == 0 {
        return Ok(None);
    }
    if body_wire.len() < 8 {
        return Err(SiftError::CorruptData {
            msg: "SEC_DYN_JSONB compressed payload truncated before raw_len".to_owned(),
            detail: String::new(),
        });
    }
    let raw_len = u64::from_le_bytes([
        body_wire[0],
        body_wire[1],
        body_wire[2],
        body_wire[3],
        body_wire[4],
        body_wire[5],
        body_wire[6],
        body_wire[7],
    ]) as usize;
    if raw_len > PG_MAX_ALLOC_SIZE {
        return Err(SiftError::CorruptData {
            msg: format!("SEC_DYN_JSONB decompressed length {raw_len} exceeds 1 GB"),
            detail: String::new(),
        });
    }
    let Some(h) = host else {
        return Err(SiftError::unsupported(
            "compressed SEC_DYN_JSONB requires a Host with zstd/lz4 decompression",
            "Call DynPart::deserialize_with_host.",
        ));
    };
    let mut out = vec![0u8; raw_len];
    if raw_len > 0 {
        if (flags & SIFT_DYN_WIRE_ZSTD) != 0 {
            h.zstd_decompress(&body_wire[8..], &mut out)?;
        } else {
            h.lz4_decompress(&body_wire[8..], &mut out)?;
        }
    }
    Ok(Some(out))
}

fn validate_slice_bounds(
    off: u64,
    len: u32,
    arena_len: usize,
    what: &str,
) -> Result<(), SiftError> {
    let end = off
        .checked_add(u64::from(len))
        .ok_or_else(|| SiftError::CorruptData {
            msg: format!("SEC_DYN_JSONB {what} offset overflow"),
            detail: String::new(),
        })?;
    if end > arena_len as u64 {
        return Err(SiftError::CorruptData {
            msg: format!("SEC_DYN_JSONB {what} slice {off}..{end} exceeds arena {arena_len}"),
            detail: String::new(),
        });
    }
    Ok(())
}

fn validate_payload_bounds(
    tag: DynTypeTag,
    val_u64: u64,
    val_len: u32,
    str_len: usize,
    blob_len: usize,
) -> Result<(), SiftError> {
    if tag == DynTypeTag::Blob {
        validate_slice_bounds(val_u64, val_len, blob_len, "blob")
    } else if tag.is_varlen() {
        validate_slice_bounds(val_u64, val_len, str_len, "str")
    } else {
        Ok(())
    }
}

fn write_wire_subcol(
    out: &mut Vec<u8>,
    name_off: u32,
    name_len: u32,
    dominant_tag: DynTypeTag,
    sc_flags: u8,
    type_mask: u16,
    nvariants: u32,
) {
    out.extend_from_slice(&name_off.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.push(dominant_tag as u8);
    out.push(sc_flags);
    out.extend_from_slice(&type_mask.to_le_bytes());
    out.extend_from_slice(&nvariants.to_le_bytes());
}

pub(crate) struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(src: &'a [u8]) -> Self {
        Self { src, pos: 0 }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], SiftError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| SiftError::CorruptData {
                msg: "SEC_DYN_JSONB reader offset overflow".to_owned(),
                detail: String::new(),
            })?;
        let slice = self
            .src
            .get(self.pos..end)
            .ok_or_else(|| SiftError::CorruptData {
                msg: format!(
                    "SEC_DYN_JSONB truncated: need {n} bytes at {}, len {}",
                    self.pos,
                    self.src.len()
                ),
                detail: String::new(),
            })?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, SiftError> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, SiftError> {
        let b = self.bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn i16(&mut self) -> Result<i16, SiftError> {
        let b = self.bytes(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, SiftError> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self) -> Result<i32, SiftError> {
        let b = self.bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, SiftError> {
        let b = self.bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn i64(&mut self) -> Result<i64, SiftError> {
        let b = self.bytes(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn f64(&mut self) -> Result<f64, SiftError> {
        Ok(f64::from_bits(self.u64()?))
    }
}

struct NoHost;

impl Host for NoHost {
    fn interrupt_pending(&self) -> bool {
        false
    }
    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        Ok(())
    }
    fn mem_pressure(
        &self,
        _: Option<sift_host::TrackerHandle>,
        _: bool,
    ) -> sift_alloc::MemPressure {
        sift_alloc::MemPressure::Ok
    }
    fn mem_budget_bytes(&self, _: sift_alloc::BudgetClass, _: i32, _: i32) -> usize {
        0
    }
    fn pin_heap(&self) {}
    fn read_page(
        &self,
        _: sift_host::RelHandle,
        _: u32,
        _: &mut [u8; sift_abi::SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        Err(SiftError::unsupported("NoHost", "NoHost"))
    }
    fn hash_bytes_ext(&self, _: &[u8], _: u64) -> u64 {
        0
    }
    fn hash_u32_ext(&self, _: u32, _: u64) -> u64 {
        0
    }
    fn lz4_compress(&self, _: &[u8], _: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported("NoHost", "NoHost"))
    }
    fn lz4_decompress(&self, _: &[u8], _: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported("NoHost", "NoHost"))
    }
    fn zstd_compress(&self, _: &[u8], _: i32, _: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported("NoHost", "NoHost"))
    }
    fn zstd_decompress(&self, _: &[u8], _: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported("NoHost", "NoHost"))
    }
    fn log(&self, _: u8, _: &str) {}
}
