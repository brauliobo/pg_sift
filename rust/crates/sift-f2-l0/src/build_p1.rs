//! Phase 1 single-pass statistics, dictionary, zone, and codec summary collection
//! matching `src/col/f2/build/p1_summary.{h,c}` and `p1_codecs.c`.

use std::collections::HashMap;

use sift_granule::ColKind;
use sift_host::SiftError;
use sift_sketches::Hll;

use crate::rowbuf::{ColValues, PartSpec, RowBuf};
use crate::wire::{put_i64, put_u32, put_u64, read_i64, read_u32, read_u64};

pub const SIFT_P1_GLOBAL_DICT_CAP: usize = 8192;
pub const SIFT_P1_GLOBAL_BYTES_CAP: usize = 256 * 1024;
pub const SIFT_P1_STR_SAMPLES: usize = 2048;
pub const SIFT_P1_STR_SAMPLE_BYTES: usize = 32 * 1024;
pub const SIFT_P1_F8_SAMPLES: usize = 4096;
pub const SIFT_P1_INT_CARD_CAP: usize = 32;

const P1_WIRE_MAGIC: u32 = 0x5031_534D; // "P1SM"

/// Per-column Pass-1 statistics, bounded dictionary, and reservoir sample (`SiftP1ColSummary`).
#[derive(Clone, Debug)]
pub struct P1ColSummary {
    pub kind: ColKind,
    pub dict_overflow: bool,
    pub has_exc: bool,
    pub has_int_range: bool,
    pub int_overflow: bool,
    pub int_min: i64,
    pub int_max: i64,
    pub int_seen: Vec<i64>,
    pub non_null_count: u64,
    pub total_str_bytes: u64,
    pub hll: Hll,
    /// Distinct string entries: `(bytes, frequency)`.
    pub dict_entries: Vec<(Vec<u8>, u64)>,
    dict_index: HashMap<Vec<u8>, usize>,
    dict_bytes_used: usize,
    pub str_samples: Vec<Vec<u8>>,
    str_sample_bytes: usize,
    pub f8_samples: Vec<f64>,
    seen_for_sample: u64,
}

impl P1ColSummary {
    pub fn new(kind: ColKind) -> Self {
        Self {
            kind,
            dict_overflow: false,
            has_exc: false,
            has_int_range: false,
            int_overflow: false,
            int_min: i64::MAX,
            int_max: i64::MIN,
            int_seen: Vec::new(),
            non_null_count: 0,
            total_str_bytes: 0,
            hll: Hll::new(),
            dict_entries: Vec::new(),
            dict_index: HashMap::new(),
            dict_bytes_used: 0,
            str_samples: Vec::new(),
            str_sample_bytes: 0,
            f8_samples: Vec::new(),
            seen_for_sample: 0,
        }
    }

    fn observe_int(&mut self, v: i64) {
        self.non_null_count += 1;
        if !self.has_int_range {
            self.has_int_range = true;
            self.int_min = v;
            self.int_max = v;
        } else {
            self.int_min = self.int_min.min(v);
            self.int_max = self.int_max.max(v);
        }
        self.hll.add_hash(sift_sketches::sbbf::hash_i64(v));
        if !self.int_overflow && !self.int_seen.contains(&v) {
            if self.int_seen.len() < SIFT_P1_INT_CARD_CAP {
                self.int_seen.push(v);
            } else {
                self.int_overflow = true;
            }
        }
    }

    fn observe_f8(&mut self, v: f64, prng: &mut u64) {
        self.non_null_count += 1;
        self.hll
            .add_hash(sift_sketches::sbbf::hash_i64(v.to_bits() as i64));
        self.seen_for_sample += 1;
        if self.f8_samples.len() < SIFT_P1_F8_SAMPLES {
            self.f8_samples.push(v);
        } else {
            let slot = (splitmix64(prng) % self.seen_for_sample) as usize;
            if slot < SIFT_P1_F8_SAMPLES {
                self.f8_samples[slot] = v;
            }
        }
    }

    fn observe_str(&mut self, s: &[u8], prng: &mut u64) {
        self.non_null_count += 1;
        self.total_str_bytes += s.len() as u64;
        self.hll.add_hash(sift_sketches::sbbf::hash_bytes(s));

        if !self.dict_overflow {
            if let Some(&idx) = self.dict_index.get(s) {
                self.dict_entries[idx].1 += 1;
            } else if self.dict_entries.len() < SIFT_P1_GLOBAL_DICT_CAP
                && self.dict_bytes_used + s.len() <= SIFT_P1_GLOBAL_BYTES_CAP
            {
                let idx = self.dict_entries.len();
                self.dict_entries.push((s.to_vec(), 1));
                self.dict_index.insert(s.to_vec(), idx);
                self.dict_bytes_used += s.len();
            } else {
                self.dict_overflow = true;
            }
        }

        self.seen_for_sample += 1;
        if self.str_samples.len() < SIFT_P1_STR_SAMPLES
            && self.str_sample_bytes + s.len() <= SIFT_P1_STR_SAMPLE_BYTES
        {
            self.str_samples.push(s.to_vec());
            self.str_sample_bytes += s.len();
        } else if !self.str_samples.is_empty() {
            let slot = (splitmix64(prng) % self.seen_for_sample) as usize;
            if slot < self.str_samples.len()
                && self.str_sample_bytes - self.str_samples[slot].len() + s.len()
                    <= SIFT_P1_STR_SAMPLE_BYTES
            {
                self.str_sample_bytes =
                    self.str_sample_bytes - self.str_samples[slot].len() + s.len();
                self.str_samples[slot] = s.to_vec();
            }
        }
    }
}

/// Worker-local Pass-1 summary (`SiftP1WorkerSummary`).
#[derive(Clone, Debug)]
pub struct P1WorkerSummary {
    pub total_rows: u64,
    pub cols: Vec<P1ColSummary>,
    prng_state: u64,
}

impl P1WorkerSummary {
    pub fn new(spec: &PartSpec, seed: u64) -> Self {
        let cols = spec.kinds.iter().copied().map(P1ColSummary::new).collect();
        Self {
            total_rows: 0,
            cols,
            prng_state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// Observes all rows in `rb` (`sift_p1_summary_observe_rowbuf`).
    pub fn observe_rowbuf(&mut self, rb: &RowBuf) {
        self.total_rows += rb.len() as u64;
        for (c, col_sum) in self.cols.iter_mut().enumerate() {
            let col = &rb.cols[c];
            if col.has_tags {
                col_sum.has_exc = true;
            }
            match &col.values {
                ColValues::Int(v) => {
                    for (r, &val) in v.iter().enumerate() {
                        if !col.isnull[r] {
                            col_sum.observe_int(val);
                        }
                    }
                }
                ColValues::F8(v) => {
                    for (r, &val) in v.iter().enumerate() {
                        if !col.isnull[r] {
                            col_sum.observe_f8(val, &mut self.prng_state);
                        }
                    }
                }
                ColValues::Str(v) => {
                    for (r, s) in v.iter().enumerate() {
                        if !col.isnull[r] {
                            col_sum.observe_str(s, &mut self.prng_state);
                        }
                    }
                }
            }
        }
    }

    /// Serializes this worker summary for parallel leader merge (`sift_p1_summary_serialize`).
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = vec![0u8; 16];
        put_u32(&mut out, 0, P1_WIRE_MAGIC);
        put_u32(&mut out, 4, self.cols.len() as u32);
        put_u64(&mut out, 8, self.total_rows);
        for c in &self.cols {
            let base = out.len();
            out.resize(base + 48, 0);
            out[base] = c.kind as u8;
            out[base + 1] = u8::from(c.dict_overflow)
                | (u8::from(c.has_exc) << 1)
                | (u8::from(c.has_int_range) << 2)
                | (u8::from(c.int_overflow) << 3);
            put_i64(&mut out, base + 8, c.int_min);
            put_i64(&mut out, base + 16, c.int_max);
            put_u64(&mut out, base + 24, c.non_null_count);
            put_u64(&mut out, base + 32, c.total_str_bytes);
            put_u32(&mut out, base + 40, c.int_seen.len() as u32);
            put_u32(&mut out, base + 44, c.dict_entries.len() as u32);
            for &iv in &c.int_seen {
                out.extend_from_slice(&iv.to_le_bytes());
            }
            for (s, freq) in &c.dict_entries {
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(&freq.to_le_bytes());
                out.extend_from_slice(s);
            }
        }
        out
    }

    /// Deserializes a worker summary blob.
    pub fn deserialize(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < 16 || read_u32(buf, 0)? != P1_WIRE_MAGIC {
            return Err(SiftError::CorruptData {
                msg: "sift p1: invalid summary magic".to_owned(),
                detail: String::new(),
            });
        }
        let ncols = read_u32(buf, 4)? as usize;
        let total_rows = read_u64(buf, 8)?;
        let mut pos = 16usize;
        let mut cols = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            if pos + 48 > buf.len() {
                return Err(SiftError::CorruptData {
                    msg: "sift p1: truncated column summary".to_owned(),
                    detail: String::new(),
                });
            }
            let kind = match buf[pos] {
                0 => ColKind::Int,
                1 => ColKind::F8,
                2 => ColKind::Str,
                _ => {
                    return Err(SiftError::CorruptData {
                        msg: "sift p1: unknown column kind".to_owned(),
                        detail: String::new(),
                    });
                }
            };
            let flags = buf[pos + 1];
            let mut cs = P1ColSummary::new(kind);
            cs.dict_overflow = (flags & 1) != 0;
            cs.has_exc = (flags & 2) != 0;
            cs.has_int_range = (flags & 4) != 0;
            cs.int_overflow = (flags & 8) != 0;
            cs.int_min = read_i64(buf, pos + 8)?;
            cs.int_max = read_i64(buf, pos + 16)?;
            cs.non_null_count = read_u64(buf, pos + 24)?;
            cs.total_str_bytes = read_u64(buf, pos + 32)?;
            let n_int = read_u32(buf, pos + 40)? as usize;
            let n_dict = read_u32(buf, pos + 44)? as usize;
            pos += 48;
            for _ in 0..n_int {
                cs.int_seen.push(read_i64(buf, pos)?);
                pos += 8;
            }
            for _ in 0..n_dict {
                let slen = read_u32(buf, pos)? as usize;
                let freq = read_u64(buf, pos + 4)?;
                pos += 12;
                let end = pos
                    .checked_add(slen)
                    .ok_or_else(|| SiftError::CorruptData {
                        msg: "sift p1: dict entry overflow".to_owned(),
                        detail: String::new(),
                    })?;
                let bytes = buf
                    .get(pos..end)
                    .ok_or_else(|| SiftError::CorruptData {
                        msg: "sift p1: truncated dict entry".to_owned(),
                        detail: String::new(),
                    })?
                    .to_vec();
                let idx = cs.dict_entries.len();
                cs.dict_bytes_used += bytes.len();
                cs.dict_index.insert(bytes.clone(), idx);
                cs.dict_entries.push((bytes, freq));
                pos = end;
            }
            cols.push(cs);
        }
        Ok(Self {
            total_rows,
            cols,
            prng_state: 0,
        })
    }
}

/// Merged read-only shared dictionary & zone/skip decisions built at the Phase 1 -> 2 barrier
/// (`SiftBuildSharedCodecs`).
#[derive(Clone, Debug)]
pub struct BuildSharedCodecs {
    pub total_rows: u64,
    pub non_null: Vec<u64>,
    pub int_card: Vec<u8>,
    pub int_bounds: Vec<Option<(i64, i64)>>,
    pub dicts: Vec<Option<Vec<Vec<u8>>>>,
    dict_lookup: Vec<Option<HashMap<Vec<u8>, u32>>>,
    pub skip_colmask: u64,
    pub point_dir_colmask: u64,
}

impl BuildSharedCodecs {
    /// O(1) dictionary code lookup (`sift_shared_dict_code`).
    #[inline]
    pub fn dict_code(&self, col: usize, bytes: &[u8]) -> Option<u32> {
        self.dict_lookup.get(col)?.as_ref()?.get(bytes).copied()
    }
}

/// Merges `summaries` from all build participants into one `BuildSharedCodecs`
/// (`sift_p1_build_shared_codecs`).
pub fn merge_p1_summaries(spec: &PartSpec, summaries: &[P1WorkerSummary]) -> BuildSharedCodecs {
    let ncols = spec.ncols();
    let mut total_rows = 0u64;
    let mut non_null = vec![0u64; ncols];
    let mut int_card = vec![0u8; ncols];
    let mut int_bounds = vec![None; ncols];
    let mut dicts: Vec<Option<Vec<Vec<u8>>>> = vec![None; ncols];
    let mut dict_lookup: Vec<Option<HashMap<Vec<u8>, u32>>> = vec![None; ncols];
    let mut skip_colmask = 0u64;
    let mut point_dir_colmask = 0u64;

    for s in summaries {
        total_rows += s.total_rows;
    }

    for c in 0..ncols {
        let mut overflow = false;
        let mut int_ovf = false;
        let mut int_seen: Vec<i64> = Vec::new();
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        let mut has_range = false;
        let mut freq_map: HashMap<Vec<u8>, u64> = HashMap::new();
        let mut total_bytes = 0usize;

        for s in summaries {
            let cs = &s.cols[c];
            non_null[c] += cs.non_null_count;
            overflow |= cs.dict_overflow;
            int_ovf |= cs.int_overflow;
            if cs.has_int_range {
                has_range = true;
                lo = lo.min(cs.int_min);
                hi = hi.max(cs.int_max);
            }
            if !int_ovf {
                for &v in &cs.int_seen {
                    if !int_seen.contains(&v) {
                        if int_seen.len() < SIFT_P1_INT_CARD_CAP {
                            int_seen.push(v);
                        } else {
                            int_ovf = true;
                            break;
                        }
                    }
                }
            }
            if !overflow && spec.kinds[c] == ColKind::Str {
                for (bytes, freq) in &cs.dict_entries {
                    if let Some(cur) = freq_map.get_mut(bytes) {
                        *cur += *freq;
                    } else if freq_map.len() < SIFT_P1_GLOBAL_DICT_CAP
                        && total_bytes + bytes.len() <= SIFT_P1_GLOBAL_BYTES_CAP
                    {
                        total_bytes += bytes.len();
                        freq_map.insert(bytes.clone(), *freq);
                    } else {
                        overflow = true;
                        break;
                    }
                }
            }
        }

        if has_range {
            int_bounds[c] = Some((lo, hi));
        }
        int_card[c] = if int_ovf {
            u8::MAX
        } else {
            int_seen.len() as u8
        };

        if !overflow && spec.kinds[c] == ColKind::Str && !freq_map.is_empty() {
            let mut entries: Vec<(Vec<u8>, u64)> = freq_map.into_iter().collect();
            // Sort by descending frequency then lexicographically for deterministic coding.
            entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let mut vals = Vec::with_capacity(entries.len());
            let mut lookup = HashMap::with_capacity(entries.len());
            for (idx, (bytes, _)) in entries.into_iter().enumerate() {
                lookup.insert(bytes.clone(), idx as u32);
                vals.push(bytes);
            }
            dicts[c] = Some(vals);
            dict_lookup[c] = Some(lookup);
        }

        if c < 64 {
            if spec.kinds[c] == ColKind::Str && (overflow || non_null[c] > 0) {
                skip_colmask |= 1u64 << c;
            }
            if spec.kinds[c] == ColKind::Int && int_ovf && non_null[c] >= 64 {
                point_dir_colmask |= 1u64 << c;
            }
        }
    }

    BuildSharedCodecs {
        total_rows,
        non_null,
        int_card,
        int_bounds,
        dicts,
        dict_lookup,
        skip_colmask,
        point_dir_colmask,
    }
}

#[inline]
fn splitmix64(state: &mut u64) -> u64 {
    let out = sift_abi::hash::splitmix64(*state);
    *state = state.wrapping_add(sift_abi::hash::SIFT_FIB64);
    out
}
