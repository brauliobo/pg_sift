//! Safe Rust state machines for ordered-set aggregates (`agg/osa/{mode,ship,round}.c`)
//! and ordered group output (`agg/group/order.c`).

use std::sync::OnceLock;

use crate::pg::{
    BOOLOID, DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};
use sift_host::SiftError;

const MODE_FIRST_SLOTS: usize = 1024;
const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
const MODE_ENTRY_BYTES: u64 = 24;
const OSA_RECORD_BYTES: usize = 64 * 1024;

// PostgreSQL built-in OIDs for `mode()` hash-countable types.

/// Host callbacks required by [`ModeTable`].
pub trait ModeHost {
    fn pair_hash(&mut self, sid: u32, value: u64) -> Result<u32, SiftError>;
    fn same_value(&mut self, a: u64, b: u64) -> Result<bool, SiftError>;
    fn copy_value(&mut self, value: u64) -> Result<u64, SiftError>;
    fn cx_mem_bytes(&mut self) -> Result<u64, SiftError>;
    fn cmp_value(&mut self, a: u64, b: u64) -> Result<i32, SiftError>;
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn spill_entry(&mut self, sid: u32, value: u64, count: i64) -> Result<(), SiftError>;
    fn keep_result(&mut self, sid: u32, value: u64) -> Result<(), SiftError>;
}

/// Whether `typid` can be counted by image equality in [`ModeTable`].
#[inline]
pub const fn mode_type_countable(
    typid: u32,
    collid: u32,
    coll_deterministic: bool,
    sortop: u32,
    lt_opr: u32,
    gt_opr: u32,
) -> bool {
    let type_ok = match typid {
        BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        | FLOAT8OID => true,
        TEXTOID | VARCHAROID => collid != 0 && coll_deterministic,
        _ => false,
    };
    type_ok && (sortop == lt_opr || sortop == gt_opr)
}

/// Canonicalizes a `float8` datum bit-pattern so `-0.0 -> +0.0` and any NaN -> quiet canonical NaN.
#[inline]
pub fn mode_canonical_f8(bits: u64) -> u64 {
    let f = f64::from_bits(bits);
    if f.is_nan() {
        f64::NAN.to_bits()
    } else if f == 0.0 {
        0.0f64.to_bits()
    } else {
        bits
    }
}

#[derive(Copy, Clone, Debug)]
struct ModeEntry {
    sid: u32,
    hash: u32,
    count: i64,
    value: u64,
}

/// Open-addressed hash table of `(group_sid, value) -> count` for `mode()`.
#[derive(Debug)]
pub struct ModeTable {
    limit: u64,
    entries: Vec<ModeEntry>,
    slots: Vec<u32>,
}

impl ModeTable {
    pub fn new(mem_kb: i32) -> Self {
        let limit = u64::try_from(mem_kb.max(0))
            .unwrap_or(0)
            .saturating_mul(1024);
        Self {
            limit,
            entries: Vec::with_capacity(MODE_FIRST_SLOTS / 2),
            slots: vec![0u32; MODE_FIRST_SLOTS],
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    fn cap(&self) -> usize {
        self.slots.len() / 2
    }

    #[inline]
    fn table_bytes(&self) -> u64 {
        (self.entries.capacity() as u64)
            .saturating_mul(MODE_ENTRY_BYTES)
            .saturating_add((self.slots.len() as u64).saturating_mul(4))
    }

    fn grow(&mut self) {
        let nslot = self.slots.len() * 2;
        let mask = nslot - 1;
        self.entries.reserve(nslot / 2 - self.entries.len());
        self.slots.clear();
        self.slots.resize(nslot, 0);
        for (idx, e) in self.entries.iter().enumerate() {
            let mut at = (e.hash as usize) & mask;
            while self.slots[at] != 0 {
                at = (at + 1) & mask;
            }
            self.slots[at] = (idx + 1) as u32;
        }
    }

    /// Inserts or increments `(sid, value)` by `count`. Returns `Ok(false)` when full.
    pub fn count_pair(
        &mut self,
        host: &mut impl ModeHost,
        sid: u32,
        value: u64,
        count: i64,
    ) -> Result<bool, SiftError> {
        let h = host.pair_hash(sid, value)?;
        loop {
            let mask = self.slots.len() - 1;
            let mut at = (h as usize) & mask;
            while self.slots[at] != 0 {
                let idx = (self.slots[at] - 1) as usize;
                let e = self.entries[idx];
                if e.hash == h && e.sid == sid && host.same_value(e.value, value)? {
                    self.entries[idx].count = e.count.wrapping_add(count);
                    return Ok(true);
                }
                at = (at + 1) & mask;
            }
            let used = host.cx_mem_bytes()?.saturating_add(self.table_bytes());
            if self.entries.len() == self.cap() {
                if used.saturating_mul(2) > self.limit
                    || (self.slots.len() as u64).saturating_mul(MODE_ENTRY_BYTES) > MAX_ALLOC_SIZE
                {
                    return Ok(false);
                }
                self.grow();
                continue;
            }
            if used > self.limit {
                return Ok(false);
            }
            let copied = host.copy_value(value)?;
            self.entries.push(ModeEntry {
                sid,
                hash: h,
                count,
                value: copied,
            });
            self.slots[at] = self.entries.len() as u32;
            return Ok(true);
        }
    }

    /// Spills every counted pair into the sort via `host.spill_entry`.
    pub fn spill(&self, host: &mut impl ModeHost) -> Result<(), SiftError> {
        for e in &self.entries {
            host.check_interrupts()?;
            host.spill_entry(e.sid, e.value, e.count)?;
        }
        Ok(())
    }

    /// Picks the highest-count (earliest in sort order on tie) value per group `0..nsid`.
    pub fn finish(&self, host: &mut impl ModeHost, nsid: u32) -> Result<(), SiftError> {
        let n = nsid as usize;
        let mut best = vec![0u32; n.max(1)];
        for (i, e) in self.entries.iter().enumerate() {
            host.check_interrupts()?;
            let sid = e.sid as usize;
            let prev = best[sid];
            let takes = if prev == 0 {
                true
            } else {
                let b = self.entries[(prev - 1) as usize];
                e.count > b.count || (e.count == b.count && host.cmp_value(e.value, b.value)? < 0)
            };
            if takes {
                best[sid] = (i + 1) as u32;
            }
        }
        for (sid, &b) in best.iter().enumerate().take(n) {
            if b != 0 {
                host.keep_result(sid as u32, self.entries[(b - 1) as usize].value)?;
            }
        }
        Ok(())
    }
}

/* ---- Ordered-set parallel shipping (`agg/osa/ship.c`) ---- */

#[derive(Copy, Clone, Debug, Default)]
struct OsaPos {
    file: i32,
    offset: i64,
    left: u64,
}

/// Host callbacks required by [`OsaShipState`].
pub trait OsaShipHost {
    fn tell(&mut self) -> Result<(i32, i64), SiftError>;
    fn seek(&mut self, file: i32, offset: i64) -> Result<(), SiftError>;
    fn buf_len(&mut self) -> Result<usize, SiftError>;
    fn buf_put_u32(&mut self, val: u32) -> Result<(), SiftError>;
    fn buf_patch_u32(&mut self, at: usize, val: u32) -> Result<(), SiftError>;
    fn transfer_pair(&mut self) -> Result<(), SiftError>;
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
}

/// Per-group file positions and remaining pair counts for parallel OSA shipping.
#[derive(Debug)]
pub struct OsaShipState {
    pos: Vec<OsaPos>,
}

impl OsaShipState {
    pub fn new(nsid: u32) -> Self {
        Self {
            pos: vec![OsaPos::default(); nsid as usize],
        }
    }

    #[inline]
    pub fn note_pair_start(&mut self, sid: u32) -> bool {
        let p = &mut self.pos[sid as usize];
        let first = p.left == 0;
        p.left += 1;
        first
    }

    #[inline]
    pub fn get_pos(&self, sid: u32) -> (i32, i64, u64) {
        let p = self.pos[sid as usize];
        (p.file, p.offset, p.left)
    }

    #[inline]
    pub fn set_pos(&mut self, sid: u32, file: i32, offset: i64, left: Option<u64>) {
        let p = &mut self.pos[sid as usize];
        p.file = file;
        p.offset = offset;
        if let Some(l) = left {
            p.left = l;
        }
    }

    pub fn note_pair(&mut self, host: &mut impl OsaShipHost, sid: u32) -> Result<(), SiftError> {
        let p = &mut self.pos[sid as usize];
        if p.left == 0 {
            let (file, offset) = host.tell()?;
            p.file = file;
            p.offset = offset;
        }
        p.left += 1;
        Ok(())
    }

    /// Emits up to `OSA_RECORD_BYTES` of serialized `(count, len, datum)` pairs for `sid`.
    /// Returns `(has_more, v1_flag)`.
    pub fn put(&mut self, host: &mut impl OsaShipHost, sid: u32) -> Result<(bool, u64), SiftError> {
        let p = &mut self.pos[sid as usize];
        if p.left == 0 {
            return Ok((false, 0));
        }
        let header = host.buf_len()?;
        host.seek(p.file, p.offset)?;
        host.buf_put_u32(0)?;
        let mut npairs = 0u32;
        loop {
            host.check_interrupts()?;
            host.transfer_pair()?;
            npairs += 1;
            p.left -= 1;
            let cur_len = host.buf_len()?;
            if p.left == 0 || cur_len.saturating_sub(header) >= OSA_RECORD_BYTES {
                break;
            }
        }
        let (file, offset) = host.tell()?;
        p.file = file;
        p.offset = offset;
        host.buf_patch_u32(header, npairs)?;
        Ok((p.left > 0, 1))
    }
}

/// Host callback for decoding one shipped OSA pair in `agg_osa_take`.
pub trait OsaTakeHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn take_pair(
        &mut self,
        sid: u32,
        count: i64,
        payload_off: usize,
        payload_len: u32,
    ) -> Result<(), SiftError>;
}

/// Decodes a framed record of `(count: i64, len: u32, bytes[len])` pairs from `tail`.
/// Returns `(bytes_consumed, updated_dst_v1, updated_nsid)`.
pub fn osa_take_pairs(
    host: &mut impl OsaTakeHost,
    tail: &[u8],
    mut dst_v1: u64,
    mut nsid: u32,
) -> Result<(usize, u64, u32), SiftError> {
    if tail.len() < 4 {
        return Ok((0, dst_v1, nsid));
    }
    let npairs = u32::from_ne_bytes([tail[0], tail[1], tail[2], tail[3]]);
    let mut off = 4usize;
    if npairs > 0 && dst_v1 == 0 {
        nsid = nsid.wrapping_add(1);
        dst_v1 = u64::from(nsid);
    }
    let sid = dst_v1.saturating_sub(1) as u32;
    for _ in 0..npairs {
        host.check_interrupts()?;
        let count = i64::from_ne_bytes([
            tail[off],
            tail[off + 1],
            tail[off + 2],
            tail[off + 3],
            tail[off + 4],
            tail[off + 5],
            tail[off + 6],
            tail[off + 7],
        ]);
        let len =
            u32::from_ne_bytes([tail[off + 8], tail[off + 9], tail[off + 10], tail[off + 11]]);
        let payload_off = off + 12;
        host.take_pair(sid, count, payload_off, len)?;
        off = payload_off + (len as usize);
    }
    Ok((off, dst_v1, nsid))
}

/* ---- Server FP-contraction probing (`agg/osa/round.c`) ---- */

pub const PROP_ROWS: i32 = 34;
pub const PROP_ZEROS: i32 = 19;
pub const PROP_FRAC: f64 = 0.565_939_029_276_405_5;
pub const LERP_FRAC: f64 = 0.518606283111404;
pub const LERP_LO: f64 = 118.1387346305022;
pub const LERP_HI: f64 = 265.626_917_704_813_4;
pub const ACCUM_N: f64 = 2.0;
pub const ACCUM_SX: f64 = 2_000_000_000.014;
pub const ACCUM_X: f64 = 1_000_000_000.001;

#[inline]
#[allow(clippy::disallowed_methods)] // probes/replicates PG server FMA contraction
pub fn osa_prop(frac: f64, n: i64, first: i64, fused: bool) -> f64 {
    let nm1 = (n - 1) as f64;
    let f = first as f64;
    if fused {
        frac.mul_add(nm1, -f)
    } else {
        (frac * nm1) - f
    }
}

#[inline]
#[allow(clippy::disallowed_methods)] // probes/replicates PG server FMA contraction
pub fn osa_lerp(lo: f64, hi: f64, prop: f64, fused: bool) -> f64 {
    let d = hi - lo;
    if fused {
        prop.mul_add(d, lo)
    } else {
        lo + (prop * d)
    }
}

#[inline]
#[allow(clippy::disallowed_methods)] // probes/replicates PG server FMA contraction
pub fn osa_mom_tmp(x: f64, n: f64, sx: f64, fused: bool) -> f64 {
    if fused {
        x.mul_add(n, -sx)
    } else {
        (x * n) - sx
    }
}

#[inline]
pub fn osa_fused_as(got: f64, fused: f64, plain: f64) -> Result<bool, SiftError> {
    if got != fused && got != plain {
        return Err(SiftError::Invariant {
            msg: "sift: the percentile interpolation of the server is neither fused nor plain"
                .into(),
        });
    }
    Ok(got == fused && got != plain)
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OsaRoundFlags {
    pub prop: bool,
    pub lerp: bool,
}

static ROUND_CACHE: OnceLock<[OsaRoundFlags; 2]> = OnceLock::new();
static ACCUM_FUSED_CACHE: OnceLock<bool> = OnceLock::new();

pub fn osa_round_cached(
    array: bool,
    mut probe: impl FnMut(bool, f64, i32, i32, f64, f64) -> Result<f64, SiftError>,
) -> Result<OsaRoundFlags, SiftError> {
    if let Some(known) = ROUND_CACHE.get() {
        return Ok(known[usize::from(array)]);
    }
    let mut vals = [OsaRoundFlags {
        prop: false,
        lerp: false,
    }; 2];
    for (idx, &is_arr) in [false, true].iter().enumerate() {
        let p = probe(is_arr, PROP_FRAC, PROP_ROWS, PROP_ZEROS, 0.0, 1.0)?;
        let l = probe(is_arr, LERP_FRAC, 2, 1, LERP_LO, LERP_HI)?;
        vals[idx] = OsaRoundFlags {
            prop: osa_fused_as(
                p,
                osa_prop(
                    PROP_FRAC,
                    i64::from(PROP_ROWS),
                    i64::from(PROP_ZEROS - 1),
                    true,
                ),
                osa_prop(
                    PROP_FRAC,
                    i64::from(PROP_ROWS),
                    i64::from(PROP_ZEROS - 1),
                    false,
                ),
            )?,
            lerp: osa_fused_as(
                l,
                osa_lerp(LERP_LO, LERP_HI, LERP_FRAC, true),
                osa_lerp(LERP_LO, LERP_HI, LERP_FRAC, false),
            )?,
        };
    }
    let _ = ROUND_CACHE.set(vals);
    Ok(vals[usize::from(array)])
}

pub fn osa_accum_fused_cached(
    mut probe_sxx: impl FnMut() -> Result<f64, SiftError>,
) -> Result<bool, SiftError> {
    if let Some(&v) = ACCUM_FUSED_CACHE.get() {
        return Ok(v);
    }
    let sxx = probe_sxx()?;
    let fused = osa_mom_tmp(ACCUM_X, ACCUM_N + 1.0, ACCUM_SX + ACCUM_X, true);
    let plain = osa_mom_tmp(ACCUM_X, ACCUM_N + 1.0, ACCUM_SX + ACCUM_X, false);
    if fused == plain {
        return Err(SiftError::Invariant {
            msg: "sift: the probe of float8_accum rounds the same either way".into(),
        });
    }
    let denom = (ACCUM_N + 1.0) * ACCUM_N;
    let res = osa_fused_as(sxx, fused * fused / denom, plain * plain / denom)?;
    let _ = ACCUM_FUSED_CACHE.set(res);
    Ok(res)
}

/* ---- Ordered group output (`agg/group/order.c`) ---- */

/// Whether column statistics show enough repetition for a band sweep.
#[inline]
pub fn group_order_column_spread_ok(stadistinct: f32, rows: f64) -> bool {
    !(stadistinct < -0.5f32 || (stadistinct > 0.0f32 && (stadistinct as f64) * 2.0 >= rows))
}

/// Eligibility pre-check for `sift_agg_order_sweep`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn group_order_sweep_eligible(
    nord: i32,
    nsources: i32,
    has_index: bool,
    has_ext: bool,
    has_text_index: bool,
    nsets: i32,
    first_pos: i32,
    nkeys: i32,
    has_first_expr: bool,
    groups_est: f64,
    sweep_group_bytes: f64,
    hash_mem_limit: f64,
) -> bool {
    nord > 0
        && nsources == 1
        && has_index
        && !has_ext
        && !has_text_index
        && nsets == 0
        && first_pos < nkeys
        && !has_first_expr
        && groups_est * sweep_group_bytes > hash_mem_limit
}

/// Computes sort-tuple attribute numbers (1-based) for `sort_begin`.
pub fn group_order_sort_attnos(
    natts: i32,
    has_expr: &[bool],
    ord_pos: &[i32],
    att_out: &mut [i16],
) {
    let mut extra = natts;
    for i in 0..att_out.len().min(has_expr.len()).min(ord_pos.len()) {
        if has_expr[i] {
            extra += 1;
            att_out[i] = extra as i16;
        } else {
            att_out[i] = (ord_pos[i] + 1) as i16;
        }
    }
}

/// Formats the `Group Order` text EXPLAIN property line.
pub fn group_order_explain_text(groups: u64, nord: i32, batches: u32, spills: u64) -> String {
    use core::fmt::Write;
    let mut out = format!("{groups} groups ({nord} order keys)");
    if batches > 0 {
        let _ = write!(out, ", {batches} group stream batches");
    }
    if spills > 0 {
        let _ = write!(out, ", {spills} group table spills");
    }
    out
}
