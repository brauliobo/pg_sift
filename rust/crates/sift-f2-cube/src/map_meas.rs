//! `SEC_SCOPE_MAP_MEAS` (`0x040A`) and `SEC_SCOPE_BASE_BINS` (`0x0411`) wire codecs
//! matching `src/col/f2/cube/map_meas.{h,c}` and `record.h` (`SiftScopeBaseBinsHdr`).
//!
//! Backward-compatible 128-measure base-bins encoding:
//! - When `!bin_meas.has_high32()` (all bits `< 32`): 8-byte header has `pad == 0`
//!   and `bin_meas = low32(mask)`, followed directly by `popcount * 16` bytes of cuts.
//! - When `bin_meas.has_high32()` (any bit `>= 32`): 8-byte header has `bin_meas == 0`,
//!   `pad == SIFT_SCOPE_MEAS_WORDS` (`2`), followed by `w[0..2]` (`16` bytes) and cuts.

use sift_f2_wire::meas_mask::{SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_MEAS_WORDS, SiftMeasMask};
use sift_host::SiftError;

use crate::le;
use crate::shape::{SiftScopeCubeAcc, SiftScopeShape};

pub const SIFT_SCOPE_MAP_KEY_BYTES: usize = 64;
pub const SIFT_MAP_MEAS_BINS: u32 = 1;
pub const SIFT_MAP_MEAS_COMPLETE: u32 = 2;
pub const MAP_MEASURE_WIRE_SIZE: usize = 32;
pub const BASE_BINS_HDR_SIZE: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct SiftScopeMapMeasure {
    pub slot: u16,
    pub val_leaf: u16,
    pub key_leaf: u16,
    pub key: String,
    pub has_bins: bool,
    pub complete: bool,
    pub bin_cut: [f64; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct SiftScopeMapMeasures {
    pub built_n: u16,
    pub entries: Vec<SiftScopeMapMeasure>,
    pub slot_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
}

impl Default for SiftScopeMapMeasures {
    fn default() -> Self {
        Self {
            built_n: 0,
            entries: Vec::new(),
            slot_cut: [[0.0; 2]; SIFT_SCOPE_MEAS_CAP as usize],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SiftScopeBaseBins {
    pub bin_meas: SiftMeasMask,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
}

impl Default for SiftScopeBaseBins {
    fn default() -> Self {
        Self {
            bin_meas: SiftMeasMask::ZERO,
            bin_cut: [[0.0; 2]; SIFT_SCOPE_MEAS_CAP as usize],
        }
    }
}

/// Serializes `SEC_SCOPE_MAP_MEAS` matching `sift_scope_map_meas_write`.
pub fn encode_map_meas(maps: &SiftScopeMapMeasures) -> Result<Vec<u8>, SiftError> {
    let n = maps.entries.len();
    if n == 0 || n > SIFT_SCOPE_MEAS_CAP as usize {
        return Err(SiftError::InvalidParam {
            msg: format!("map_meas entry count {n} out of range 1..={SIFT_SCOPE_MEAS_CAP}"),
        });
    }
    let n_u16 = n as u16;
    let built_hdr = if maps.built_n != 0 && maps.built_n < n_u16 {
        maps.built_n
    } else {
        0
    };
    let mut out = Vec::with_capacity(4 + n * MAP_MEASURE_WIRE_SIZE);
    out.extend_from_slice(&n_u16.to_le_bytes());
    out.extend_from_slice(&built_hdr.to_le_bytes());
    let mut off = 0u32;
    for m in &maps.entries {
        let key_bytes = m.key.as_bytes();
        if key_bytes.len() >= SIFT_SCOPE_MAP_KEY_BYTES || key_bytes.contains(&0) {
            return Err(SiftError::InvalidParam {
                msg: "map_meas key length >= 64 or contains NUL".to_owned(),
            });
        }
        let flags = (if m.has_bins { SIFT_MAP_MEAS_BINS } else { 0 })
            | (if m.complete {
                SIFT_MAP_MEAS_COMPLETE
            } else {
                0
            });
        out.extend_from_slice(&m.slot.to_le_bytes());
        out.extend_from_slice(&m.val_leaf.to_le_bytes());
        out.extend_from_slice(&m.key_leaf.to_le_bytes());
        out.extend_from_slice(&(key_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&m.bin_cut[0].to_le_bytes());
        out.extend_from_slice(&m.bin_cut[1].to_le_bytes());
        off = off
            .checked_add(key_bytes.len() as u32)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "map_meas key pool offset overflow".to_owned(),
            })?;
    }
    for m in &maps.entries {
        out.extend_from_slice(m.key.as_bytes());
    }
    Ok(out)
}

/// Decodes and validates `SEC_SCOPE_MAP_MEAS` matching `sift_scope_map_meas_read`.
pub fn decode_map_meas(bytes: &[u8]) -> Result<SiftScopeMapMeasures, SiftError> {
    if bytes.len() < 4 {
        return Err(SiftError::corrupt_data(
            "truncated SEC_SCOPE_MAP_MEAS header",
        ));
    }
    let n = le::u16_at(bytes, 0);
    let built_raw = le::u16_at(bytes, 2);
    if n == 0 || u32::from(n) > SIFT_SCOPE_MEAS_CAP || built_raw >= n {
        return Err(SiftError::corrupt_data("invalid SEC_SCOPE_MAP_MEAS counts"));
    }
    let pool = 4usize + usize::from(n) * MAP_MEASURE_WIRE_SIZE;
    if pool > bytes.len() {
        return Err(SiftError::corrupt_data(
            "truncated SEC_SCOPE_MAP_MEAS entry table",
        ));
    }
    let mut maps = SiftScopeMapMeasures {
        built_n: if built_raw != 0 { built_raw } else { n },
        entries: Vec::with_capacity(usize::from(n)),
        slot_cut: [[0.0; 2]; SIFT_SCOPE_MEAS_CAP as usize],
    };
    let slot0 = le::u16_at(bytes, 4);
    let mut off = 0usize;
    let known_flags = SIFT_MAP_MEAS_BINS | SIFT_MAP_MEAS_COMPLETE;
    for i in 0..usize::from(n) {
        let base = 4 + i * MAP_MEASURE_WIRE_SIZE;
        let slot = le::u16_at(bytes, base);
        let val_leaf = le::u16_at(bytes, base + 2);
        let key_leaf = le::u16_at(bytes, base + 4);
        let key_len = usize::from(le::u16_at(bytes, base + 6));
        let key_off = le::u32_at(bytes, base + 8) as usize;
        let flags = le::u32_at(bytes, base + 12);
        let c0 = le::f64_at(bytes, base + 16);
        let c1 = le::f64_at(bytes, base + 24);
        let has_bins = (flags & SIFT_MAP_MEAS_BINS) != 0;
        let complete = (flags & SIFT_MAP_MEAS_COMPLETE) != 0;

        if u32::from(slot) >= SIFT_SCOPE_MEAS_CAP
            || usize::from(slot) != usize::from(slot0) + i
            || key_leaf == val_leaf
            || key_len >= SIFT_SCOPE_MAP_KEY_BYTES
            || key_off != off
            || key_len > bytes.len() - pool - off
            || (flags & !known_flags) != 0
            || (built_raw != 0 && i >= usize::from(built_raw) && (!complete || key_len == 0))
            || (has_bins && (!c0.is_finite() || !c1.is_finite() || c0 >= c1))
        {
            return Err(SiftError::corrupt_data("invalid SEC_SCOPE_MAP_MEAS entry"));
        }
        let raw_key = &bytes[pool + off..pool + off + key_len];
        if raw_key.contains(&0) {
            return Err(SiftError::corrupt_data(
                "NUL byte inside SEC_SCOPE_MAP_MEAS key",
            ));
        }
        let key = std::str::from_utf8(raw_key)
            .map_err(|_| SiftError::corrupt_data("invalid UTF-8 in SEC_SCOPE_MAP_MEAS key"))?
            .to_owned();
        maps.slot_cut[usize::from(slot)] = [c0, c1];
        maps.entries.push(SiftScopeMapMeasure {
            slot,
            val_leaf,
            key_leaf,
            key,
            has_bins,
            complete,
            bin_cut: [c0, c1],
        });
        off += key_len;
    }
    if pool + off != bytes.len() {
        return Err(SiftError::corrupt_data(
            "trailing bytes in SEC_SCOPE_MAP_MEAS",
        ));
    }
    Ok(maps)
}

/// Widens a cube written before map measures grew (`sift_scope_meta_fit`).
pub fn fit_cube_to_map_measures(
    maps: &SiftScopeMapMeasures,
    has_list_meas: bool,
    cube: &mut SiftScopeCubeAcc,
) -> Result<(), SiftError> {
    if maps.entries.is_empty() || has_list_meas || cube.shape.nmeas == 0 {
        return Ok(());
    }
    let target_nmeas = maps.entries[0].slot + maps.entries.len() as u16;
    if cube.shape.nmeas >= target_nmeas {
        return Ok(());
    }
    let mut to: SiftScopeShape = cube.shape;
    to.nmeas = target_nmeas;
    for e in &maps.entries {
        if e.slot < cube.shape.nmeas {
            continue;
        }
        if let Some(first) = maps.entries.iter().find(|x| x.val_leaf == e.val_leaf) {
            if cube.shape.float_meas.test(u32::from(first.slot)) {
                to.float_meas.set(u32::from(e.slot));
            }
            if cube.shape.bin_meas.test(u32::from(first.slot)) {
                to.bin_meas.set(u32::from(e.slot));
            }
        }
    }
    cube.widen(&to)
}

/// Extracts non-map base measure bins (`sift_scope_base_bins_of`).
pub fn base_bins_of(
    bin_meas: SiftMeasMask,
    bin_cut: Option<&[[f64; 2]]>,
    maps: Option<&SiftScopeMapMeasures>,
) -> SiftScopeBaseBins {
    let mut map_mask = SiftMeasMask::ZERO;
    if let Some(ms) = maps {
        for e in &ms.entries {
            map_mask.set(u32::from(e.slot));
        }
    }
    let mut out = SiftScopeBaseBins {
        bin_meas: bin_meas.andnot(map_mask),
        bin_cut: [[0.0; 2]; SIFT_SCOPE_MEAS_CAP as usize],
    };
    if let Some(cuts) = bin_cut {
        for m in out.bin_meas {
            if let Some(&pair) = cuts.get(m as usize) {
                out.bin_cut[m as usize] = pair;
            }
        }
    }
    out
}

/// Serializes `SEC_SCOPE_BASE_BINS` (`0x0411`) matching `sift_scope_base_bins_write`:
/// `pad == 0` for `< 32` measures, `pad == 2` (`SIFT_SCOPE_MEAS_WORDS`) for `>= 32`.
pub fn encode_base_bins(bins: &SiftScopeBaseBins) -> Vec<u8> {
    let mut out = Vec::new();
    if !bins.bin_meas.has_high32() {
        out.extend_from_slice(&bins.bin_meas.low32().to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
    } else {
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(SIFT_SCOPE_MEAS_WORDS as u32).to_le_bytes());
        for w in bins.bin_meas.w {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
    for m in bins.bin_meas {
        let pair = bins.bin_cut[m as usize];
        out.extend_from_slice(&pair[0].to_le_bytes());
        out.extend_from_slice(&pair[1].to_le_bytes());
    }
    out
}

/// Decodes and validates `SEC_SCOPE_BASE_BINS` (`0x0411`) matching `sift_scope_base_bins_read`.
pub fn decode_base_bins(
    bytes: &[u8],
    maps: Option<&mut SiftScopeMapMeasures>,
) -> Result<SiftScopeBaseBins, SiftError> {
    if bytes.len() < BASE_BINS_HDR_SIZE {
        return Err(SiftError::corrupt_data(
            "truncated SEC_SCOPE_BASE_BINS header",
        ));
    }
    let hdr_mask = le::u32_at(bytes, 0);
    let pad = le::u32_at(bytes, 4);
    let mut off = BASE_BINS_HDR_SIZE;
    let bm = if pad == 0 {
        SiftMeasMask::from_u32(hdr_mask)
    } else {
        let nwords = pad as usize;
        if hdr_mask != 0
            || nwords > SIFT_SCOPE_MEAS_WORDS
            || bytes.len() < BASE_BINS_HDR_SIZE + nwords * 8
        {
            return Err(SiftError::corrupt_data(
                "invalid wide SEC_SCOPE_BASE_BINS header",
            ));
        }
        let mut w = [0u64; SIFT_SCOPE_MEAS_WORDS];
        for (i, slot) in w.iter_mut().take(nwords).enumerate() {
            *slot = le::u64_at(bytes, off + i * 8);
        }
        off += nwords * 8;
        SiftMeasMask { w }
    };
    let expected = off + (bm.popcount() as usize) * 16;
    if bytes.len() != expected {
        return Err(SiftError::corrupt_data(
            "SEC_SCOPE_BASE_BINS length mismatch",
        ));
    }
    let map_first_slot = maps
        .as_deref()
        .and_then(|ms| ms.entries.first().map(|e| u32::from(e.slot)));
    let mut out = SiftScopeBaseBins {
        bin_meas: bm,
        bin_cut: [[0.0; 2]; SIFT_SCOPE_MEAS_CAP as usize],
    };
    let mut maps_mut = maps;
    for m in bm {
        if let Some(first_slot) = map_first_slot
            && m >= first_slot
        {
            return Err(SiftError::corrupt_data(
                "SEC_SCOPE_BASE_BINS overlaps map_meas slots",
            ));
        }
        let c0 = le::f64_at(bytes, off);
        let c1 = le::f64_at(bytes, off + 8);
        if !c0.is_finite() || !c1.is_finite() || c0 >= c1 {
            return Err(SiftError::corrupt_data(
                "non-finite or unordered SEC_SCOPE_BASE_BINS cut",
            ));
        }
        out.bin_cut[m as usize] = [c0, c1];
        if let Some(ms) = maps_mut.as_deref_mut() {
            ms.slot_cut[m as usize] = [c0, c1];
        }
        off += 16;
    }
    Ok(out)
}
