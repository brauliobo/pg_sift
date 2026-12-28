//! Pure-Rust execution kernels for ASOF merge/array join, lateral `generate_series`,
//! and parallel join DSM record framing (`src/agg/join/{asof,series,par}.h`).

use core::cmp::Ordering;
use sift_abi::bytes::u32_at;

use crate::agg2::asof_cmp2;
use crate::agg2::asof_lower_bound;
use crate::agg2::asof_qualifies;
use crate::agg2::series_advance;
use crate::agg2::series_within;
use crate::unnest_exec::opt_bit_at;

pub const SIFT_ASOF_BACKWARD: u32 = 0;

pub const SIFT_ASOF_ACT_DONE: i32 = 0;
pub const SIFT_ASOF_ACT_NEED_BATCH: i32 = 1;
pub const SIFT_ASOF_ACT_NEED_RETAIN: i32 = 2;
pub const SIFT_ASOF_ACT_ERR_FACT_ORDER: i32 = -1;
pub const SIFT_ASOF_ACT_ERR_DIM_ORDER: i32 = -2;

const SIFT_JPAR_MIN_WORKER_MEM: u64 = 64 * 1024;
const SIFT_JPAR_MAX_DSM: u64 = 8 * 1024 * 1024;
const JPAR_HDR_BYTES: usize = 12;

/// C-ABI mirror of `SiftAsofSpec` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftAsofSpec {
    pub dir: u32,
    pub strict: bool,
}

/// C-ABI mirror of `SiftAsofHit` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftAsofHit {
    pub found: bool,
    pub tag: u64,
    pub ts: i64,
}

/// C-ABI mirror of `SiftAsofStats` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftAsofStats {
    pub fact_rows: u64,
    pub dim_rows: u64,
    pub dim_null_rows: u64,
    pub matched: u64,
}

/// Pure cursor state for ASOF streaming merge (borrowed from `CSiftAsofStream`).
#[derive(Copy, Clone, Debug, Default)]
pub struct AsofCursor {
    pub spec: CSiftAsofSpec,
    pub pos: u32,
    pub eof: bool,
    pub has_retain: bool,
    pub have_prev_dim: bool,
    pub prev_dim_key: i64,
    pub prev_dim_ts: i64,
    pub cand_in_batch: bool,
    pub have_cand: bool,
    pub cand_key: i64,
    pub cand_ts: i64,
    pub cand_tag: u64,
    pub have_prev_fact: bool,
    pub prev_fact_key: i64,
    pub prev_fact_ts: i64,
    pub st: CSiftAsofStats,
}

/// Begins probing one fact row against `cur`.
pub fn asof_probe_begin(
    cur: &mut AsofCursor,
    key: i64,
    key_null: bool,
    ts: i64,
    ts_null: bool,
) -> (i32, CSiftAsofHit) {
    let hit = CSiftAsofHit::default();
    cur.st.fact_rows += 1;
    if key_null || ts_null {
        return (SIFT_ASOF_ACT_DONE, hit);
    }
    if cur.have_prev_fact
        && asof_cmp2(cur.prev_fact_key, cur.prev_fact_ts, key, ts) == Ordering::Greater
    {
        return (SIFT_ASOF_ACT_ERR_FACT_ORDER, hit);
    }
    cur.prev_fact_key = key;
    cur.prev_fact_ts = ts;
    cur.have_prev_fact = true;
    if cur.have_cand && cur.cand_key != key {
        cur.have_cand = false;
    }
    (1, hit)
}

#[derive(Debug)]
pub struct AsofProbeStepArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub cur: &'a0 mut AsofCursor,
    pub dim_keys: &'a1 [i64],
    pub dim_ts: &'a2 [i64],
    pub dim_tags: &'a3 [u64],
    pub key_valid: Option<&'a4 [u64]>,
    pub ts_valid: Option<&'a5 [u64]>,
    pub key: i64,
    pub ts: i64,
}
/// Advances the ASOF merge state machine over the current dim batch slices.
pub fn asof_probe_step(
    AsofProbeStepArgs {
        cur,
        dim_keys,
        dim_ts,
        dim_tags,
        key_valid,
        ts_valid,
        key,
        ts,
    }: AsofProbeStepArgs<'_, '_, '_, '_, '_, '_>,
) -> (i32, CSiftAsofHit, u64) {
    let n = dim_keys.len().min(dim_ts.len()).min(dim_tags.len()) as u32;
    let backward = cur.spec.dir == SIFT_ASOF_BACKWARD;
    let strict = cur.spec.strict;

    loop {
        while cur.pos < n {
            let i = cur.pos;
            if !opt_bit_at(key_valid, i) || !opt_bit_at(ts_valid, i) {
                cur.st.dim_null_rows += 1;
                cur.pos += 1;
                continue;
            }
            let dk = dim_keys[i as usize];
            let dt = dim_ts[i as usize];
            if cur.have_prev_dim
                && asof_cmp2(cur.prev_dim_key, cur.prev_dim_ts, dk, dt) == Ordering::Greater
            {
                return (SIFT_ASOF_ACT_ERR_DIM_ORDER, CSiftAsofHit::default(), 0);
            }
            break;
        }

        if cur.pos >= n {
            if cur.cand_in_batch {
                cur.cand_in_batch = false;
                if cur.have_cand && cur.has_retain {
                    return (
                        SIFT_ASOF_ACT_NEED_RETAIN,
                        CSiftAsofHit::default(),
                        cur.cand_tag,
                    );
                }
            }
            if !cur.eof {
                return (SIFT_ASOF_ACT_NEED_BATCH, CSiftAsofHit::default(), 0);
            }
            break;
        }

        let i = cur.pos as usize;
        let dk = dim_keys[i];
        let dt = dim_ts[i];
        if dk > key {
            break;
        }
        if backward {
            if dk == key && !asof_qualifies(true, strict, dt, ts) {
                break;
            }
            if dk == key {
                cur.have_cand = true;
                cur.cand_key = dk;
                cur.cand_ts = dt;
                cur.cand_tag = dim_tags[i];
                cur.cand_in_batch = true;
            }
            cur.prev_dim_key = dk;
            cur.prev_dim_ts = dt;
            cur.have_prev_dim = true;
            cur.pos += 1;
            cur.st.dim_rows += 1;
        } else {
            if dk == key && asof_qualifies(false, strict, dt, ts) {
                break;
            }
            cur.prev_dim_key = dk;
            cur.prev_dim_ts = dt;
            cur.have_prev_dim = true;
            cur.pos += 1;
            cur.st.dim_rows += 1;
        }
    }

    let mut hit = CSiftAsofHit::default();
    if backward {
        if cur.have_cand && cur.cand_key == key {
            hit.found = true;
            hit.tag = cur.cand_tag;
            hit.ts = cur.cand_ts;
        }
    } else if cur.pos < n {
        let i = cur.pos as usize;
        let dk = dim_keys[i];
        let dt = dim_ts[i];
        if dk == key && asof_qualifies(false, strict, dt, ts) {
            hit.found = true;
            hit.tag = dim_tags[i];
            hit.ts = dt;
        }
    }
    cur.st.matched += u64::from(hit.found);
    (SIFT_ASOF_ACT_DONE, hit, 0)
}

#[derive(Debug)]
pub struct AsofMatchArraysArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub spec: CSiftAsofSpec,
    pub dim_keys: &'a0 [i64],
    pub dim_ts: &'a1 [i64],
    pub dim_tags: &'a2 [u64],
    pub fact_keys: &'a3 [i64],
    pub fact_ts: &'a4 [i64],
    pub key_valid: Option<&'a5 [u64]>,
    pub ts_valid: Option<&'a6 [u64]>,
    pub hits: &'a7 mut [CSiftAsofHit],
}
/// Binary-search ASOF matching over unsorted fact slices against sorted dim slices.
pub fn asof_match_arrays(
    AsofMatchArraysArgs {
        spec,
        dim_keys,
        dim_ts,
        dim_tags,
        fact_keys,
        fact_ts,
        key_valid,
        ts_valid,
        hits,
    }: AsofMatchArraysArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) {
    let dn = dim_keys.len().min(dim_ts.len()).min(dim_tags.len());
    let backward = spec.dir == SIFT_ASOF_BACKWARD;
    let nfact = hits.len().min(fact_keys.len()).min(fact_ts.len());
    for i in 0..nfact {
        let out = &mut hits[i];
        *out = CSiftAsofHit::default();
        if !opt_bit_at(key_valid, i as u32) || !opt_bit_at(ts_valid, i as u32) {
            continue;
        }
        let k = fact_keys[i];
        let t = fact_ts[i];
        if backward {
            let at = asof_lower_bound(dim_keys, dim_ts, k, t, spec.strict);
            if at > 0 && dim_keys[at - 1] == k {
                out.found = true;
                out.tag = dim_tags[at - 1];
                out.ts = dim_ts[at - 1];
            }
        } else {
            let at = asof_lower_bound(dim_keys, dim_ts, k, t, !spec.strict);
            if at < dn && dim_keys[at] == k {
                out.found = true;
                out.tag = dim_tags[at];
                out.ts = dim_ts[at];
            }
        }
    }
}

/// C-ABI mirror of `SiftSeriesCursor` (`src/agg/join/series.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftSeriesCursor {
    pub row: u32,
    pub next: i64,
    pub hi: i64,
    pub open: bool,
}

#[inline]
fn put_series_row(
    row: &mut [u32],
    val: &mut [i64],
    valid: &mut [u64],
    k: usize,
    r: u32,
    v: i64,
    isvalid: bool,
) {
    row[k] = r;
    val[k] = v;
    let bit = 1u64 << (k & 63);
    if isvalid {
        valid[k >> 6] |= bit;
    } else {
        valid[k >> 6] &= !bit;
    }
}

/// Expands at most `row.len()` lateral `generate_series` pairs using caller-supplied bound reader.
pub fn series_expand(
    n: u32,
    step: i64,
    min: i64,
    max: i64,
    left: bool,
    active: &[u64],
    mut read_bounds: impl FnMut(u32) -> (Option<i64>, Option<i64>),
    cur: &mut CSiftSeriesCursor,
    row: &mut [u32],
    val: &mut [i64],
    valid: &mut [u64],
) -> u32 {
    let cap = row.len().min(val.len());
    let mut k = 0usize;
    while k < cap && cur.row < n {
        let r = cur.row;
        let is_active = ((active[(r >> 6) as usize] >> (r & 63)) & 1) != 0;
        if !cur.open {
            let opened = if is_active {
                match read_bounds(r) {
                    (Some(lo_v), Some(hi_v)) if series_within(step, lo_v, hi_v) => {
                        cur.next = lo_v;
                        cur.hi = hi_v;
                        true
                    }
                    _ => false,
                }
            } else {
                false
            };
            cur.open = opened;
            if !opened {
                if is_active && left {
                    put_series_row(row, val, valid, k, r, 0, false);
                    k += 1;
                }
                cur.row += 1;
                continue;
            }
        }
        put_series_row(row, val, valid, k, r, cur.next, true);
        k += 1;
        match series_advance(step, min, max, cur.next) {
            Some(next) if series_within(step, next, cur.hi) => {
                cur.next = next;
            }
            _ => {
                cur.open = false;
                cur.row += 1;
            }
        }
    }
    k as u32
}

#[inline]
const fn maxalign8(len: u64) -> u64 {
    (len + 7) & !7
}

/// Computes per-worker hash budget given total `sift_hash_budget()` and participant count.
#[inline]
pub const fn jpar_worker_budget(total_budget: u64, nparticipants: u32) -> u64 {
    let denom = if nparticipants == 0 {
        1
    } else {
        nparticipants as u64
    };
    let q = total_budget / denom;
    if q < SIFT_JPAR_MIN_WORKER_MEM {
        SIFT_JPAR_MIN_WORKER_MEM
    } else {
        q
    }
}

/// Computes DSM shared build-buffer capacity.
#[inline]
pub fn jpar_buf_cap(est_build_bytes: u64, total_budget: u64, nparticipants: u32) -> u64 {
    let lim = jpar_worker_budget(total_budget, nparticipants).min(SIFT_JPAR_MAX_DSM);
    if est_build_bytes == 0 {
        return (512 * 1024u64).min(lim);
    }
    if est_build_bytes > lim {
        return 0;
    }
    maxalign8(est_build_bytes.saturating_mul(2).max(64 * 1024).min(lim))
}

/// Appends one `(key, payload)` record into DSM buffer `buf`, updating `used` and `rec_count`.
pub fn jpar_buf_append(
    buf: &mut [u8],
    used: &mut u64,
    rec_count: &mut u64,
    key: &[u8],
    key_null: bool,
    payload: &[u8],
) -> bool {
    let need = maxalign8((JPAR_HDR_BYTES + key.len() + payload.len()) as u64);
    let u = *used;
    if u.saturating_add(need) > buf.len() as u64 {
        return false;
    }
    let off = u as usize;
    buf[off..off + 4].copy_from_slice(&(key.len() as u32).to_le_bytes());
    buf[off + 4..off + 8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    buf[off + 8] = u8::from(key_null);
    buf[off + 9..off + 12].fill(0);
    let k_start = off + JPAR_HDR_BYTES;
    let p_start = k_start + key.len();
    buf[k_start..p_start].copy_from_slice(key);
    buf[p_start..p_start + payload.len()].copy_from_slice(payload);
    *used = u + need;
    *rec_count += 1;
    true
}

/// Decoded header offsets of one parallel-join DSM record.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct JparDecodedRec {
    pub key_off: usize,
    pub klen: u32,
    pub key_null: bool,
    pub pay_off: usize,
    pub plen: u32,
}

/// Decodes one DSM record at `*off_io` and advances `*off_io`.
pub fn jpar_next_rec(buf: &[u8], off_io: &mut u64) -> Option<JparDecodedRec> {
    let off = *off_io as usize;
    if off.saturating_add(JPAR_HDR_BYTES) > buf.len() {
        return None;
    }
    let klen = u32_at(buf, off);
    let plen = u32_at(buf, off + 4);
    let key_null = buf[off + 8] != 0;
    let key_off = off + JPAR_HDR_BYTES;
    let pay_off = key_off + (klen as usize);
    *off_io = (*off_io).saturating_add(maxalign8(
        (JPAR_HDR_BYTES as u64) + u64::from(klen) + u64::from(plen),
    ));
    Some(JparDecodedRec {
        key_off,
        klen,
        key_null,
        pay_off,
        plen,
    })
}
