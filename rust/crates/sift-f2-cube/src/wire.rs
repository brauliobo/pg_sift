//! On-disk wire codecs for `SiftScopeCubeAcc`, `SiftScopeCubeHeader`,
//! `SiftScopeMetaHeader`, `SiftScopeL1Node`, `SiftScopeL2Root`, section directory,
//! trailer, 128-measure `SiftMeasMask` varint framing, and extrema counts / top-2
//! matching `src/col/f2/cube/{wire.h,record.h,cubewire.c,extrema_wire.h}`.

use sift_f2_wire::meas_mask::{
    SIFT_SCOPE_MEAS_CAP, SiftMeasMask, put_varint_vec, unzigzag, zigzag,
};
use sift_host::{Host, SiftError};

use crate::le;
use crate::lz4;
use crate::opt_stream::{
    OptStreamSources, OptWriters, decode_dim_sparse, decode_dset_frame, decode_group_frame,
    decode_one_dset, dset_present_mask, encode_dim_sparse, encode_dset_frame, encode_group_frame,
    encode_one_dset, group_present_mask,
};
use crate::shape::{
    SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SLA_BINS,
    SIFT_SLA_FLOAT, SiftScopeCubeAcc, SiftScopeLeafAgg, SiftScopeNeedMask, SiftScopeShape,
    USECS_PER_DAY,
};

pub const SIFT_SCUBE_LZ4: u16 = 1 << 0;
pub const SIFT_SCUBE_HAS_DSETS: u16 = 1 << 1;
pub const SIFT_SCUBE_HAS_ROLLUP: u16 = 1 << 2;
pub const SIFT_SCUBE_MINMAX: u16 = 1 << 3;
pub const SIFT_SCUBE_SPARSE_DIM: u16 = 1 << 4;
pub const SIFT_SCUBE_DIM_BINS: u16 = 1 << 5;
pub const SIFT_SCUBE_NULL_LEAVES: u16 = 1 << 6;
pub const SIFT_SCUBE_COLUMNS: u16 = 1 << 7;
pub const SIFT_SCUBE_DSET_FRAME: u16 = 1 << 8;
pub const SIFT_SCUBE_EXTERNAL_DSETS: u16 = 1 << 9;
pub const SIFT_SCUBE_EXTERNAL_GROUPS: u16 = 1 << 10;
pub const SIFT_SCUBE_EXTREMA_COUNTS: u16 = 1 << 11;
pub const SIFT_SCUBE_FLOAT_BITS: u16 = 1 << 12;
pub const SIFT_SCUBE_COMPACT: u16 = 1 << 13;
pub const SIFT_SCUBE_EXTREMA_TOP2: u16 = 1 << 14;
pub const SIFT_SCUBE_KNOWN: u16 = SIFT_SCUBE_LZ4
    | SIFT_SCUBE_HAS_DSETS
    | SIFT_SCUBE_HAS_ROLLUP
    | SIFT_SCUBE_MINMAX
    | SIFT_SCUBE_SPARSE_DIM
    | SIFT_SCUBE_DIM_BINS
    | SIFT_SCUBE_NULL_LEAVES
    | SIFT_SCUBE_COLUMNS
    | SIFT_SCUBE_DSET_FRAME
    | SIFT_SCUBE_EXTERNAL_DSETS
    | SIFT_SCUBE_EXTERNAL_GROUPS
    | SIFT_SCUBE_EXTREMA_COUNTS
    | SIFT_SCUBE_FLOAT_BITS
    | SIFT_SCUBE_COMPACT
    | SIFT_SCUBE_EXTREMA_TOP2;

pub const SIFT_SCUBE_LZ4_MIN: usize = 256;
pub const SIFT_EXT_WIRE_COUNTS: u8 = 1;
pub const SIFT_EXT_WIRE_TOP2: u8 = 2;
pub const SIFT_EXT_WIRE_TOP2_FULL: u8 = 4;
pub const SIFT_EXT_TOP2_MIN_ROWS: u32 = 128;

pub(crate) use crate::extrema_wire::{
    cube_has_exact_counts, cube_has_ext_top2, get_leaf_ext_counts, get_leaf_ext_top2,
    get_time_counts, get_top2_pack, put_leaf_ext_counts, put_leaf_ext_top2, put_time_counts,
    put_top2_pack,
};
pub use crate::extrema_wire::{ext_top2_min_rows, ext_wire_mode};
pub use crate::wire_cur::{
    CUBE_HEADER_SIZE, L1_NODE_SIZE, L2_ROOT_SIZE, META_HEADER_SIZE, SEC_ENTRY_SIZE,
    SiftScopeCubeHeader, SiftScopeSecEntry, SiftScopeTrailer, TRAILER_SIZE, WireCur, put_var128,
    unzig128, zig128,
};

// ---------------------------------------------------------------------------
// Cube encode & decode (`cubewire.c`)
// ---------------------------------------------------------------------------

fn put_time_compact(out: &mut Vec<u8>, a: &SiftScopeCubeAcc) {
    if !a.has_time {
        out.push(0);
        return;
    }
    if a.time_min % USECS_PER_DAY == 0
        && a.time_max % USECS_PER_DAY == 0
        && a.time_max >= a.time_min
    {
        let d0 = a.time_min / USECS_PER_DAY;
        let d1 = a.time_max / USECS_PER_DAY;
        out.push(1);
        put_varint_vec(out, zigzag(d0));
        put_varint_vec(out, (d1 - d0) as u64);
        return;
    }
    out.push(2);
    out.extend_from_slice(&a.time_min.to_le_bytes());
    out.extend_from_slice(&a.time_max.to_le_bytes());
}

fn get_time_compact(c: &mut WireCur<'_>) -> (bool, i64, i64) {
    let tag = c.get_u8();
    if c.is_bad() {
        return (false, 0, 0);
    }
    match tag {
        0 => (false, 0, 0),
        1 => {
            let d0 = unzigzag(c.get_var());
            let span = c.get_var();
            if c.is_bad() || span > i64::MAX as u64 {
                c.mark_bad();
                return (false, 0, 0);
            }
            let Some(t0) = d0.checked_mul(USECS_PER_DAY) else {
                c.mark_bad();
                return (false, 0, 0);
            };
            let Some(d1) = d0.checked_add(span as i64) else {
                c.mark_bad();
                return (false, 0, 0);
            };
            let Some(t1) = d1.checked_mul(USECS_PER_DAY) else {
                c.mark_bad();
                return (false, 0, 0);
            };
            (true, t0, t1)
        }
        2 => {
            let tmin = c.get_i64_le();
            let tmax = c.get_i64_le();
            (true, tmin, tmax)
        }
        _ => {
            c.mark_bad();
            (false, 0, 0)
        }
    }
}

fn put_null_leaves(out: &mut Vec<u8>, a: &SiftScopeCubeAcc) -> SiftMeasMask {
    let nmeas = u32::from(a.shape.nmeas);
    let mut nulls = SiftMeasMask::ZERO;
    let mut floats = SiftMeasMask::ZERO;
    let mut bins = SiftMeasMask::ZERO;
    for (m, l) in a.leaf.iter().enumerate() {
        if l.nnull != a.row_count || (l.zflags & !(SIFT_SLA_FLOAT | SIFT_SLA_BINS)) != 0 {
            continue;
        }
        nulls.set(m as u32);
        if (l.zflags & SIFT_SLA_FLOAT) != 0 {
            floats.set(m as u32);
        }
        if (l.zflags & SIFT_SLA_BINS) != 0 {
            bins.set(m as u32);
        }
    }
    let header_cost = nulls.wire_len(nmeas) + floats.wire_len(nmeas) + bins.wire_len(nmeas);
    let saved = 5 * (nulls.popcount() as usize)
        + 8 * (floats.popcount() as usize)
        + 5 * (bins.popcount() as usize);
    if !nulls.any() || header_cost >= saved {
        return SiftMeasMask::ZERO;
    }
    nulls.encode_wire(nmeas, out);
    floats.encode_wire(nmeas, out);
    bins.encode_wire(nmeas, out);
    nulls
}

fn get_null_leaves(
    c: &mut WireCur<'_>,
    h: &SiftScopeCubeHeader,
    shape: &mut SiftScopeShape,
) -> SiftMeasMask {
    if (h.flags & SIFT_SCUBE_NULL_LEAVES) == 0 {
        return SiftMeasMask::ZERO;
    }
    let nmeas = u32::from(h.nleaf_aggs);
    let nulls = c.get_mm(nmeas);
    let floats = c.get_mm(nmeas);
    let bins = c.get_mm(nmeas);
    if !nulls.any()
        || nulls.andnot(SiftMeasMask::low_bits(nmeas)).any()
        || (floats | bins).andnot(nulls).any()
    {
        c.mark_bad();
    }
    shape.float_meas = floats;
    shape.bin_meas = bins;
    nulls
}

#[allow(clippy::too_many_arguments)]
pub fn encode_leaf_body(
    out: &mut Vec<u8>,
    zflags: u16,
    nnull: u64,
    min: i64,
    max: i64,
    sum: i128,
    sum_f: f64,
    bin_n: &[u64; 5],
) {
    out.push(zflags as u8);
    put_varint_vec(out, nnull);
    if (zflags & SIFT_SLA_FLOAT) != 0 {
        out.extend_from_slice(&min.to_le_bytes());
        out.extend_from_slice(&max.to_le_bytes());
    } else {
        put_varint_vec(out, zigzag(min));
        put_varint_vec(out, zigzag(max));
    }
    put_var128(out, zig128(sum));
    if (zflags & SIFT_SLA_FLOAT) != 0 {
        out.extend_from_slice(&sum_f.to_le_bytes());
    }
    if (zflags & SIFT_SLA_BINS) != 0 {
        for &bn in bin_n {
            put_varint_vec(out, bn);
        }
    }
}

fn put_payload_tail(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAcc,
    wire_bin_meas: SiftMeasMask,
    ext_groups: bool,
    ext_mode: u8,
) {
    if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 {
        put_leaf_ext_counts(out, a);
    }
    if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 {
        put_leaf_ext_top2(out, a, ext_top2_min_rows(ext_mode));
    }
    if !ext_groups {
        for i in 0..(usize::from(a.shape.ndims) + usize::from(a.shape.nrollups)) {
            encode_dim_sparse(out, a, i, wire_bin_meas, true, ext_mode);
        }
    }
    if a.shape.ndsets > 0 {
        out.push(a.shape.ndsets);
    }
}

fn put_payload(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAcc,
    wire_bin_meas: SiftMeasMask,
    ext_groups: bool,
    ext_mode: u8,
    compact_time: bool,
) -> bool {
    if compact_time {
        put_time_compact(out, a);
    } else {
        out.push(u8::from(a.has_time));
        out.extend_from_slice(&a.time_min.to_le_bytes());
        out.extend_from_slice(&a.time_max.to_le_bytes());
    }
    if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 {
        put_time_counts(out, a);
    }
    let nulls = put_null_leaves(out, a);
    for (m, l) in a.leaf.iter().enumerate() {
        if nulls.test(m as u32) {
            continue;
        }
        encode_leaf_body(
            out, l.zflags, l.nnull, l.min, l.max, l.sum, l.sum_f, &l.bin_n,
        );
    }
    put_payload_tail(out, a, wire_bin_meas, ext_groups, ext_mode);
    nulls.any()
}

/// Serializes a cube inline (`opt = None`) matching `sift_scube_write`.
pub fn encode_cube(
    a: &SiftScopeCubeAcc,
    host: Option<&dyn Host>,
    out: &mut Vec<u8>,
) -> Result<(), SiftError> {
    encode_cube_ex(a, None, 2, host, out)
}

/// Full cube serializer matching `sift_scube_write_ex` (inline, compact header,
/// LZ4 body compression, and optional external `OptWriters`).
pub fn encode_cube_ex(
    a: &SiftScopeCubeAcc,
    opt: Option<&mut OptWriters>,
    top2_min_rows: u32,
    host: Option<&dyn Host>,
    out: &mut Vec<u8>,
) -> Result<(), SiftError> {
    if a.partial {
        return Err(SiftError::Invariant {
            msg: "scope cube: refusing to serialize partially loaded cube".to_owned(),
        });
    }
    a.shape.validate()?;
    let ext_dsets = opt.is_some() && a.shape.ndsets > 0;
    let ext_groups = opt.is_some() && (a.shape.ndims > 0 || a.shape.nrollups > 0);
    let ext_counts = cube_has_exact_counts(a);
    let ext_top2 = ext_counts && cube_has_ext_top2(a, top2_min_rows);
    let ext_mode = (if ext_counts { SIFT_EXT_WIRE_COUNTS } else { 0 })
        | (if ext_top2 {
            SIFT_EXT_WIRE_TOP2
                | if top2_min_rows <= 2 {
                    SIFT_EXT_WIRE_TOP2_FULL
                } else {
                    0
                }
        } else {
            0
        });

    let mut wire_bin_meas = SiftMeasMask::ZERO;
    if a.shape.dim_bins && (a.shape.ndims > 0 || a.shape.nrollups > 0) {
        for (m, l) in a.leaf.iter().enumerate() {
            if a.shape.bin_meas.test(m as u32) && (l.zflags & SIFT_SLA_BINS) != 0 {
                wire_bin_meas.set(m as u32);
            }
        }
    }

    let mut raw = Vec::new();
    let has_nulls = put_payload(&mut raw, a, wire_bin_meas, ext_groups, ext_mode, false);
    let mut flags = SIFT_SCUBE_FLOAT_BITS
        | if has_nulls { SIFT_SCUBE_NULL_LEAVES } else { 0 }
        | if a.shape.minmax { SIFT_SCUBE_MINMAX } else { 0 }
        | if a.shape.ndsets > 0 {
            SIFT_SCUBE_HAS_DSETS
                | if ext_dsets {
                    SIFT_SCUBE_EXTERNAL_DSETS
                } else {
                    SIFT_SCUBE_DSET_FRAME
                }
        } else {
            0
        }
        | if a.shape.nrollups > 0 {
            SIFT_SCUBE_HAS_ROLLUP
        } else {
            0
        }
        | if ext_groups {
            SIFT_SCUBE_EXTERNAL_GROUPS
        } else if a.shape.ndims > 0 || a.shape.nrollups > 0 {
            SIFT_SCUBE_SPARSE_DIM | SIFT_SCUBE_COLUMNS
        } else {
            0
        }
        | if !ext_groups && wire_bin_meas.any() {
            SIFT_SCUBE_DIM_BINS
        } else {
            0
        }
        | if ext_counts {
            SIFT_SCUBE_EXTREMA_COUNTS
        } else {
            0
        }
        | if ext_top2 { SIFT_SCUBE_EXTREMA_TOP2 } else { 0 };

    let packed = if CUBE_HEADER_SIZE + raw.len() >= SIFT_SCUBE_LZ4_MIN {
        host.and_then(|h| lz4::try_compress(h, &raw))
    } else {
        None
    };
    let (body, comp_len) = if let Some(ref p) = packed {
        flags |= SIFT_SCUBE_LZ4;
        (p.as_slice(), p.len())
    } else {
        (raw.as_slice(), raw.len())
    };

    let mut wrote_compact = false;
    if opt.is_some()
        && (flags & SIFT_SCUBE_LZ4) == 0
        && a.shape.nmeas <= u16::from(u8::MAX)
        && a.shape.ndims <= 15
        && a.shape.nrollups <= 15
    {
        let mut craw = Vec::new();
        let cnulls = put_payload(&mut craw, a, wire_bin_meas, ext_groups, ext_mode, true);
        let cflags = if cnulls {
            flags | SIFT_SCUBE_COMPACT | SIFT_SCUBE_NULL_LEAVES
        } else {
            (flags | SIFT_SCUBE_COMPACT) & !SIFT_SCUBE_NULL_LEAVES
        };
        let mut chdr = Vec::new();
        chdr.extend_from_slice(&cflags.to_le_bytes());
        chdr.push(a.shape.nmeas as u8);
        chdr.push(((a.shape.ndims as u8) << 4) | a.shape.nrollups);
        put_varint_vec(&mut chdr, a.row_count);
        if (cflags
            & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
            != 0
        {
            put_varint_vec(&mut chdr, craw.len() as u64);
        }
        if chdr.len() + craw.len() < CUBE_HEADER_SIZE + comp_len {
            out.extend_from_slice(&chdr);
            out.extend_from_slice(&craw);
            wrote_compact = true;
        }
    }

    if !wrote_compact {
        let h = SiftScopeCubeHeader {
            flags,
            nleaf_aggs: a.shape.nmeas,
            ndims: a.shape.ndims,
            nrollups: u16::from(a.shape.nrollups),
            raw_len: raw.len() as u32,
            comp_len: comp_len as u32,
            row_count: a.row_count,
        };
        h.encode(out);
        out.extend_from_slice(body);
    }

    if ext_dsets || ext_groups {
        let dmask = if ext_dsets { dset_present_mask(a) } else { 0 };
        let gmask = if ext_groups { group_present_mask(a) } else { 0 };
        out.push(dmask);
        out.extend_from_slice(&gmask.to_le_bytes());
        if let Some(w) = opt {
            if ext_dsets && dmask != 0 {
                let mut f = Vec::new();
                encode_dset_frame(&mut f, a, dmask);
                let ord = w.dset.append(&f, host)?;
                put_varint_vec(out, u64::from(ord));
            }
            if ext_groups && gmask != 0 {
                let mut f = Vec::new();
                encode_group_frame(&mut f, a, gmask, wire_bin_meas, ext_mode);
                let ord = w.group.append(&f, host)?;
                put_varint_vec(out, u64::from(ord));
            }
        }
    } else if a.shape.ndsets > 0 {
        for d in 0..usize::from(a.shape.ndsets) {
            encode_one_dset(out, a, d);
        }
    }
    Ok(())
}

/// Decodes a cube header (standard 24 B or compact varint header), returning `(header, header_len)`.
pub fn decode_cube_header(bytes: &[u8]) -> Result<(SiftScopeCubeHeader, usize), SiftError> {
    if bytes.len() < 2 {
        return Err(SiftError::corrupt_data("truncated cube flags"));
    }
    let flags = le::u16_at(bytes, 0);
    let (h, hlen) = if (flags & SIFT_SCUBE_COMPACT) != 0 {
        if (flags & !SIFT_SCUBE_KNOWN) != 0 || (flags & SIFT_SCUBE_LZ4) != 0 {
            return Err(SiftError::corrupt_data("invalid compact cube flags"));
        }
        let mut c = WireCur::new(&bytes[2..]);
        let nleaf_aggs = u16::from(c.get_u8());
        let dr = c.get_u8();
        let ndims = u16::from(dr >> 4);
        let nrollups = u16::from(dr & 0x0F);
        let row_count = c.get_var();
        let has_tail = (flags
            & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
            != 0;
        let cl = if has_tail { c.get_var() } else { 0 };
        if c.is_bad() {
            return Err(SiftError::corrupt_data("truncated compact cube header"));
        }
        let hlen = 2 + c.pos();
        let body_len = if has_tail {
            cl
        } else {
            (bytes.len() - hlen) as u64
        };
        if body_len > u64::from(u32::MAX) {
            return Err(SiftError::corrupt_data("compact cube body length overflow"));
        }
        (
            SiftScopeCubeHeader {
                flags,
                nleaf_aggs,
                ndims,
                nrollups,
                raw_len: body_len as u32,
                comp_len: body_len as u32,
                row_count,
            },
            hlen,
        )
    } else {
        (SiftScopeCubeHeader::decode(bytes)?, CUBE_HEADER_SIZE)
    };

    if (h.flags & !SIFT_SCUBE_KNOWN) != 0
        || u32::from(h.nleaf_aggs) > SIFT_SCOPE_MEAS_CAP
        || usize::from(h.ndims) > SIFT_SCOPE_DIMS_CAP
        || usize::from(h.nrollups) > SIFT_SCOPE_ROLLUPS_CAP
        || ((h.flags & SIFT_SCUBE_HAS_ROLLUP) != 0) != (h.nrollups > 0)
    {
        return Err(SiftError::corrupt_data(
            "cube header counts or flags out of range",
        ));
    }
    if (h.flags & SIFT_SCUBE_DSET_FRAME) != 0 && (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 {
        return Err(SiftError::corrupt_data(
            "cube sets both inline and external dsets",
        ));
    }
    if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && (h.flags & SIFT_SCUBE_HAS_DSETS) == 0 {
        return Err(SiftError::corrupt_data(
            "cube has EXTERNAL_DSETS without HAS_DSETS",
        ));
    }
    if (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && h.ndims == 0 && h.nrollups == 0 {
        return Err(SiftError::corrupt_data(
            "cube has EXTERNAL_GROUPS without dims/rollups",
        ));
    }
    let tail_present = (h.flags
        & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
        != 0;
    let rem = bytes.len().saturating_sub(hlen);
    if tail_present {
        if (h.comp_len as usize) >= rem {
            return Err(SiftError::corrupt_data("cube missing external/dset tail"));
        }
    } else if (h.comp_len as usize) != rem {
        return Err(SiftError::corrupt_data("cube body length mismatch"));
    }
    Ok((h, hlen))
}

/// Decodes an inline cube (`OptStreamSources = None`) matching `sift_scube_read`.
pub fn decode_cube(bytes: &[u8], host: Option<&dyn Host>) -> Result<SiftScopeCubeAcc, SiftError> {
    decode_cube_ext(bytes, SiftScopeNeedMask::ALL, None, host)
}

/// Full cube decoder matching `sift_scube_read_ext` (supports standard/compact
/// headers, LZ4, inline & external dsets/groups).
pub fn decode_cube_ext(
    bytes: &[u8],
    need: SiftScopeNeedMask,
    mut opt_src: Option<&mut OptStreamSources<'_>>,
    host: Option<&dyn Host>,
) -> Result<SiftScopeCubeAcc, SiftError> {
    let (h, hlen) = decode_cube_header(bytes)?;
    let body_end = hlen + h.comp_len as usize;
    let body_bytes = &bytes[hlen..body_end];
    let tail_bytes = &bytes[body_end..];

    let raw_owned;
    let payload: &[u8] = if (h.flags & SIFT_SCUBE_LZ4) == 0 {
        if h.comp_len != h.raw_len {
            return Err(SiftError::corrupt_data(
                "uncompressed cube comp_len != raw_len",
            ));
        }
        body_bytes
    } else {
        if h.comp_len == 0 || h.comp_len >= h.raw_len || (h.raw_len / 255) > h.comp_len {
            return Err(SiftError::corrupt_data("invalid LZ4 cube header lengths"));
        }
        let h_impl = host.ok_or_else(|| {
            SiftError::unsupported(
                "LZ4-compressed scope cube requires Host decompression",
                "Pass a Host supporting LZ4.",
            )
        })?;
        let mut raw = vec![0u8; h.raw_len as usize];
        lz4::decompress_exact(h_impl, body_bytes, &mut raw)?;
        raw_owned = raw;
        &raw_owned
    };

    let want_d = need.want_dset_mask();
    let mut acc = decode_payload(payload, &h, want_d, need.dim_bins)?;

    if (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0 {
        let mut tc = WireCur::new(tail_bytes);
        let dmask = tc.get_u8();
        let gmask = tc.get_u16_le();
        let dord = if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
            tc.get_var() as u32
        } else {
            0
        };
        let gord = if (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
            tc.get_var() as u32
        } else {
            0
        };
        if tc.is_bad() || !tc.at_end() {
            return Err(SiftError::corrupt_data(
                "malformed external opt-stream tail",
            ));
        }
        let decode_ext = |acc: &mut SiftScopeCubeAcc,
                          opt_src: &mut Option<&mut OptStreamSources<'_>>,
                          mask: u16,
                          want: u16,
                          missing_err: &str,
                          read_and_decode: &mut dyn FnMut(
            &mut OptStreamSources<'_>,
            &mut SiftScopeCubeAcc,
        ) -> Result<(), SiftError>|
         -> Result<(), SiftError> {
            if (mask & want) == 0 {
                acc.partial = true;
                return Ok(());
            }
            let src = opt_src
                .as_mut()
                .ok_or_else(|| SiftError::corrupt_data(missing_err))?;
            read_and_decode(src, acc)?;
            if (mask & !want) != 0 {
                acc.partial = true;
            }
            Ok(())
        };
        if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
            decode_ext(
                &mut acc,
                &mut opt_src,
                u16::from(dmask),
                u16::from(want_d),
                "external dset frame referenced without OptStreamSources",
                &mut |src, acc| {
                    let frame = src.read_dset_frame(dord, host)?;
                    decode_dset_frame(&frame, acc, dmask, want_d)
                },
            )?;
        }
        if (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
            let want_g = need.want_group_mask(acc.shape.ndims, acc.shape.nrollups);
            decode_ext(
                &mut acc,
                &mut opt_src,
                gmask,
                want_g,
                "external group frame referenced without OptStreamSources",
                &mut |src, acc| {
                    let frame = src.read_group_frame(gord, host)?;
                    decode_group_frame(
                        &frame,
                        acc,
                        gmask,
                        want_g,
                        need.dim_bins,
                        ext_wire_mode(h.flags),
                    )
                },
            )?;
        }
    } else if (h.flags & SIFT_SCUBE_DSET_FRAME) != 0 {
        if want_d != 0 {
            let mut tc = WireCur::new(tail_bytes);
            let signed64 = (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0;
            for d in 0..usize::from(acc.shape.ndsets) {
                decode_one_dset(&mut tc, &mut acc, d, signed64)?;
            }
            if tc.is_bad() || !tc.at_end() {
                return Err(SiftError::corrupt_data(
                    "trailing bytes in inline dset frame",
                ));
            }
        } else {
            acc.partial = true;
        }
    }
    Ok(acc)
}

fn decode_payload(
    payload: &[u8],
    h: &SiftScopeCubeHeader,
    want_dsets: u8,
    want_dim_bins: bool,
) -> Result<SiftScopeCubeAcc, SiftError> {
    let wire_dim_bins = (h.flags & SIFT_SCUBE_DIM_BINS) != 0;
    let float_bits = (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0;
    let ext_groups = (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0;
    let ext_dsets = (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0;
    let inline_dsets = (h.flags & SIFT_SCUBE_HAS_DSETS) != 0
        && !ext_dsets
        && (h.flags & SIFT_SCUBE_DSET_FRAME) == 0;

    let mut shape = SiftScopeShape {
        nmeas: h.nleaf_aggs,
        ndims: h.ndims,
        nrollups: h.nrollups as u8,
        minmax: (h.flags & SIFT_SCUBE_MINMAX) != 0,
        ..SiftScopeShape::default()
    };
    let mut c = WireCur::new(payload);
    let (has_time, time_min, time_max) = if (h.flags & SIFT_SCUBE_COMPACT) != 0 {
        get_time_compact(&mut c)
    } else {
        let ht = c.get_u8() != 0;
        let t0 = c.get_i64_le();
        let t1 = c.get_i64_le();
        (ht, t0, t1)
    };
    let mut acc = SiftScopeCubeAcc {
        shape,
        row_count: h.row_count,
        time_min,
        time_max,
        time_nn: 0,
        time_min_cnt: 0,
        time_max_cnt: 0,
        has_time,
        partial: false,
        leaf: vec![SiftScopeLeafAgg::default(); usize::from(h.nleaf_aggs)],
        dims: (0..usize::from(h.ndims))
            .map(|_| crate::shape::SiftScopeDim {
                nk: 1,
                ..Default::default()
            })
            .collect(),
        rollups: (0..usize::from(h.nrollups))
            .map(|_| crate::shape::SiftScopeDim::default())
            .collect(),
        dsets: Vec::new(),
    };
    if (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
        get_time_counts(&mut c, &mut acc);
    }
    let nulls = get_null_leaves(&mut c, h, &mut acc.shape);
    for m in 0..usize::from(h.nleaf_aggs) {
        if c.is_bad() {
            break;
        }
        if nulls.test(m as u32) {
            acc.leaf[m].zflags = acc.shape.leaf_flags(m as u32);
            acc.leaf[m].nnull = h.row_count;
            continue;
        }
        let zflags = u16::from(c.get_u8());
        let nnull = c.get_var();
        let (min, max) = if float_bits && (zflags & SIFT_SLA_FLOAT) != 0 {
            (c.get_i64_le(), c.get_i64_le())
        } else {
            (unzigzag(c.get_var()), unzigzag(c.get_var()))
        };
        let sum = unzig128(c.get_var128());
        let sum_f = if (zflags & SIFT_SLA_FLOAT) != 0 {
            acc.shape.float_meas.set(m as u32);
            c.get_f64_le()
        } else {
            0.0
        };
        let mut bin_n = [0u64; 5];
        if (zflags & SIFT_SLA_BINS) != 0 {
            acc.shape.bin_meas.set(m as u32);
            for slot in &mut bin_n {
                *slot = c.get_var();
            }
        }
        acc.leaf[m] = SiftScopeLeafAgg {
            sum,
            sumsq: 0,
            nnull,
            min,
            max,
            sum_f,
            bin_n,
            min_cnt: 0,
            max_cnt: 0,
            min2_pack: 0,
            max2_pack: 0,
            zflags,
        };
    }
    if !c.is_bad() && (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
        get_leaf_ext_counts(&mut c, &mut acc);
    }
    if !c.is_bad() && (h.flags & SIFT_SCUBE_EXTREMA_TOP2) != 0 {
        get_leaf_ext_top2(&mut c, &mut acc);
    }
    if wire_dim_bins && !acc.shape.bin_meas.any() {
        c.mark_bad();
    }
    acc.shape.dim_bins = wire_dim_bins && want_dim_bins && acc.shape.bin_meas.any();
    shape = acc.shape;
    let _ = shape;

    if !ext_groups {
        let total = usize::from(h.ndims) + usize::from(h.nrollups);
        for i in 0..total {
            if c.is_bad() {
                break;
            }
            decode_dim_sparse(
                &mut c,
                &mut acc,
                i,
                wire_dim_bins,
                float_bits,
                ext_wire_mode(h.flags),
            );
        }
    }
    if !c.is_bad() && (h.flags & SIFT_SCUBE_HAS_DSETS) != 0 {
        let ndsets = c.get_u8();
        if ndsets == 0 || usize::from(ndsets) > SIFT_SCOPE_DSETS_CAP {
            c.mark_bad();
        } else {
            acc.shape.ndsets = ndsets;
            acc.dsets = (0..usize::from(ndsets))
                .map(|_| crate::shape::SiftScopeDSet::default())
                .collect();
            if inline_dsets {
                if want_dsets != 0 {
                    for d in 0..usize::from(ndsets) {
                        if decode_one_dset(&mut c, &mut acc, d, float_bits).is_err() {
                            c.mark_bad();
                            break;
                        }
                    }
                } else {
                    acc.partial = true;
                }
            }
        }
    }
    if c.is_bad() || ((!inline_dsets || want_dsets != 0) && !c.at_end()) {
        return Err(SiftError::corrupt_data("malformed scope cube payload"));
    }
    Ok(acc)
}
