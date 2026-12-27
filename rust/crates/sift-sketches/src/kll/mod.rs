//! KLL quantile sketch (`KLL1`) and `SEC_KLL` (`KLS1`) section codec with 100%
//! on-disk wire parity with `src/col/kll.h` and `src/col/kll.c`.
//!
//! Wire formats (all multi-byte integers little-endian):
//! - **`KLL1` blob**:
//!   - 56-byte header:
//!     - `[0..4]`: magic `0x4B4C_4C31` (LE)
//!     - `[4..6]`: `k` (`u16`, `64..=1024`)
//!     - `[6]`: version (`1`)
//!     - `[7]`: `nlevels` (`1..=48`)
//!     - `[8..16]`: `n` (`u64`)
//!     - `[16..24]`: `min` (`f64`, `0` bits when `n == 0`)
//!     - `[24..32]`: `max` (`f64`, `0` bits when `n == 0`)
//!     - `[32..40]`: `rng` (`u64`)
//!     - `[40..48]`: `parity_bits` (`u64`)
//!     - `[48..52]`: `nitems` (`u32`)
//!     - `[52..56]`: CRC32C (`0x82F6_3B78`, initial `!0`, final `!`, computed with `[52..56]` zeroed)
//!   - `level_cnt[nlevels]` (`u16` LE each), zero-padded to 8 bytes.
//!   - `items[nitems]` (`f64` LE each), ascending within each level, no NaN, no `-0.0`,
//!     all within `[min, max]`, total weight `sum(cnt[l] << l) == n`.
//! - **`SEC_KLL` (`KLS1`) section**:
//!   - 16-byte header: `[magic=0x3153_4C4B, version=1 (u16), nentries (u16), total_len (u32), crc32c (u32)]`
//!     where `crc32c` covers `[0 .. 16 + nentries * 24]` with `[12..16]` zeroed.
//!   - Directory: `nentries` × 24-byte entries strictly ascending by `(col, granule)`.
//!   - Tightly packed 8-byte-aligned `KLL1` payloads with zero padding.

use sift_abi::align::align8;
mod sec;
mod spec;
mod wire;

use sift_host::SiftError;

pub use sec::{KllSecEntry, KllSecInput, sec_build, sec_check, sec_find};
pub use spec::{KllSpecCol, parse_sketch_spec};

/// Wire blob magic (`SIFT_KLL_MAGIC`, written LE).
pub const KLL_MAGIC: u32 = 0x4B4C_4C31;
/// Wire blob version (`SIFT_KLL_VERSION`).
pub const KLL_VERSION: u8 = 1;
/// Minimum allowed `k` (`SIFT_KLL_K_MIN`).
pub const KLL_K_MIN: u16 = 64;
/// Default `k` (`SIFT_KLL_K_DEFAULT`).
pub const KLL_K_DEFAULT: u16 = 200;
/// Maximum allowed `k` (`SIFT_KLL_K_MAX`).
pub const KLL_K_MAX: u16 = 1024;
/// Minimum capacity per level (`SIFT_KLL_MIN_LEVEL_CAP`).
pub const KLL_MIN_LEVEL_CAP: u32 = 8;
/// Maximum number of levels (`SIFT_KLL_MAX_LEVELS`).
pub const KLL_MAX_LEVELS: usize = 48;
/// Wire header length in bytes (`SIFT_KLL_WIRE_HDR`).
pub const KLL_WIRE_HDR_LEN: usize = 56;
/// Maximum wire size of a `KLL1` blob (`SIFT_KLL_WIRE_MAX`).
pub const KLL_WIRE_MAX_LEN: usize = KLL_WIRE_HDR_LEN
    + 2 * KLL_MAX_LEVELS
    + 8
    + 8 * (3 * KLL_K_MAX as usize + KLL_MIN_LEVEL_CAP as usize * KLL_MAX_LEVELS);

/// `SEC_KLL` section magic (`SIFT_KLL_SEC_MAGIC`, written LE -> `b"KLS1"`).
pub const KLL_SEC_MAGIC: u32 = 0x3153_4C4B;
/// `SEC_KLL` section version (`SIFT_KLL_SEC_VERSION`).
pub const KLL_SEC_VERSION: u16 = 1;
/// `SEC_KLL` header length in bytes (`SIFT_KLL_SEC_HDR`).
pub const KLL_SEC_HDR_LEN: usize = 16;
/// `SEC_KLL` directory entry length in bytes (`SIFT_KLL_SEC_ENTRY`).
pub const KLL_SEC_ENTRY_LEN: usize = 24;
/// Maximum entries in a `SEC_KLL` section (`SIFT_KLL_SEC_MAX_ENTRIES`).
pub const KLL_SEC_MAX_ENTRIES: usize = 4096;
/// Maximum KLL columns per part (`SIFT_KLL_COLUMNS_PER_PART`).
pub const KLL_COLUMNS_PER_PART: usize = 256;
/// Granule sentinel for a whole-part sketch (`SIFT_KLL_WHOLE_PART`).
pub const KLL_WHOLE_PART: u32 = u32::MAX;

const KLL_SEED: u64 = 0x9E37_79B9_7F4A_7C15;
const CRC32C_POLY: u32 = 0x82F6_3B78;

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut b = 0;
        while b < 8 {
            c = (c >> 1) ^ (CRC32C_POLY & 0u32.wrapping_sub(c & 1));
            b += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

#[inline]
fn splitmix64_next(st: &mut u64) -> u64 {
    *st = st.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *st;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline]
fn crc32c_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = (crc >> 8) ^ CRC32C_TABLE[((crc as u8) ^ b) as usize];
    }
    crc
}

/// Computes CRC32C over `data`, treating the 4-byte checksum field at `crc_off..crc_off+4`
/// (within the first `hdr` bytes) as zero. Matches C `crc_with_hole`.
pub(crate) fn crc32c_with_hole(data: &[u8], hdr: usize, crc_off: usize) -> u32 {
    debug_assert!(hdr <= data.len());
    debug_assert!(crc_off + 4 <= hdr);
    let mut crc = !0u32;
    crc = crc32c_update(crc, &data[..crc_off]);
    crc = crc32c_update(crc, &[0u8; 4]);
    crc = crc32c_update(crc, &data[crc_off + 4..hdr]);
    !crc32c_update(crc, &data[hdr..])
}

fn fill_caps(k: u32, nlevels: usize, by_depth: &mut [u32; KLL_MAX_LEVELS]) -> u32 {
    let mut c = k;
    let mut sum = 0u32;
    for slot in by_depth.iter_mut().take(nlevels) {
        *slot = c.max(KLL_MIN_LEVEL_CAP);
        sum += *slot;
        c = (2 * c).div_ceil(3);
    }
    sum
}

pub(super) fn total_cap(k: u32, nlevels: usize) -> u32 {
    let mut by_depth = [0u32; KLL_MAX_LEVELS];
    fill_caps(k, nlevels, &mut by_depth)
}

fn merge_sorted(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i] <= b[j] {
            out.push(a[i]);
            i += 1;
        } else {
            out.push(b[j]);
            j += 1;
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

pub(super) fn corrupt(msg: &'static str) -> SiftError {
    SiftError::CorruptData {
        msg: msg.to_owned(),
        detail: String::new(),
    }
}

pub(super) fn invalid_param(msg: &'static str) -> SiftError {
    SiftError::InvalidParam {
        msg: msg.to_owned(),
    }
}

/// KLL quantile sketch over `f64` values (with `i64` convenience ingestion).
#[derive(Clone, Debug)]
pub struct Kll {
    pub(super) k: u16,
    pub(super) l0_sorted: bool,
    pub(super) n: u64,
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) rng: u64,
    pub(super) parity_bits: u64,
    pub(super) tcap: u32,
    pub(super) levels: Vec<Vec<f64>>,
}

impl Default for Kll {
    fn default() -> Self {
        let mut rng = KLL_SEED ^ u64::from(KLL_K_DEFAULT);
        let parity_bits = splitmix64_next(&mut rng);
        Self {
            k: KLL_K_DEFAULT,
            l0_sorted: true,
            n: 0,
            min: 0.0,
            max: 0.0,
            rng,
            parity_bits,
            tcap: total_cap(u32::from(KLL_K_DEFAULT), 1),
            levels: vec![Vec::new()],
        }
    }
}

impl Kll {
    /// Creates an empty KLL sketch with parameter `k` (`64..=1024`) and seed `0`
    /// (matching `sift_kll_init`).
    pub fn new(k: u16) -> Result<Self, SiftError> {
        Self::with_seed(k, 0)
    }

    /// Creates an empty KLL sketch with parameter `k` (`64..=1024`) and explicit `seed`
    /// (matching `sift_kll_init_seeded`).
    pub fn with_seed(k: u16, seed: u64) -> Result<Self, SiftError> {
        if !(KLL_K_MIN..=KLL_K_MAX).contains(&k) {
            return Err(invalid_param("KLL k must be between 64 and 1024"));
        }
        let mut rng = KLL_SEED ^ seed ^ u64::from(k);
        let parity_bits = splitmix64_next(&mut rng);
        Ok(Self {
            k,
            l0_sorted: true,
            n: 0,
            min: 0.0,
            max: 0.0,
            rng,
            parity_bits,
            tcap: total_cap(u32::from(k), 1),
            levels: vec![Vec::new()],
        })
    }

    /// Sketch accuracy parameter `k`.
    pub fn k(&self) -> u16 {
        self.k
    }

    /// Total number of non-NaN values ingested.
    pub fn count(&self) -> u64 {
        self.n
    }

    /// Returns `true` if no values have been ingested.
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// Number of active levels (`1..=48`).
    pub fn nlevels(&self) -> usize {
        self.levels.len()
    }

    /// Exact minimum observed value, or `None` if empty.
    pub fn min(&self) -> Option<f64> {
        (self.n > 0).then_some(self.min)
    }

    /// Exact maximum observed value, or `None` if empty.
    pub fn max(&self) -> Option<f64> {
        (self.n > 0).then_some(self.max)
    }

    /// Current RNG state word (for wire parity inspection).
    pub fn rng_state(&self) -> u64 {
        self.rng
    }

    /// Current compaction parity bitmask (for wire parity inspection).
    pub fn parity_bits(&self) -> u64 {
        self.parity_bits
    }

    /// Total number of retained items across all levels (matching `sift_kll_size`).
    pub fn size(&self) -> u32 {
        self.levels.iter().map(|lvl| lvl.len() as u32).sum()
    }

    /// Sum of item weights across all levels; equals [`Self::count`] by invariant
    /// (matching `sift_kll_weight`).
    pub fn weight(&self) -> u64 {
        let mut w = 0u64;
        for h in (0..self.levels.len()).rev() {
            w = 2 * w + self.levels[h].len() as u64;
        }
        w
    }

    /// Exact byte length of the `KLL1` wire encoding (matching `sift_kll_wire_size`).
    pub fn wire_size(&self) -> usize {
        KLL_WIRE_HDR_LEN + align8(2 * self.levels.len()) + 8 * (self.size() as usize)
    }

    /// Ingests an `f64` value. Returns `false` if `v` is `NaN` (matching `sift_kll_add`).
    /// Normalizes `-0.0` to `+0.0`.
    pub fn add_f64(&mut self, mut v: f64) -> bool {
        if v.is_nan() {
            return false;
        }
        if v == 0.0 {
            v = 0.0;
        }
        if self.n == 0 {
            self.min = v;
            self.max = v;
        } else if v < self.min {
            self.min = v;
        } else if v > self.max {
            self.max = v;
        }

        if let Some(&last) = self.levels[0].last()
            && v < last
        {
            self.l0_sorted = false;
        }
        self.levels[0].push(v);
        self.n += 1;
        if self.size() >= self.tcap {
            self.compress();
        }
        true
    }

    /// Ingests an `i64` value (converted to `f64`).
    pub fn add_i64(&mut self, v: i64) {
        let _ = self.add_f64(v as f64);
    }

    fn level_to_compact(&self) -> Option<usize> {
        let mut by_depth = [0u32; KLL_MAX_LEVELS];
        let nlevels = self.levels.len();
        let top = if nlevels == KLL_MAX_LEVELS {
            nlevels - 1
        } else {
            nlevels
        };
        fill_caps(u32::from(self.k), nlevels, &mut by_depth);
        (0..top).find(|&h| (self.levels[h].len() as u32) >= by_depth[nlevels - 1 - h])
    }

    fn compact_level(&mut self, h: usize) {
        let par = ((self.parity_bits >> h) & 1) as usize;
        self.parity_bits ^= 1u64 << h;
        if h == 0 && !self.l0_sorted {
            self.levels[0].sort_unstable_by(f64::total_cmp);
        }
        if h + 1 == self.levels.len() {
            self.levels.push(Vec::new());
            self.tcap = total_cap(u32::from(self.k), self.levels.len());
        }
        let sz = self.levels[h].len();
        let left = sz & 1;
        let count = sz >> 1;
        let keep = if left != 0 {
            Some(self.levels[h][0])
        } else {
            None
        };
        let mut picks = Vec::with_capacity(count);
        let start = left + par;
        for j in 0..count {
            picks.push(self.levels[h][start + 2 * j]);
        }
        self.levels[h].clear();
        if let Some(v) = keep {
            self.levels[h].push(v);
        }
        let merged = merge_sorted(&picks, &self.levels[h + 1]);
        self.levels[h + 1] = merged;
        if h == 0 {
            self.l0_sorted = true;
        }
    }

    fn compress(&mut self) {
        while self.size() >= self.tcap {
            let Some(h) = self.level_to_compact() else {
                break;
            };
            self.compact_level(h);
        }
    }

    /// Merges `src` into `self`, keeping the maximum `k` and `self`'s generator
    /// (exact parity with `sift_kll_merge`).
    pub fn merge(&mut self, src: &Self) {
        if src.n == 0 {
            return;
        }
        let nl = self.levels.len().max(src.levels.len());
        self.levels.resize_with(nl, Vec::new);

        self.l0_sorted = self.l0_sorted
            && src.l0_sorted
            && (self.levels[0].is_empty()
                || src.levels[0].is_empty()
                || self.levels[0][self.levels[0].len() - 1] <= src.levels[0][0]);
        self.levels[0].extend_from_slice(&src.levels[0]);

        for h in 1..nl {
            let src_lvl: &[f64] = if h < src.levels.len() {
                &src.levels[h]
            } else {
                &[]
            };
            if !src_lvl.is_empty() {
                if self.levels[h].is_empty() {
                    self.levels[h].extend_from_slice(src_lvl);
                } else {
                    self.levels[h] = merge_sorted(&self.levels[h], src_lvl);
                }
            }
        }

        if self.n == 0 {
            self.min = src.min;
            self.max = src.max;
        } else {
            if src.min < self.min {
                self.min = src.min;
            }
            if src.max > self.max {
                self.max = src.max;
            }
        }
        self.k = self.k.max(src.k);
        self.n += src.n;
        self.tcap = total_cap(u32::from(self.k), nl);
        self.compress();
    }

    fn weighted_view(&self) -> Vec<(f64, u64)> {
        let m = self.size() as usize;
        let mut view = Vec::with_capacity(m);
        for (h, lvl) in self.levels.iter().enumerate() {
            let w = 1u64 << h;
            for &v in lvl {
                view.push((v, w));
            }
        }
        view.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut run = 0u64;
        for item in &mut view {
            run += item.1;
            item.1 = run;
        }
        view
    }

    fn quantile_from_view(&self, view: &[(f64, u64)], p: f64) -> f64 {
        if p == 0.0 {
            return self.min;
        }
        if p == 1.0 {
            return self.max;
        }
        let target = p * (self.n as f64);
        let mut lo = 0usize;
        let mut hi = view.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if (view[mid].1 as f64) >= target {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let v = view[lo.min(view.len() - 1)].0;
        v.clamp(self.min, self.max)
    }

    /// Computes a single quantile at rank `p` in `[0.0, 1.0]`.
    pub fn quantile(&self, p: f64) -> Result<f64, SiftError> {
        let res = self.quantiles(&[p])?;
        Ok(res[0])
    }

    fn validated_weighted_view(&self, ps: &[f64]) -> Result<Vec<(f64, u64)>, SiftError> {
        for &p in ps {
            if !(0.0..=1.0).contains(&p) {
                return Err(invalid_param("quantile p must lie in [0, 1]"));
            }
        }
        if self.n == 0 {
            return Err(invalid_param(
                "cannot compute quantiles of an empty KLL sketch",
            ));
        }
        Ok(self.weighted_view())
    }

    /// Computes quantiles for all ranks `ps` in `[0.0, 1.0]`
    /// (exact parity with `sift_kll_quantiles`).
    pub fn quantiles(&self, ps: &[f64]) -> Result<Vec<f64>, SiftError> {
        let view = self.validated_weighted_view(ps)?;
        Ok(ps
            .iter()
            .map(|&p| self.quantile_from_view(&view, p))
            .collect())
    }

    /// Computes quantiles excluding any values in `excluded`
    /// (exact parity with `sift_kll_quantiles_without`).
    pub fn quantiles_without(&self, excluded: &[f64], ps: &[f64]) -> Result<Vec<f64>, SiftError> {
        let view = self.validated_weighted_view(ps)?;
        let m = view.len();
        let mut weights = Vec::with_capacity(m);
        let mut left = 0.0_f64;
        for i in 0..m {
            let w = if excluded.contains(&view[i].0) {
                0.0
            } else {
                (view[i].1 - if i > 0 { view[i - 1].1 } else { 0 }) as f64
            };
            weights.push(w);
            left += w;
        }
        if left <= 0.0 {
            return Err(invalid_param("no values remain after exclusions"));
        }
        let mut first = 0usize;
        while weights[first] <= 0.0 {
            first += 1;
        }
        let mut last = m - 1;
        while weights[last] <= 0.0 {
            last -= 1;
        }
        let mut out = Vec::with_capacity(ps.len());
        for &p in ps {
            let v = if p == 0.0 {
                if first == 0 && !excluded.contains(&self.min) {
                    self.min
                } else {
                    view[first].0
                }
            } else if p == 1.0 {
                if last == m - 1 && !excluded.contains(&self.max) {
                    self.max
                } else {
                    view[last].0
                }
            } else {
                let target = p * left;
                let mut run = 0.0_f64;
                let mut chosen = view[last].0;
                for i in first..=last {
                    run += weights[i];
                    if run >= target {
                        chosen = view[i].0;
                        break;
                    }
                }
                chosen
            };
            out.push(v);
        }
        Ok(out)
    }

    /// Evaluates the empirical inclusive CDF `P(X <= x)` at each split point in `split_points`.
    pub fn cdf(&self, split_points: &[f64]) -> Result<Vec<f64>, SiftError> {
        if self.n == 0 {
            return Err(invalid_param("cannot compute CDF of an empty KLL sketch"));
        }
        for &x in split_points {
            if x.is_nan() {
                return Err(invalid_param("CDF split point must not be NaN"));
            }
        }
        let view = self.weighted_view();
        let inv_n = 1.0_f64 / (self.n as f64);
        let mut out = Vec::with_capacity(split_points.len());
        for &raw_x in split_points {
            let x = if raw_x == 0.0 { 0.0 } else { raw_x };
            if x < self.min {
                out.push(0.0);
            } else if x >= self.max {
                out.push(1.0);
            } else {
                // Upper bound: first index with view[idx].0 > x
                let pos = view.partition_point(|&(v, _)| v <= x);
                let cum_w = if pos == 0 { 0 } else { view[pos - 1].1 };
                out.push(((cum_w as f64) * inv_n).clamp(0.0, 1.0));
            }
        }
        Ok(out)
    }
}

/// Checks whether `dirty` out of `rows` is at most `ppm` parts per million
/// (exact parity with `sift_kll_dirty_ok`, overflow-free).
pub fn dirty_ok(rows: u64, dirty: u64, ppm: u32) -> bool {
    let allowed = (u128::from(rows) * u128::from(ppm)) / 1_000_000;
    u128::from(dirty) <= allowed
}
