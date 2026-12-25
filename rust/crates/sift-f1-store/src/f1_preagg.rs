#![forbid(unsafe_code)]

//! Format 1 pre-aggregates (`COLP` versions `1..=8`), exact 128-bit leaf sums,
//! mini-cubes, element & row rollups (`PAGG_MEASLEN`), and auxiliary summaries
//! (`COLT`, `COLR`, `COLH` via `sift-sketches`, `KTAB`).
//!
//! Mirrors `src/col/f1/preagg/{preagg.h,preagg.c,cube.c,rollup.c,int.h}` and
//! `src/col/f1/seg/int.h`.

use sift_abi::align::align8;
use sift_abi::varint::put_varint;
use sift_host::SiftError;
use sift_sketches::{Hll, Sbbf};

use crate::enc::{
    ColStore, SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_HLL, SIFT_COL_FORMAT_KTAB,
    SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS, SIFT_COL_FORMAT_SUPER, SIFT_COL_FORMAT_TAGS,
};
use crate::wire::{WireCursor, corrupt_data, put_zigzag_i64, put_zigzag_i128};

pub const PAGG_MAGIC: u32 = 0x504C_4F43;
pub const SETS_MAGIC: u32 = 0x544C_4F43;
pub const RUNS_MAGIC: u32 = 0x524C_4F43;
pub const HLL_MAGIC: u32 = 0x484C_4F43;

pub const SIFT_CAGG_SUMSQ_OVF: u32 = 0x01;
pub const SIFT_CAGG_LOOSE: u32 = 0x04;

pub const PAGG_NULLGROUP: u8 = 0x01;
pub const PAGG_MINMAX: u8 = 0x02;
pub const PAGG_MEASLEN: u8 = 0x80;

pub const SIFT_PAGG_MAX_DIMS: usize = 16;
pub const SIFT_PAGG_MAX_RDIMS: usize = 6;
pub const SIFT_PAGG_MAX_MEAS: usize = 8;
pub const SIFT_PAGG_CAL: u32 = 128;
pub const SIFT_CAL_DAY: u8 = 1;
pub const SIFT_CAL_MONTH: u8 = 2;
pub const SIFT_CAL_YEAR: u8 = 3;

pub const SETS_EXACT: u32 = 0x01;
pub const SETS_BLOOM: u32 = 0x02;
pub const SETS_PRES: u32 = 0x04;
pub const RUNS_ORD: u32 = 0x01;
pub const RUNS_IDENT: u32 = 0x02;
pub const HLL_LIST: u32 = 0x01;
pub const HLL_DENSE: u32 = 0x02;

/// Maps a Format 1 column minor to its `COLP` header directory version (`1..=8`).
#[inline]
pub const fn pagg_version_for_minor(minor: u8) -> u32 {
    if minor >= SIFT_COL_FORMAT_KTAB {
        8
    } else if minor >= SIFT_COL_FORMAT_HLL {
        7
    } else if minor >= SIFT_COL_FORMAT_EXCEPT {
        6
    } else if minor >= SIFT_COL_FORMAT_RUNS {
        5
    } else if minor >= SIFT_COL_FORMAT_SUPER {
        4
    } else if minor >= SIFT_COL_FORMAT_SETS {
        3
    } else if minor >= SIFT_COL_FORMAT_TAGS {
        2
    } else {
        1
    }
}

/// Number of extra `u64` tail slots after `lagg_off[ncols]` for `COLP` version `ver`.
#[inline]
pub const fn pagg_extra_u64s(ver: u32) -> usize {
    let mut n = 0usize;
    if ver > 1 {
        n += 2;
    }
    if ver > 2 {
        n += 2;
    }
    if ver > 3 {
        n += 2;
    }
    if ver > 4 {
        n += 2;
    }
    if ver > 5 {
        n += 4;
    }
    if ver > 6 {
        n += 2;
    }
    if ver > 7 {
        n += 2;
    }
    n
}

/// Exact byte length of `PaggHeader` (`PAGG_HDR_SIZE(ver, ncols)`).
#[inline]
pub const fn pagg_hdr_size(ver: u32, ncols: usize) -> usize {
    align8(32 + (ncols + pagg_extra_u64s(ver)) * 8)
}

/// Exact 128-bit leaf sum & sum-of-squares (`SiftCLeafAgg`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1LeafAgg {
    pub sum: i128,
    pub sumsq: i128,
    pub flags: u32,
}

impl F1LeafAgg {
    pub fn compute(vals: &[i64], nulls: Option<&[u64]>) -> Self {
        let mut a = Self::default();
        for (i, &v) in vals.iter().enumerate() {
            if nulls.is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0) {
                continue;
            }
            let k = i128::from(v);
            a.sum = a.sum.wrapping_add(k);
            let sq = k.checked_mul(k);
            match sq.and_then(|s| a.sumsq.checked_add(s)) {
                Some(next) => a.sumsq = next,
                None => a.flags |= SIFT_CAGG_SUMSQ_OVF,
            }
        }
        a
    }
}

/// Parsed `COLP` (`PaggHeader`, versions `1..=8`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ColpHeader {
    pub version: u32,
    pub ncols: u32,
    pub nsb: u32,
    pub cubedir_off: u64,
    pub cube_bytes: u64,
    pub lagg_off: Vec<u64>,
    pub ecubedir_off: u64,
    pub ecube_bytes: u64,
    pub sets_off: u64,
    pub sets_bytes: u64,
    pub super_off: u64,
    pub super_bytes: u64,
    pub runs_off: u64,
    pub runs_bytes: u64,
    pub xcubedir_off: u64,
    pub xcube_bytes: u64,
    pub xecubedir_off: u64,
    pub xecube_bytes: u64,
    pub hll_off: u64,
    pub hll_bytes: u64,
    pub ktab_off: u64,
    pub ktab_bytes: u64,
}

impl ColpHeader {
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if !(1..=8).contains(&self.version) || self.lagg_off.len() != self.ncols as usize {
            return Err(SiftError::InvalidParam {
                msg: "invalid COLP header version or lagg_off count".to_owned(),
            });
        }
        let mut out = Vec::with_capacity(pagg_hdr_size(self.version, self.ncols as usize));
        out.extend_from_slice(&PAGG_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.ncols.to_le_bytes());
        out.extend_from_slice(&self.nsb.to_le_bytes());
        out.extend_from_slice(&self.cubedir_off.to_le_bytes());
        out.extend_from_slice(&self.cube_bytes.to_le_bytes());
        for &o in &self.lagg_off {
            out.extend_from_slice(&o.to_le_bytes());
        }
        for (min_ver, a, b) in [
            (2, self.ecubedir_off, self.ecube_bytes),
            (3, self.sets_off, self.sets_bytes),
            (4, self.super_off, self.super_bytes),
            (5, self.runs_off, self.runs_bytes),
            (6, self.xcubedir_off, self.xcube_bytes),
            (6, self.xecubedir_off, self.xecube_bytes),
            (7, self.hll_off, self.hll_bytes),
            (8, self.ktab_off, self.ktab_bytes),
        ] {
            if self.version >= min_ver {
                out.extend_from_slice(&a.to_le_bytes());
                out.extend_from_slice(&b.to_le_bytes());
            }
        }
        Ok(out)
    }

    pub fn decode(data: &[u8]) -> Result<Self, SiftError> {
        if data.len() < 32 {
            return Err(corrupt_data("COLP header truncated"));
        }
        let mut c = WireCursor::new(data);
        let magic = c.read_u32()?;
        let version = c.read_u32()?;
        let ncols = c.read_u32()?;
        let nsb = c.read_u32()?;
        if magic != PAGG_MAGIC || !(1..=8).contains(&version) || ncols as usize > 128 {
            return Err(corrupt_data(format!(
                "corrupt COLP header (magic=0x{magic:08x}, ver={version}, ncols={ncols})"
            )));
        }
        let need = pagg_hdr_size(version, ncols as usize);
        if data.len() < need {
            return Err(corrupt_data("COLP header shorter than version layout"));
        }
        let cubedir_off = c.read_u64()?;
        let cube_bytes = c.read_u64()?;
        let mut lagg_off = Vec::with_capacity(ncols as usize);
        for _ in 0..ncols {
            lagg_off.push(c.read_u64()?);
        }
        let mut h = Self {
            version,
            ncols,
            nsb,
            cubedir_off,
            cube_bytes,
            lagg_off,
            ..Self::default()
        };
        for (min_ver, a, b) in [
            (2, &mut h.ecubedir_off, &mut h.ecube_bytes),
            (3, &mut h.sets_off, &mut h.sets_bytes),
            (4, &mut h.super_off, &mut h.super_bytes),
            (5, &mut h.runs_off, &mut h.runs_bytes),
            (6, &mut h.xcubedir_off, &mut h.xcube_bytes),
            (6, &mut h.xecubedir_off, &mut h.xecube_bytes),
            (7, &mut h.hll_off, &mut h.hll_bytes),
            (8, &mut h.ktab_off, &mut h.ktab_bytes),
        ] {
            if version >= min_ver {
                *a = c.read_u64()?;
                *b = c.read_u64()?;
            }
        }
        Ok(h)
    }
}

// ============================================================================
// Mini-cube & Rollup Wire Codecs (`src/col/f1/preagg/preagg.c`)
// ============================================================================

/// Measure aggregate payload inside a cube dimension or rollup.
#[derive(Clone, Debug, PartialEq)]
pub enum CubeMeasureData {
    Int {
        leaf: u16,
        nn: Vec<u32>,
        sum: Vec<i128>,
        min: Option<Vec<i64>>,
        max: Option<Vec<i64>>,
    },
    Float {
        leaf: u16,
        nn: Vec<u32>,
        sum: Vec<f64>,
        min: Option<Vec<f64>>,
        max: Option<Vec<f64>>,
    },
}

/// One dimension histogram inside a unit mini-cube (`SiftCHistDim`).
#[derive(Clone, Debug, PartialEq)]
pub struct F1CubeDim {
    /// Leaf index, or `grain * 128 + leaf` for calendar dimensions (minor 8).
    pub leaf: u32,
    pub has_null: bool,
    pub minmax: bool,
    /// Ascending group keys (`len == counts.len()`; last entry is `0` when `has_null`).
    pub keys: Vec<i64>,
    pub counts: Vec<u32>,
    pub measures: Vec<CubeMeasureData>,
}

/// Unit mini-cube blob (`ndims`, directory of `(leaf, body_len)`, bodies).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct F1CubeBlob {
    pub dims: Vec<F1CubeDim>,
}

impl F1CubeBlob {
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.dims.len() > SIFT_PAGG_MAX_DIMS {
            return Err(SiftError::limit(
                "cube blob exceeds SIFT_PAGG_MAX_DIMS",
                "Keep at most 16 cube dimensions per unit.",
            ));
        }
        let mut bodies = Vec::with_capacity(self.dims.len());
        for dim in &self.dims {
            if dim.keys.len() != dim.counts.len() || dim.counts.is_empty() {
                return Err(SiftError::InvalidParam {
                    msg: "cube dim keys/counts mismatch or empty".to_owned(),
                });
            }
            let mut b = Vec::new();
            b.push(dim.measures.len() as u8);
            put_varint(&mut b, dim.counts.len() as u64);
            let flags = if dim.has_null { PAGG_NULLGROUP } else { 0 }
                | if dim.minmax { PAGG_MINMAX } else { 0 };
            b.push(flags);
            for m in &dim.measures {
                let leaf = match m {
                    CubeMeasureData::Int { leaf, .. } | CubeMeasureData::Float { leaf, .. } => {
                        *leaf
                    }
                };
                put_varint(&mut b, u64::from(leaf));
            }
            let nval_groups = dim.counts.len() - usize::from(dim.has_null);
            for i in 0..nval_groups {
                if i == 0 {
                    put_zigzag_i64(&mut b, dim.keys[0]);
                } else {
                    let diff = (dim.keys[i] as u64).wrapping_sub(dim.keys[i - 1] as u64);
                    put_varint(&mut b, diff);
                }
            }
            for &cnt in &dim.counts {
                put_varint(&mut b, u64::from(cnt));
            }
            for m in &dim.measures {
                encode_measure_payload(m, dim.minmax, false, &mut b);
            }
            bodies.push(b);
        }

        let mut out = Vec::new();
        out.push(self.dims.len() as u8);
        for (dim, body) in self.dims.iter().zip(bodies.iter()) {
            put_varint(&mut out, u64::from(dim.leaf));
            put_varint(&mut out, body.len() as u64);
        }
        for body in bodies {
            out.extend_from_slice(&body);
        }
        Ok(out)
    }

    pub fn decode(data: &[u8], stores: &[ColStore]) -> Result<Self, SiftError> {
        if data.is_empty() {
            return Ok(Self::default());
        }
        let mut c = WireCursor::new(data);
        let ndims = usize::from(c.read_u8()?);
        if ndims > SIFT_PAGG_MAX_DIMS {
            return Err(corrupt_data(format!("cube ndims {ndims} exceeds max")));
        }
        let mut dir = Vec::with_capacity(ndims);
        for _ in 0..ndims {
            let leaf = c.read_varint_u64()? as u32;
            let blen = c.read_varint_u64()? as usize;
            dir.push((leaf, blen));
        }
        let mut dims = Vec::with_capacity(ndims);
        for (leaf, blen) in dir {
            let body = c.read_bytes(blen)?;
            let mut bc = WireCursor::new(body);
            let nmeas = usize::from(bc.read_u8()?);
            if nmeas > SIFT_PAGG_MAX_MEAS {
                return Err(corrupt_data("cube dim nmeas exceeds max"));
            }
            let ngroups = bc.read_varint_u64()? as usize;
            let flags = bc.read_u8()?;
            if (flags & !(PAGG_NULLGROUP | PAGG_MINMAX)) != 0 || ngroups == 0 {
                return Err(corrupt_data("cube dim header flags or ngroups invalid"));
            }
            let has_null = (flags & PAGG_NULLGROUP) != 0;
            let minmax = (flags & PAGG_MINMAX) != 0;
            let mut meas_leaves = Vec::with_capacity(nmeas);
            for _ in 0..nmeas {
                let ml = bc.read_varint_u64()? as usize;
                if ml >= stores.len() {
                    return Err(corrupt_data("cube measure leaf out of schema range"));
                }
                meas_leaves.push(ml as u16);
            }
            let nval_groups = ngroups - usize::from(has_null);
            let mut keys = vec![0i64; ngroups];
            for i in 0..nval_groups {
                if i == 0 {
                    keys[0] = bc.read_zigzag_i64()?;
                } else {
                    let diff = bc.read_varint_u64()?;
                    keys[i] = (keys[i - 1] as u64).wrapping_add(diff) as i64;
                }
            }
            let mut counts = Vec::with_capacity(ngroups);
            for _ in 0..ngroups {
                counts.push(bc.read_varint_u64()? as u32);
            }
            let mut measures = Vec::with_capacity(nmeas);
            for ml in meas_leaves {
                measures.push(decode_measure_payload(
                    &mut bc,
                    ml,
                    stores[ml as usize],
                    ngroups,
                    minmax,
                    false,
                )?);
            }
            if !bc.is_eof() {
                return Err(corrupt_data("trailing bytes in cube dim body"));
            }
            dims.push(F1CubeDim {
                leaf,
                has_null,
                minmax,
                keys,
                counts,
                measures,
            });
        }
        if !c.is_eof() {
            return Err(corrupt_data("trailing bytes in cube blob"));
        }
        Ok(Self { dims })
    }
}

/// One rollup blob (list element rollup or row rollup, optional `PAGG_MEASLEN` minor 36).
#[derive(Clone, Debug, PartialEq)]
pub struct F1RollupBlob {
    pub dims: Vec<u16>,
    pub dim_keys: Vec<Vec<i64>>,
    pub dim_nulls: Vec<Option<Vec<bool>>>,
    pub counts: Vec<u32>,
    pub measlen: bool,
    pub measures: Vec<CubeMeasureData>,
}

impl F1RollupBlob {
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        let ndims = self.dims.len();
        let ntuples = self.counts.len();
        if ndims == 0 || ndims > SIFT_PAGG_MAX_RDIMS || ntuples == 0 {
            return Err(SiftError::InvalidParam {
                msg: "invalid rollup ndims or ntuples".to_owned(),
            });
        }
        let mut out = Vec::new();
        out.push(ndims as u8);
        let nm_byte = (self.measures.len() as u8) | if self.measlen { PAGG_MEASLEN } else { 0 };
        out.push(nm_byte);
        put_varint(&mut out, ntuples as u64);
        for &d in &self.dims {
            put_varint(&mut out, u64::from(d));
        }
        for m in &self.measures {
            let leaf = match m {
                CubeMeasureData::Int { leaf, .. } | CubeMeasureData::Float { leaf, .. } => *leaf,
            };
            put_varint(&mut out, u64::from(leaf));
        }
        for d in 0..ndims {
            let nulls = self.dim_nulls[d].as_deref();
            let anynull = nulls.is_some_and(|v| v.iter().any(|&b| b));
            out.push(u8::from(anynull));
            if anynull {
                let nb = ntuples.div_ceil(8);
                let s0 = out.len();
                out.resize(s0 + nb, 0);
                if let Some(nv) = nulls {
                    for (i, &is_n) in nv.iter().enumerate() {
                        if is_n {
                            out[s0 + i / 8] |= 1u8 << (i % 8);
                        }
                    }
                }
            }
            let mut prev = 0i64;
            for i in 0..ntuples {
                if nulls.is_some_and(|v| v[i]) {
                    continue;
                }
                let k = self.dim_keys[d][i];
                put_zigzag_i64(&mut out, k.wrapping_sub(prev));
                prev = k;
            }
        }
        for &cnt in &self.counts {
            put_varint(&mut out, u64::from(cnt));
        }
        for m in &self.measures {
            let mut mb = Vec::new();
            encode_measure_payload(m, true, true, &mut mb);
            if self.measlen {
                put_varint(&mut out, mb.len() as u64);
            }
            out.extend_from_slice(&mb);
        }
        Ok(out)
    }

    pub fn decode(data: &[u8], stores: &[ColStore]) -> Result<Self, SiftError> {
        let mut c = WireCursor::new(data);
        let ndims = usize::from(c.read_u8()?);
        let nm_raw = c.read_u8()?;
        let measlen = (nm_raw & PAGG_MEASLEN) != 0;
        let nmeas = usize::from(nm_raw & !PAGG_MEASLEN);
        let ntuples = c.read_varint_u64()? as usize;
        if ndims == 0 || ndims > SIFT_PAGG_MAX_RDIMS || nmeas > SIFT_PAGG_MAX_MEAS || ntuples == 0 {
            return Err(corrupt_data("corrupt rollup header"));
        }
        fn read_leaf_ids(
            c: &mut WireCursor<'_>,
            count: usize,
            limit: usize,
            err: &str,
        ) -> Result<Vec<u16>, SiftError> {
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                let idx = c.read_varint_u64()? as usize;
                if idx >= limit {
                    return Err(corrupt_data(err));
                }
                out.push(idx as u16);
            }
            Ok(out)
        }
        let dims = read_leaf_ids(&mut c, ndims, stores.len(), "rollup dim leaf out of range")?;
        let meas_leaves = read_leaf_ids(
            &mut c,
            nmeas,
            stores.len(),
            "rollup measure leaf out of range",
        )?;
        let mut dim_keys = Vec::with_capacity(ndims);
        let mut dim_nulls = Vec::with_capacity(ndims);
        for _ in 0..ndims {
            let anynull = c.read_u8()?;
            if anynull > 1 {
                return Err(corrupt_data("rollup anynull flag invalid"));
            }
            let nulls = if anynull == 1 {
                let nb = ntuples.div_ceil(8);
                let bm = c.read_bytes(nb)?;
                let mut v = Vec::with_capacity(ntuples);
                for i in 0..ntuples {
                    v.push(((bm[i / 8] >> (i % 8)) & 1) != 0);
                }
                Some(v)
            } else {
                None
            };
            let mut keys = vec![0i64; ntuples];
            let mut prev = 0i64;
            for (i, slot) in keys.iter_mut().enumerate() {
                if nulls.as_ref().is_some_and(|v| v[i]) {
                    continue;
                }
                prev = prev.wrapping_add(c.read_zigzag_i64()?);
                *slot = prev;
            }
            dim_keys.push(keys);
            dim_nulls.push(nulls);
        }
        let mut counts = Vec::with_capacity(ntuples);
        for _ in 0..ntuples {
            counts.push(c.read_varint_u64()? as u32);
        }
        let mut measures = Vec::with_capacity(nmeas);
        for ml in meas_leaves {
            let sub_slice = if measlen {
                let mlen = c.read_varint_u64()? as usize;
                Some(c.read_bytes(mlen)?)
            } else {
                None
            };
            let mut sub_cursor = sub_slice.map(WireCursor::new);
            let mc = sub_cursor.as_mut().unwrap_or(&mut c);
            measures.push(decode_measure_payload(
                mc,
                ml,
                stores[ml as usize],
                ntuples,
                true,
                true,
            )?);
            if let Some(sc) = sub_cursor
                && !sc.is_eof()
            {
                return Err(corrupt_data("trailing bytes in PAGG_MEASLEN measure slice"));
            }
        }
        if !c.is_eof() {
            return Err(corrupt_data("trailing bytes in rollup blob"));
        }
        Ok(Self {
            dims,
            dim_keys,
            dim_nulls,
            counts,
            measlen,
            measures,
        })
    }
}

/// Shared 16-byte header + 24-byte leaf records for `COLT` (`SETS`), `COLR` (`RUNS`),
/// and `COLH` (`HLL`) sections (`SetsHeader` / `SetsLeaf`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetsLeafRecord {
    pub leaf: u32,
    pub flags: u32,
    pub dir_off: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetsSectionHeader {
    pub magic: u32,
    pub version: u32,
    pub nsb: u32,
    pub leaves: Vec<SetsLeafRecord>,
}

impl SetsSectionHeader {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.leaves.len() * 24);
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&(self.leaves.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.nsb.to_le_bytes());
        for l in &self.leaves {
            out.extend_from_slice(&l.leaf.to_le_bytes());
            out.extend_from_slice(&l.flags.to_le_bytes());
            out.extend_from_slice(&l.dir_off.to_le_bytes());
            out.extend_from_slice(&l.bytes.to_le_bytes());
        }
        out
    }

    pub fn decode(data: &[u8], expected_magic: u32) -> Result<Self, SiftError> {
        if data.len() < 16 {
            return Err(corrupt_data("COLT/COLR/COLH header truncated"));
        }
        let mut c = WireCursor::new(data);
        let magic = c.read_u32()?;
        let version = c.read_u32()?;
        let nleaves = c.read_u32()? as usize;
        let nsb = c.read_u32()?;
        if magic != expected_magic || version != 1 || nleaves > 128 {
            return Err(corrupt_data(format!(
                "corrupt summary section magic=0x{magic:08x} ver={version} nleaves={nleaves}"
            )));
        }
        let mut leaves = Vec::with_capacity(nleaves);
        for _ in 0..nleaves {
            leaves.push(SetsLeafRecord {
                leaf: c.read_u32()?,
                flags: c.read_u32()?,
                dir_off: c.read_u64()?,
                bytes: c.read_u64()?,
            });
        }
        Ok(Self {
            magic,
            version,
            nsb,
            leaves,
        })
    }
}

/// Re-exported sketch helpers for `COLH` (HLL) and `COLT` (SBBF bloom) wire parity.
pub fn encode_colh_hll(hll: &Hll) -> Option<Vec<u8>> {
    hll.encode()
}

pub fn decode_colh_hll(blob: &[u8]) -> Result<Hll, SiftError> {
    Hll::decode(blob)
}

pub fn encode_colt_bloom(hashes: &[u64]) -> Vec<u8> {
    let mut bf = Sbbf::with_capacity(hashes.len().max(1) as u64, sift_sketches::SBBF_BPK);
    for &h in hashes {
        bf.insert_hash(h);
    }
    bf.encode()
}

fn encode_measure_payload(
    m: &CubeMeasureData,
    write_int_minmax: bool,
    write_float_minmax: bool,
    dst: &mut Vec<u8>,
) {
    match m {
        CubeMeasureData::Int {
            nn, sum, min, max, ..
        } => {
            for &n in nn {
                put_varint(dst, u64::from(n));
            }
            for &s in sum {
                put_zigzag_i128(dst, s);
            }
            if write_int_minmax {
                let mn = min.as_deref().unwrap_or(&[]);
                let mx = max.as_deref().unwrap_or(&[]);
                for (i, &n) in nn.iter().enumerate() {
                    if n > 0 {
                        put_zigzag_i64(dst, mn[i]);
                    }
                }
                for (i, &n) in nn.iter().enumerate() {
                    if n > 0 {
                        put_zigzag_i64(dst, mx[i]);
                    }
                }
            }
        }
        CubeMeasureData::Float {
            nn, sum, min, max, ..
        } => {
            for &n in nn {
                put_varint(dst, u64::from(n));
            }
            for &s in sum {
                dst.extend_from_slice(&s.to_bits().to_le_bytes());
            }
            if write_float_minmax {
                let mn = min.as_deref().unwrap_or(&[]);
                let mx = max.as_deref().unwrap_or(&[]);
                for (i, &n) in nn.iter().enumerate() {
                    if n > 0 {
                        dst.extend_from_slice(&mn[i].to_bits().to_le_bytes());
                    }
                }
                for (i, &n) in nn.iter().enumerate() {
                    if n > 0 {
                        dst.extend_from_slice(&mx[i].to_bits().to_le_bytes());
                    }
                }
            }
        }
    }
}

fn decode_masked_vec<'a, T: Copy>(
    c: &mut WireCursor<'a>,
    nn: &[u32],
    zero: T,
    mut read_one: impl FnMut(&mut WireCursor<'a>) -> Result<T, SiftError>,
) -> Result<Vec<T>, SiftError> {
    let mut out = vec![zero; nn.len()];
    for (slot, &n) in out.iter_mut().zip(nn.iter()) {
        if n > 0 {
            *slot = read_one(c)?;
        }
    }
    Ok(out)
}

fn decode_measure_payload(
    c: &mut WireCursor<'_>,
    leaf: u16,
    store: ColStore,
    count: usize,
    read_int_minmax: bool,
    read_float_minmax: bool,
) -> Result<CubeMeasureData, SiftError> {
    let mut nn = Vec::with_capacity(count);
    for _ in 0..count {
        nn.push(c.read_varint_u64()? as u32);
    }
    match store {
        ColStore::Float => {
            let mut sum = Vec::with_capacity(count);
            for _ in 0..count {
                sum.push(c.read_f64()?);
            }
            let (min, max) = if read_float_minmax {
                (
                    Some(decode_masked_vec(c, &nn, 0.0f64, WireCursor::read_f64)?),
                    Some(decode_masked_vec(c, &nn, 0.0f64, WireCursor::read_f64)?),
                )
            } else {
                (None, None)
            };
            Ok(CubeMeasureData::Float {
                leaf,
                nn,
                sum,
                min,
                max,
            })
        }
        _ => {
            let mut sum = Vec::with_capacity(count);
            for _ in 0..count {
                sum.push(c.read_zigzag_i128()?);
            }
            let (min, max) = if read_int_minmax {
                (
                    Some(decode_masked_vec(
                        c,
                        &nn,
                        0i64,
                        WireCursor::read_zigzag_i64,
                    )?),
                    Some(decode_masked_vec(
                        c,
                        &nn,
                        0i64,
                        WireCursor::read_zigzag_i64,
                    )?),
                )
            } else {
                (None, None)
            };
            Ok(CubeMeasureData::Int {
                leaf,
                nn,
                sum,
                min,
                max,
            })
        }
    }
}
