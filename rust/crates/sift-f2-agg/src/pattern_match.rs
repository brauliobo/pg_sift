//! Safe Rust algorithms for extended predicate matching (`src/col/f2/pred/ext.c`):
//! - ASCII case-insensitive prefix/equality evaluation (`iprefix_test`)
//! - `lower(col) IN (...)` length-mask, open-addressing hash probing/insertion, and dictionary
//!   evaluation (`iin_len_ok`, `iin_hash_probe`, `iin_hash_insert`, `iin_dict_eval`)
//! - Array overlap (`&&`) and containment (`@>`) hashing, slot probing/insertion, growth
//!   budgeting, and seen-generation tracking (`arr_int_hash`, `arr_query_grow_plan`,
//!   `arr_match_mark_seen`).

use sift_shred::{fold_ascii, has_high_byte};

pub const SIFT_LIKE_NO: u32 = 0;
pub const SIFT_LIKE_YES: u32 = 1;
pub const SIFT_LIKE_MAYBE: u32 = 2;

pub const SIFT_ARRQ_LINEAR: u32 = 16;
pub const SIFT_ARR_TEXT: u32 = 1;
pub(crate) const IIN_HASH_MIN: i32 = 8;

/// FNV-1a 64-bit hash over raw bytes.
#[inline]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Evaluates `lower(s) = pat` (`exact_eq = true`) or `lower(s) LIKE pat || '%'`
/// (`exact_eq = false`), where `pat` is already lowercase ASCII.
#[inline]
pub fn iprefix_test(s: &[u8], pat: &[u8], exact_eq: bool, has_ik: bool) -> u32 {
    if s.len() < pat.len() {
        return SIFT_LIKE_NO;
    }
    if exact_eq && s.len() > pat.len() {
        return if has_ik && has_high_byte(s) {
            SIFT_LIKE_MAYBE
        } else {
            SIFT_LIKE_NO
        };
    }
    for (&raw, &p) in s.iter().zip(pat.iter()) {
        let folded = if raw.is_ascii_uppercase() {
            raw | 0x20
        } else {
            raw
        };
        if folded != p {
            let check_len = s.len().min(pat.len().saturating_mul(3));
            return if has_ik && has_high_byte(&s[..check_len]) {
                SIFT_LIKE_MAYBE
            } else {
                SIFT_LIKE_NO
            };
        }
    }
    SIFT_LIKE_YES
}

/// Returns `true` if any byte in `bytes` is an ASCII uppercase letter.
#[inline]
pub fn has_ascii_upper(bytes: &[u8]) -> bool {
    bytes.iter().any(u8::is_ascii_uppercase)
}

/// Returns `true` if `len` passes the compiled length filter of an IIN set.
#[inline]
pub const fn iin_len_ok(
    min_len: u32,
    max_len: u32,
    len_mask: u64,
    has_long: bool,
    len: u32,
) -> bool {
    if len < min_len || len > max_len {
        return false;
    }
    if len < 64 {
        ((len_mask >> len) & 1) != 0
    } else {
        has_long
    }
}

/// Computes the power-of-two slot table size for `nvals` IIN entries (`0` if linear).
#[inline]
pub const fn iin_table_nslots(nvals: i32) -> u32 {
    if nvals <= IIN_HASH_MIN {
        return 0;
    }
    let target = 2u32.saturating_mul(nvals as u32);
    if target <= 32 {
        32
    } else if let Some(p) = target.checked_next_power_of_two() {
        p
    } else {
        u32::MAX
    }
}

/// Probes an open-addressing 1-based slot table using FNV-1a.
#[inline]
pub fn iin_hash_probe(slots: &[u32], needle: &[u8], eq_at: impl Fn(usize) -> bool) -> bool {
    if slots.is_empty() {
        return false;
    }
    let mask = (slots.len() as u32) - 1;
    let mut slot = (fnv1a_64(needle) as u32) & mask;
    loop {
        let entry = slots[slot as usize];
        if entry == 0 {
            return false;
        }
        if eq_at((entry - 1) as usize) {
            return true;
        }
        slot = (slot + 1) & mask;
    }
}

/// Inserts a 1-based entry index into an open-addressing slot table using FNV-1a.
#[inline]
pub fn iin_hash_insert(slots: &mut [u32], key: &[u8], one_based_idx: u32) {
    if slots.is_empty() {
        return;
    }
    let mask = (slots.len() as u32) - 1;
    let mut slot = (fnv1a_64(key) as u32) & mask;
    while slots[slot as usize] != 0 {
        slot = (slot + 1) & mask;
    }
    slots[slot as usize] = one_based_idx;
}

/// Folds ASCII `s` into lowercase using `scratch` (or heap fallback) and tests membership.
#[inline]
pub fn iin_fold_match_slice(
    s: &[u8],
    scratch: &mut [u8],
    set_has: &impl Fn(&[u8]) -> bool,
) -> bool {
    if s.is_empty() {
        return set_has(&[]);
    }
    if s.len() <= scratch.len() {
        let dst = &mut scratch[..s.len()];
        let _ = fold_ascii(s, dst);
        return set_has(dst);
    }
    let mut heap_buf = vec![0u8; s.len()];
    let _ = fold_ascii(s, &mut heap_buf);
    set_has(&heap_buf)
}

/// Evaluates `lower(col) IN (...)` across a dictionary of `n` entries stored in `offs`/`bytes`,
/// writing match bitmasks to `yes` and `maybe`. Returns the count of matched/maybe entries.
pub fn iin_dict_eval(
    n: u32,
    offs: &[u32],
    bytes: &[u8],
    set_has_high: bool,
    set_empty: bool,
    len_ok: impl Fn(u32) -> bool,
    set_has: impl Fn(&[u8]) -> bool,
    yes: &mut [u64],
    maybe: &mut [u64],
) -> u32 {
    yes.fill(0);
    maybe.fill(0);
    if set_has_high {
        let full_words = (n / 64) as usize;
        for w in maybe.iter_mut().take(full_words) {
            *w = u64::MAX;
        }
        let rem = n & 63;
        if rem != 0 && full_words < maybe.len() {
            maybe[full_words] = (1u64 << rem) - 1;
        }
        return n;
    }
    if set_empty || n == 0 || offs.len() <= n as usize {
        return 0;
    }
    let total = offs[n as usize] as usize;
    let total_bytes = bytes.get(..total).unwrap_or(bytes);
    let mut fold_buf = [0u8; 4096];
    let mut found = 0u32;

    if !total_bytes.is_empty() && has_high_byte(total_bytes) {
        for c in 0..n as usize {
            let start = offs[c] as usize;
            let end = offs[c + 1] as usize;
            let elen = (end - start) as u32;
            let s = &total_bytes[start..end];
            if !s.is_empty() && has_high_byte(s) {
                maybe[c >> 6] |= 1u64 << (c & 63);
                found += 1;
            } else if len_ok(elen) && iin_fold_match_slice(s, &mut fold_buf, &set_has) {
                yes[c >> 6] |= 1u64 << (c & 63);
                found += 1;
            }
        }
        return found;
    }

    let mut c = 0usize;
    while c != n as usize {
        let start_off = offs[c] as usize;
        let elen0 = (offs[c + 1] as usize) - start_off;
        if elen0 > fold_buf.len() {
            let s = &total_bytes[start_off..start_off + elen0];
            if len_ok(elen0 as u32) && iin_fold_match_slice(s, &mut fold_buf, &set_has) {
                yes[c >> 6] |= 1u64 << (c & 63);
                found += 1;
            }
            c += 1;
            continue;
        }
        let end = c
            + 1
            + offs[c + 2..=n as usize]
                .iter()
                .take_while(|&&o| ((o as usize) - start_off) <= fold_buf.len())
                .count();
        let span = (offs[end] as usize) - start_off;
        if span > 0 {
            let _ = fold_ascii(
                &total_bytes[start_off..start_off + span],
                &mut fold_buf[..span],
            );
        }
        for k in c..end {
            let elen = offs[k + 1] - offs[k];
            let rel = (offs[k] as usize) - start_off;
            if len_ok(elen) && set_has(&fold_buf[rel..rel + elen as usize]) {
                yes[k >> 6] |= 1u64 << (k & 63);
                found += 1;
            }
        }
        c = end;
    }
    found
}

/// Fibonacci hash for 64-bit array integer elements.
#[inline]
pub const fn arr_int_hash(v: i64) -> u64 {
    let u = v as u64;
    (u ^ (u >> 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// Probes an open-addressing 1-based `i32` slot table for an array query element.
#[inline]
pub fn arr_query_probe(slots: &[i32], hash: u64, eq_at: impl Fn(usize) -> bool) -> i32 {
    if slots.is_empty() {
        return -1;
    }
    let mask = (slots.len() as u32) - 1;
    let mut s = (hash as u32) & mask;
    loop {
        let slot_val = slots[s as usize];
        if slot_val == 0 {
            return -1;
        }
        let idx = (slot_val - 1) as usize;
        if eq_at(idx) {
            return idx as i32;
        }
        s = (s + 1) & mask;
    }
}

/// Inserts a 0-based index `idx` (stored as `idx + 1`) into an array query slot table.
#[inline]
pub fn arr_query_insert(slots: &mut [i32], hash: u64, idx: usize) {
    if slots.is_empty() {
        return;
    }
    let mask = (slots.len() as u32) - 1;
    let mut s = (hash as u32) & mask;
    while slots[s as usize] != 0 {
        s = (s + 1) & mask;
    }
    slots[s as usize] = (idx as i32) + 1;
}

/// Growth allocation plan for `SiftArrQuery`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ArrQueryGrowPlan {
    pub cap: u32,
    pub slots: u32,
    pub new_remaining: usize,
}

/// Computes the next capacity, hash-slot count, and remaining budget for `SiftArrQuery`.
/// Returns `None` if growth would exceed `remaining` or `max_alloc`.
pub const fn arr_query_grow_plan(
    kind: u32,
    n: u32,
    nslots: u32,
    remaining: usize,
    max_alloc: usize,
) -> Option<ArrQueryGrowPlan> {
    let cap = if n != 0 {
        n.saturating_mul(2)
    } else {
        SIFT_ARRQ_LINEAR
    };
    let slots = if cap > SIFT_ARRQ_LINEAR {
        cap.saturating_mul(2)
    } else {
        0
    };
    let width = if kind == SIFT_ARR_TEXT {
        core::mem::size_of::<usize>() + core::mem::size_of::<u32>()
    } else {
        core::mem::size_of::<i64>()
    };
    let elem_stride = width + core::mem::size_of::<u32>();
    let need = (cap as usize)
        .saturating_mul(elem_stride)
        .saturating_add((slots as usize).saturating_mul(core::mem::size_of::<i32>()));
    if need > remaining || need > max_alloc {
        return None;
    }
    let old_bytes = (n as usize)
        .saturating_mul(elem_stride)
        .saturating_add((nslots as usize).saturating_mul(core::mem::size_of::<i32>()));
    Some(ArrQueryGrowPlan {
        cap,
        slots,
        new_remaining: remaining.saturating_sub(need.saturating_sub(old_bytes)),
    })
}

/// Advances `gen_id` for a new `arr_match` call, resetting `seen` on 32-bit wraparound.
#[inline]
pub fn arr_match_next_gen(gen_id: &mut u32, seen: &mut [u32]) -> u32 {
    *gen_id = gen_id.wrapping_add(1);
    if *gen_id == 0 {
        seen.fill(0);
        *gen_id = 1;
    }
    *gen_id
}

/// Records a containment match at `hit` in `seen`, returning `true` when all `target_n`
/// distinct query elements have been seen.
#[inline]
pub fn arr_match_mark_seen(
    seen: &mut [u32],
    gen_id: u32,
    hit: usize,
    hits: &mut u32,
    target_n: u32,
) -> bool {
    if seen[hit] != gen_id {
        seen[hit] = gen_id;
        *hits += 1;
        if *hits == target_n {
            return true;
        }
    }
    false
}
