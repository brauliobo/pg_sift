//! Exact distinct-value set codecs (all 11 `SIFT_PDIST_*` wire modes, retraction,
//! and dictionary remapping) plus HLL/KLL preagg sketch state wrapping
//! `sift_sketches::{Hll, Kll}` (`src/col/f2/preagg/{distinct.c,distinct_read.c,sketch.c}`).

use sift_codec::fmix64;
use sift_host::SiftError;
use sift_sketches::{Hll, Kll};

use crate::wire::{
    PreaggDistRef, PreaggSketchRef, PreaggSketchSpec, SIFT_PAG_DIST_BM_BITS,
    SIFT_PAG_DIST_LIST_MAX, SIFT_PAG_DIST_PACKED_MAX, SIFT_PDIST_C_ALL_ONE, SIFT_PDIST_C_FIXED,
    SIFT_PDIST_DICT_BM, SIFT_PDIST_EMPTY, SIFT_PDIST_I64_COUNTED, SIFT_PDIST_I64_DELTA,
    SIFT_PDIST_I64_DELTA_C, SIFT_PDIST_I64_FIXED, SIFT_PDIST_I64_LIST, SIFT_PDIST_INLINE_I64,
    SIFT_PDIST_INLINE_U32, SIFT_PDIST_MULT_SAT, SIFT_PDIST_OVERFLOW, SIFT_PDIST_U32_LIST,
    SketchKind, Span, corrupt, put_varint, unzigzag, varint_len, zigzag,
};

#[inline]
const fn mult_add(a: u32, b: u32) -> u32 {
    if a >= SIFT_PDIST_MULT_SAT - b {
        SIFT_PDIST_MULT_SAT
    } else {
        a + b
    }
}

/// In-memory distinct value accumulator for either integer values (with
/// multiplicities) or dictionary-coded strings (`SiftPreaggDistinct`).
///
/// Uses a flat `Vec<(i64, u32)>` with a lazy power-of-two open-addressed index
/// table (`0` = empty, `idx + 1` = occupied) instead of `BTreeMap` to avoid
/// per-insert node allocations on hot preagg merge/build paths.
#[derive(Clone, Debug, Default)]
pub struct DistinctSet {
    pub packed: bool,
    pub overflow: bool,
    entries: Vec<(i64, u32)>,
    slots: Vec<u32>,
    dict_bm: Vec<u8>,
}

impl PartialEq for DistinctSet {
    fn eq(&self, other: &Self) -> bool {
        if self.packed != other.packed
            || self.overflow != other.overflow
            || self.dict_bm != other.dict_bm
            || self.entries.len() != other.entries.len()
        {
            return false;
        }
        if self.entries == other.entries {
            return true;
        }
        let mut a = self.entries.clone();
        let mut b = other.entries.clone();
        a.sort_unstable_by_key(|&(v, _)| v);
        b.sort_unstable_by_key(|&(v, _)| v);
        a == b
    }
}

impl Eq for DistinctSet {}

impl DistinctSet {
    pub fn new(packed: bool) -> Self {
        Self {
            packed,
            overflow: false,
            entries: Vec::new(),
            slots: Vec::new(),
            dict_bm: Vec::new(),
        }
    }

    #[inline]
    pub fn entry_count(&self) -> usize {
        self.entries.len() + self.dict_bm.len()
    }

    fn rebuild_slots(&mut self, table_len: usize) {
        self.slots.clear();
        self.slots.resize(table_len, 0);
        let mask = table_len - 1;
        for (idx, &(v, _)) in self.entries.iter().enumerate() {
            let mut pos = (fmix64(v as u64) as usize) & mask;
            while self.slots[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            self.slots[pos] = (idx as u32) + 1;
        }
    }

    pub fn add_i64(&mut self, value: i64, count: u32) {
        if self.overflow || count == 0 {
            return;
        }
        if self.slots.is_empty() {
            for &mut (v, ref mut c) in &mut self.entries {
                if v == value {
                    *c = mult_add(*c, count);
                    return;
                }
            }
            let cap = if self.packed {
                SIFT_PAG_DIST_PACKED_MAX
            } else {
                SIFT_PAG_DIST_LIST_MAX
            };
            if self.entries.len() >= cap {
                self.overflow = true;
                return;
            }
            self.entries.push((value, count));
            if self.entries.len() >= 16 {
                self.rebuild_slots(64);
            }
            return;
        }

        let mask = self.slots.len() - 1;
        let mut pos = (fmix64(value as u64) as usize) & mask;
        loop {
            let slot = self.slots[pos];
            if slot == 0 {
                break;
            }
            let idx = (slot - 1) as usize;
            if self.entries[idx].0 == value {
                self.entries[idx].1 = mult_add(self.entries[idx].1, count);
                return;
            }
            pos = (pos + 1) & mask;
        }

        let cap = if self.packed {
            SIFT_PAG_DIST_PACKED_MAX
        } else {
            SIFT_PAG_DIST_LIST_MAX
        };
        if self.entries.len() >= cap {
            self.overflow = true;
            return;
        }
        let idx = self.entries.len();
        self.entries.push((value, count));
        if self.entries.len() * 2 >= self.slots.len() {
            let next_len = (self.slots.len() * 2).max(64);
            self.rebuild_slots(next_len);
        } else {
            self.slots[pos] = (idx as u32) + 1;
        }
    }

    pub fn add_dict_code(&mut self, code: u32, dict_len: u32) {
        if self.overflow {
            return;
        }
        if (dict_len as usize) > SIFT_PAG_DIST_BM_BITS || code >= dict_len {
            self.overflow = true;
            return;
        }
        let byte_idx = (code >> 3) as usize;
        if byte_idx >= self.dict_bm.len() {
            let need = (dict_len as usize).div_ceil(8);
            self.dict_bm.resize(need, 0);
        }
        self.dict_bm[byte_idx] |= 1u8 << (code & 7);
    }

    pub fn len_i64(&self) -> usize {
        self.entries.len()
    }

    pub fn iter_i64(&self) -> impl Iterator<Item = (i64, u32)> {
        let mut sorted = self.entries.clone();
        sorted.sort_unstable_by_key(|&(v, _)| v);
        sorted.into_iter()
    }

    /// Encodes this set into `dist`, returning its `PreaggDistRef` (`sift_preagg_distinct_write`).
    pub fn write_to(&self, dist: &mut Vec<u8>, dict_len: Option<u32>) -> PreaggDistRef {
        if let Some(dlen) = dict_len {
            return self.write_dict_set(dist, dlen);
        }
        if self.overflow {
            return PreaggDistRef {
                off: dist.len() as u32,
                len: 0,
                mode: SIFT_PDIST_OVERFLOW,
                count: 0,
            };
        }
        let mut sorted = self.entries.clone();
        sorted.sort_unstable_by_key(|&(v, _)| v);
        write_sorted_int_set(dist, sorted)
    }

    fn write_dict_set(&self, dist: &mut Vec<u8>, dict_len: u32) -> PreaggDistRef {
        let mut r = PreaggDistRef {
            off: dist.len() as u32,
            len: 0,
            mode: SIFT_PDIST_EMPTY,
            count: 0,
        };
        if self.overflow {
            r.mode = SIFT_PDIST_OVERFLOW;
            return r;
        }
        let bytes = (dict_len as usize).div_ceil(8);
        let cnt: usize = self.dict_bm.iter().map(|b| b.count_ones() as usize).sum();
        if cnt == 0 {
            return r;
        }
        if cnt == 1 {
            for (i, &b) in self.dict_bm.iter().enumerate() {
                if b != 0 {
                    r.off = (i as u32) * 8 + b.trailing_zeros();
                    r.len = 0;
                    r.mode = SIFT_PDIST_INLINE_U32;
                    r.count = 1;
                    return r;
                }
            }
        }
        if cnt <= SIFT_PAG_DIST_LIST_MAX && cnt * 4 < bytes {
            let start = dist.len();
            for (i, &b) in self.dict_bm.iter().enumerate() {
                let mut bits = b;
                while bits != 0 {
                    let tz = bits.trailing_zeros();
                    let code = (i as u32) * 8 + tz;
                    dist.extend_from_slice(&code.to_le_bytes());
                    bits &= bits - 1;
                }
            }
            r.mode = SIFT_PDIST_U32_LIST;
            r.len = (dist.len() - start) as u16;
            r.count = cnt as u8;
            return r;
        }
        if bytes <= usize::from(u16::MAX) {
            let start = dist.len();
            let keep = self.dict_bm.len().min(bytes);
            dist.extend_from_slice(&self.dict_bm[..keep]);
            if keep < bytes {
                dist.resize(dist.len() + (bytes - keep), 0);
            }
            r.mode = SIFT_PDIST_DICT_BM;
            r.len = (dist.len() - start) as u16;
            return r;
        }
        r.mode = SIFT_PDIST_OVERFLOW;
        r
    }
}

/// Writes an ascending sequence of `(value, mult)` pairs matching `SiftPreaggSetWriter` in `distinct.c`.
pub fn write_sorted_int_set<I>(dist: &mut Vec<u8>, items: I) -> PreaggDistRef
where
    I: IntoIterator<Item = (i64, u32)>,
{
    let items: Vec<(i64, u32)> = items.into_iter().filter(|&(_, m)| m != 0).collect();
    let off = dist.len() as u32;
    if items.is_empty() {
        return PreaggDistRef {
            off,
            len: 0,
            mode: SIFT_PDIST_EMPTY,
            count: 0,
        };
    }

    let n = items.len();
    let mut delta_bytes = 0usize;
    let mut mult_bytes = 0usize;
    let mut all_one = true;
    let mut saturated = false;
    let mut prev = 0i64;
    for (i, &(v, mult)) in items.iter().enumerate() {
        let enc = if i == 0 {
            zigzag(v)
        } else {
            (v as u64).wrapping_sub(prev as u64)
        };
        delta_bytes += varint_len(enc);
        if mult == SIFT_PDIST_MULT_SAT {
            saturated = true;
        } else {
            mult_bytes += varint_len(u64::from(mult));
        }
        all_one &= mult == 1;
        prev = v;
    }

    let (first_v, first_m) = items[0];
    if n == 1
        && first_v >= i64::from(i32::MIN)
        && first_v <= i64::from(i32::MAX)
        && (first_m <= 2 || saturated)
    {
        return PreaggDistRef {
            off: (first_v as i32) as u32,
            len: 0,
            mode: SIFT_PDIST_INLINE_I64,
            count: first_m.min(3) as u8,
        };
    }

    let fixed_bytes = n * 8;
    let two_bit = saturated || all_one;
    let nmult = if all_one {
        0
    } else if two_bit {
        n.div_ceil(4)
    } else {
        mult_bytes
    };
    let fixed = fixed_bytes < delta_bytes;
    let hdr_len = 1 + if n > 63 { varint_len(n as u64) } else { 0 };
    if hdr_len + fixed_bytes.min(delta_bytes) + nmult > usize::from(u16::MAX) {
        return PreaggDistRef {
            off,
            len: 0,
            mode: SIFT_PDIST_OVERFLOW,
            count: 0,
        };
    }

    let mode = if two_bit {
        SIFT_PDIST_I64_DELTA_C
    } else {
        SIFT_PDIST_I64_COUNTED
    };
    let start = dist.len();
    let hdr = (if all_one { SIFT_PDIST_C_ALL_ONE } else { 0 })
        | (if fixed { SIFT_PDIST_C_FIXED } else { 0 })
        | if n <= 63 { (n as u8) << 2 } else { 0 };
    dist.push(hdr);
    if n > 63 {
        put_varint(dist, n as u64);
    }

    let mut last = 0i64;
    for (i, &(v, mult)) in items.iter().enumerate() {
        if fixed {
            dist.extend_from_slice(&v.to_le_bytes());
        } else {
            let enc = if i == 0 {
                zigzag(v)
            } else {
                (v as u64).wrapping_sub(last as u64)
            };
            put_varint(dist, enc);
        }
        if mode == SIFT_PDIST_I64_COUNTED {
            put_varint(dist, u64::from(mult));
        }
        last = v;
    }

    if mode == SIFT_PDIST_I64_DELTA_C && nmult != 0 {
        let mut mbits = 0u8;
        for (i, &(_, mult)) in items.iter().enumerate() {
            mbits |= (mult.min(3) as u8) << ((i & 3) * 2);
            if (i & 3) == 3 {
                dist.push(mbits);
                mbits = 0;
            }
        }
        if (n & 3) != 0 {
            dist.push(mbits);
        }
    }

    PreaggDistRef {
        off,
        len: (dist.len() - start) as u16,
        mode,
        count: if n <= 255 { n as u8 } else { 0 },
    }
}

/// Decodes an integer distinct set into `(value, multiplicity)` pairs (`distinct_read.c`).
pub fn decode_int_distinct(r: &PreaggDistRef, bytes: &[u8]) -> Result<Vec<(i64, u32)>, SiftError> {
    let mode = r.base_mode();
    if mode == SIFT_PDIST_EMPTY {
        return Ok(Vec::new());
    }
    if mode == SIFT_PDIST_INLINE_I64 {
        if r.len != 0 || r.count == 0 || r.count > 3 {
            return Err(corrupt("invalid inline i64 distinct ref"));
        }
        let mult = if r.count == 3 {
            SIFT_PDIST_MULT_SAT
        } else {
            u32::from(r.count)
        };
        return Ok(vec![(i64::from(r.off as i32), mult)]);
    }
    if bytes.len() < usize::from(r.len) {
        return Err(corrupt("truncated distinct set bytes"));
    }
    let slice = &bytes[..usize::from(r.len)];

    let (n, fixed, all_one, val_slice, counts_slice): (usize, bool, bool, &[u8], Option<&[u8]>) =
        match mode {
            SIFT_PDIST_I64_LIST => {
                let cnt = usize::from(r.count);
                let nmult = cnt.div_ceil(4);
                if cnt == 0 || cnt > SIFT_PAG_DIST_LIST_MAX || cnt * 8 + nmult > slice.len() {
                    return Err(corrupt("invalid I64_LIST distinct set"));
                }
                (
                    cnt,
                    true,
                    false,
                    &slice[..cnt * 8],
                    Some(&slice[cnt * 8..cnt * 8 + nmult]),
                )
            }
            SIFT_PDIST_I64_DELTA_C | SIFT_PDIST_I64_COUNTED => {
                let mut sp = Span::new(slice);
                let hdr = sp.read_u8().ok_or_else(|| corrupt("distinct hdr"))?;
                let fixed = (hdr & SIFT_PDIST_C_FIXED) != 0;
                let mut n = usize::from(hdr >> 2);
                if n == 0 {
                    n = sp.read_varint32().ok_or_else(|| corrupt("distinct n"))? as usize;
                }
                if n == 0
                    || n > SIFT_PAG_DIST_PACKED_MAX
                    || (r.count != 0 && n <= 255 && n != usize::from(r.count))
                {
                    return Err(corrupt("invalid compact distinct set count"));
                }
                let one = (hdr & SIFT_PDIST_C_ALL_ONE) != 0;
                if mode == SIFT_PDIST_I64_COUNTED {
                    if one {
                        return Err(corrupt("I64_COUNTED with ALL_ONE flag"));
                    }
                    (n, fixed, false, sp.rest(), None)
                } else if one {
                    (n, fixed, true, sp.rest(), None)
                } else {
                    let nmult = n.div_ceil(4);
                    let rest = sp.rest();
                    if rest.len() < nmult {
                        return Err(corrupt("truncated distinct mult tail"));
                    }
                    let split = rest.len() - nmult;
                    (n, fixed, false, &rest[..split], Some(&rest[split..]))
                }
            }
            SIFT_PDIST_I64_DELTA | SIFT_PDIST_I64_FIXED => {
                let mut sp = Span::new(slice);
                let n = usize::from(sp.read_u16_le().ok_or_else(|| corrupt("distinct n16"))?);
                let nmult = n.div_ceil(4);
                let rest = sp.rest();
                if n <= SIFT_PAG_DIST_LIST_MAX
                    || n > SIFT_PAG_DIST_PACKED_MAX
                    || rest.len() < 8 + nmult
                {
                    return Err(corrupt("invalid legacy packed distinct set"));
                }
                let split = rest.len() - nmult;
                (
                    n,
                    mode == SIFT_PDIST_I64_FIXED,
                    false,
                    &rest[..split],
                    Some(&rest[split..]),
                )
            }
            _ => return Err(corrupt("unexpected distinct mode for integer decode")),
        };

    let mut sp = Span::new(val_slice);
    let mut out = Vec::with_capacity(n);
    let mut last = 0i64;
    for i in 0..n {
        let v = if fixed || (i == 0 && mode == SIFT_PDIST_I64_DELTA) {
            sp.read_u64_le()
                .ok_or_else(|| corrupt("distinct fixed val"))? as i64
        } else {
            let z = sp.read_varint().ok_or_else(|| corrupt("distinct varint"))?;
            if i == 0 {
                unzigzag(z)
            } else {
                (last as u64).wrapping_add(z) as i64
            }
        };
        let mult = if mode == SIFT_PDIST_I64_COUNTED {
            let exact = sp.read_varint().ok_or_else(|| corrupt("distinct mult"))?;
            if exact == 0 || exact >= u64::from(SIFT_PDIST_MULT_SAT) {
                return Err(corrupt("invalid exact distinct multiplicity"));
            }
            exact as u32
        } else if all_one {
            1
        } else if let Some(cs) = counts_slice {
            let code = (cs[i >> 2] >> ((i & 3) * 2)) & 3;
            if code == 3 {
                SIFT_PDIST_MULT_SAT
            } else {
                u32::from(code)
            }
        } else {
            return Err(corrupt("missing multiplicity stream"));
        };
        if i != 0 && v <= last {
            return Err(corrupt("non-ascending distinct values"));
        }
        if mult == 0 && mode != SIFT_PDIST_I64_LIST {
            return Err(corrupt("zero multiplicity in distinct set"));
        }
        last = v;
        out.push((v, mult));
    }
    if !sp.is_empty() {
        return Err(corrupt("trailing bytes in distinct set"));
    }
    Ok(out)
}

/// Decodes any distinct set (integer or dictionary-coded) into its distinct `i64` values
/// (`sift_preagg_dist_decode`).
pub fn decode_distinct_values(r: &PreaggDistRef, bytes: &[u8]) -> Result<Vec<i64>, SiftError> {
    let mode = r.base_mode();
    match mode {
        SIFT_PDIST_EMPTY | SIFT_PDIST_OVERFLOW => Ok(Vec::new()),
        SIFT_PDIST_INLINE_I64 => Ok(vec![i64::from(r.off as i32)]),
        SIFT_PDIST_INLINE_U32 => Ok(vec![i64::from(r.off)]),
        SIFT_PDIST_U32_LIST => {
            if usize::from(r.len) > bytes.len() || (r.len & 3) != 0 {
                return Err(corrupt("invalid U32_LIST distinct set"));
            }
            let n = usize::from(r.len) / 4;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let p = i * 4;
                let code = u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]);
                out.push(i64::from(code));
            }
            Ok(out)
        }
        SIFT_PDIST_DICT_BM => {
            if usize::from(r.len) > bytes.len() {
                return Err(corrupt("truncated DICT_BM distinct set"));
            }
            let mut out = Vec::new();
            for (i, &b) in bytes[..usize::from(r.len)].iter().enumerate() {
                let mut bits = b;
                while bits != 0 {
                    let tz = bits.trailing_zeros();
                    out.push(i64::from((i as u32) * 8 + tz));
                    bits &= bits - 1;
                }
            }
            Ok(out)
        }
        _ if PreaggDistRef::is_integer_mode(mode) => {
            let pairs = decode_int_distinct(r, bytes)?;
            Ok(pairs
                .into_iter()
                .filter(|&(_, m)| m != 0)
                .map(|(v, _)| v)
                .collect())
        }
        _ => Err(corrupt("unknown distinct set mode")),
    }
}

/// Retracts sorted `taken` integer values from an encoded distinct set
/// (`sift_preagg_distinct_retract`). Returns `(new_ref, saturated_touched)`.
pub fn retract_int_distinct(
    out_dist: &mut Vec<u8>,
    r: &PreaggDistRef,
    bytes: &[u8],
    taken: &[i64],
) -> Result<(PreaggDistRef, bool), SiftError> {
    let pairs = decode_int_distinct(r, bytes)?;
    let mut kept = Vec::with_capacity(pairs.len());
    let mut t = 0usize;
    let mut sat_touched = false;
    for (v, mut m) in pairs {
        let mut k = 0u32;
        while t < taken.len() && taken[t] == v {
            k += 1;
            t += 1;
        }
        if m == SIFT_PDIST_MULT_SAT && k > 0 {
            sat_touched = true;
            if k > 2 {
                return Err(SiftError::InvalidParam {
                    msg: "cannot retract > 2 copies from saturated distinct entry".to_owned(),
                });
            }
        } else if k > m {
            return Err(SiftError::InvalidParam {
                msg: "retraction count exceeds distinct multiplicity".to_owned(),
            });
        } else {
            m -= k;
        }
        if m != 0 {
            kept.push((v, m));
        }
    }
    if t != taken.len() {
        return Err(SiftError::InvalidParam {
            msg: "retracted distinct value not present in set".to_owned(),
        });
    }
    let new_ref = write_sorted_int_set(out_dist, kept);
    Ok((new_ref, sat_touched))
}

/// Remaps dictionary codes inside a distinct set using `remap` (`sift_preagg_distinct_remap`).
pub fn remap_dict_distinct(
    out_dist: &mut Vec<u8>,
    r: &PreaggDistRef,
    bytes: &[u8],
    remap: &[u32],
    new_dict_len: u32,
) -> Result<PreaggDistRef, SiftError> {
    let mode = r.base_mode();
    if mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW {
        return Ok(*r);
    }
    let vals = decode_distinct_values(r, bytes)?;
    let mut set = DistinctSet::new(true);
    for v in vals {
        let old = usize::try_from(v).map_err(|_| corrupt("negative dict code"))?;
        let new_code = *remap
            .get(old)
            .ok_or_else(|| corrupt("dict code out of remap bounds"))?;
        set.add_dict_code(new_code, new_dict_len);
    }
    Ok(set.write_to(out_dist, Some(new_dict_len)))
}

/// Typed preagg sketch accumulator wrapping `sift_sketches::{Hll, Kll}` (`SiftPreaggSketch`).
#[derive(Clone, Debug, Default)]
pub enum SketchState {
    #[default]
    Empty,
    Hll(Hll),
    Kll(Kll),
}

impl SketchState {
    pub fn add_hll_hash(&mut self, hash: u64) {
        match self {
            Self::Hll(h) => h.add_hash(hash),
            _ => {
                let mut h = Hll::new();
                h.add_hash(hash);
                *self = Self::Hll(h);
            }
        }
    }

    pub fn add_kll_f64(&mut self, k: u16, value: f64) -> Result<(), SiftError> {
        if !value.is_finite() {
            return Ok(());
        }
        match self {
            Self::Kll(kll) => {
                kll.add_f64(value);
            }
            _ => {
                let mut kll = Kll::new(k)?;
                kll.add_f64(value);
                *self = Self::Kll(kll);
            }
        }
        Ok(())
    }

    /// Merges a serialized HLL or KLL blob into `self` (`sift_preagg_sketch_merge`).
    pub fn merge_blob(&mut self, spec: &PreaggSketchSpec, blob: &[u8]) -> Result<(), SiftError> {
        if blob.is_empty() {
            return Ok(());
        }
        let kind = SketchKind::from_u16(spec.kind).ok_or_else(|| corrupt("unknown sketch kind"))?;
        if !kind.is_kll() {
            Hll::check_blob(blob)?;
            match self {
                Self::Hll(h) => h.merge_blob(blob)?,
                _ => {
                    let h = Hll::decode(blob)?;
                    *self = Self::Hll(h);
                }
            }
            return Ok(());
        }
        let decoded = Kll::decode(blob)?;
        if decoded.k() != spec.k {
            return Err(corrupt("KLL sketch parameter k mismatch"));
        }
        match self {
            Self::Kll(kll) => {
                if u64::MAX - kll.count() < decoded.count() {
                    return Err(corrupt("KLL sketch count overflow"));
                }
                kll.merge(&decoded);
            }
            _ => {
                *self = Self::Kll(decoded);
            }
        }
        Ok(())
    }

    /// Appends the encoded sketch blob into `dist` and returns its `PreaggSketchRef`.
    pub fn write_to(&self, dist: &mut Vec<u8>) -> PreaggSketchRef {
        match self {
            Self::Empty => PreaggSketchRef::default(),
            Self::Hll(h) => {
                let off = dist.len() as u32;
                if !h.encode_into(dist) {
                    return PreaggSketchRef::default();
                }
                let len = (dist.len() as u32) - off;
                PreaggSketchRef { off, len }
            }
            Self::Kll(kll) => {
                if kll.is_empty() {
                    return PreaggSketchRef::default();
                }
                let off = dist.len() as u32;
                let bytes = kll.encode();
                dist.extend_from_slice(&bytes);
                PreaggSketchRef {
                    off,
                    len: bytes.len() as u32,
                }
            }
        }
    }
}
