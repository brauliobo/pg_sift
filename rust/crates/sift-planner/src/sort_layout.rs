//! Pure-Rust sorting, merge planning, direct scalar encoding, and LSD radix sort
//! kernels for `agg/order` (`SiftBlockSort` and `Sift Sort`).

use core::cmp::Ordering;

pub const BSORT_MIN_BUDGET: u64 = 64 * 1024;
pub const BSORT_MAX_BUDGET: u64 = (0x3fff_ffffu64) / 4; // MaxAllocSize / 4
pub const BSORT_TAPE_BYTES: u64 = 2 * (8192 + 1024);
pub(crate) const BSORT_READ_BUF: u32 = 4096;
pub const BSORT_INIT_ENTRIES: u64 = 256;
pub const BSORT_INIT_ARENA: u64 = 16 * 1024;
pub const BSORT_PAR_MIN_ROWS: u64 = 8192;
pub const BSORT_PAR_CHUNK: u64 = 4096;
pub const BSORT_K0_NULL_FLAG: u32 = 0x8000_0000;
pub const BSORT_LEN_MASK: u32 = 0x7FFF_FFFF;
pub(crate) const BSORT_MAX_PRUNE_BOUND: u64 = 2_000_000;
pub const BSORT_EXACT_BLOCK: u64 = 2 * 1024; // SIFT_MEM_EXACT_BLOCK (2 KiB)

pub const RANK_SAMPLE: u64 = 4096;
pub const RANK_MAX_KEYS: usize = 8;

/// Aligns `n` up to an 8-byte boundary (`MAXALIGN`).
#[inline]
pub const fn maxalign(n: u64) -> u64 {
    (n + 7) & !7
}

/// Aligns `n` down to an 8-byte boundary (`MAXALIGN_DOWN`).
#[inline]
pub const fn maxalign_down(n: u64) -> u64 {
    n & !7
}

/// Clamps block-sort memory budget to `[BSORT_MIN_BUDGET, BSORT_MAX_BUDGET]`.
#[inline]
pub const fn bsort_clamp_budget(budget: u64) -> u64 {
    let lo = if budget < BSORT_MIN_BUDGET {
        BSORT_MIN_BUDGET
    } else {
        budget
    };
    if lo > BSORT_MAX_BUDGET {
        BSORT_MAX_BUDGET
    } else {
        lo
    }
}

/// Computes introsort recursion depth limit `2 * (floor(log2(n)) + 1)`.
#[inline]
pub const fn bsort_log2_depth(mut n: u64) -> i32 {
    let mut d = 2i32;
    while n > 1 {
        n >>= 1;
        d += 2;
    }
    d
}

/// Computes big-endian 64-bit leading prefix key from raw byte record.
#[inline]
pub fn bsort_bytes_prefix_k0(data: &[u8]) -> u64 {
    let n = data.len().min(8);
    let mut k0 = 0u64;
    let mut i = 0usize;
    while i < n {
        k0 |= u64::from(data[i]) << (56 - 8 * i);
        i += 1;
    }
    k0
}

/// Compares two raw byte records with cached 64-bit big-endian leading keys.
#[inline]
pub fn bsort_bytes_cmp_slices(a: &[u8], ak0: u64, b: &[u8], bk0: u64) -> i32 {
    if ak0 != bk0 {
        return if ak0 < bk0 { -1 } else { 1 };
    }
    let m = a.len().min(b.len());
    if m > 8 {
        match a[8..m].cmp(&b[8..m]) {
            Ordering::Less => return -1,
            Ordering::Greater => return 1,
            Ordering::Equal => {}
        }
    }
    match a.len().cmp(&b.len()) {
        Ordering::Less => -1,
        Ordering::Greater => 1,
        Ordering::Equal => 0,
    }
}

/// Merge fan-in and per-run input buffer sizing for `bsort_merge_runs`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BsortMergePlan {
    pub input_buffer: u32,
    pub fan: u32,
}

/// Computes bounded-memory merge fan-in and read buffer size.
#[inline]
pub fn bsort_merge_plan(
    budget: u64,
    used_mem: u64,
    row_bytes: u32,
    mrun_struct_bytes: u64,
) -> BsortMergePlan {
    let fixed = used_mem
        .saturating_add(BSORT_TAPE_BYTES)
        .saturating_add(BSORT_EXACT_BLOCK)
        .saturating_add(2u64.saturating_mul(u64::from(row_bytes)));
    let room = budget.saturating_sub(fixed);
    let reader = mrun_struct_bytes
        .saturating_add(4)
        .saturating_add(u64::from(row_bytes.max(256)));
    let raw_ib = maxalign_down(budget / 64).min(u64::from(BSORT_READ_BUF));
    let input_buffer = (raw_ib as u32).max(8);
    let fan_cap = (budget / 8 / u64::from(input_buffer)).min(256);
    let fan_room = room / reader.saturating_add(u64::from(input_buffer));
    let fan = (fan_cap.min(fan_room).max(2)) as u32;
    BsortMergePlan { input_buffer, fan }
}

/// Computes `[lo, hi)` row slice for parallel introsort partition `slice_idx` of `nslices`.
#[inline]
pub const fn bsort_slice_range(nrows: u64, slice_idx: u32, nslices: u32) -> (u64, u64) {
    let lo = (nrows.saturating_mul(slice_idx as u64)) / (nslices as u64);
    let hi = (nrows.saturating_mul((slice_idx as u64) + 1)) / (nslices as u64);
    (lo, hi)
}

/// Returns true if in-memory Top-K pruning should be attempted before spilling.
#[inline]
pub const fn bsort_should_prune_bound(bound: i64, nruns: u64, nrows: u64) -> bool {
    bound > 0
        && nruns == 0
        && (bound as u64) <= BSORT_MAX_PRUNE_BOUND
        && nrows >= (bound as u64).saturating_mul(2)
}

/// Rank-sort key classification mirroring `RankKeyKind`.
#[repr(u32)]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum RankKeyKind {
    Ranked = 0,
    DirectI32 = 1,
    DirectI64 = 2,
    DirectU64 = 3,
    Raw = 4,
}

/// 64-bit packed prefix key + original row index.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct PackedRow {
    pub key: u64,
    pub row: u32,
}

/// 128-bit packed prefix key + original row index.
#[repr(C)]
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct PackedRow128 {
    pub hi: u64,
    pub lo: u64,
    pub row: u32,
}

/// Masks a PostgreSQL by-value `Datum` to its declared `typlen` width.
#[inline]
pub const fn rank_mask_byval(typlen: i16, d: u64) -> u64 {
    match typlen {
        1 => d & 0xFF,
        2 => d & 0xFFFF,
        4 => d & 0xFFFF_FFFF,
        _ => d,
    }
}

/// Encodes signed 32-bit value to order-preserving unsigned bits (flipping for DESC).
#[inline]
pub const fn rank_encode_i32(d: i32, reverse: bool) -> u32 {
    let v = (d as u32) ^ 0x8000_0000u32;
    if reverse { !v } else { v }
}

/// Encodes signed 64-bit value to order-preserving unsigned bits (flipping for DESC).
#[inline]
pub const fn rank_encode_i64(d: i64, reverse: bool) -> u64 {
    let v = (d as u64) ^ 0x8000_0000_0000_0000u64;
    if reverse { !v } else { v }
}

/// Encodes unsigned by-value datum to order-preserving unsigned bits (flipping for DESC).
#[inline]
pub const fn rank_encode_u64(typlen: i16, d: u64, reverse: bool) -> u64 {
    let v = rank_mask_byval(typlen, d);
    if reverse { !v } else { v }
}

/// Number of bits needed to represent `0..=span` (0 when `span == 0`).
#[inline]
pub const fn rank_bit_width_u32(span: u32) -> u8 {
    if span == 0 {
        0
    } else {
        (32 - span.leading_zeros()) as u8
    }
}

/// Number of bits needed to represent `0..=span` (0 when `span == 0`).
#[inline]
pub const fn rank_bit_width_u64(span: u64) -> u8 {
    if span == 0 {
        0
    } else {
        (64 - span.leading_zeros()) as u8
    }
}

/// Appends `bits` low bits of `val` into 64-bit accumulator `k`.
#[inline]
pub fn rank_pack64_push(k: &mut u64, bits: u8, val: u64) {
    if bits == 0 {
        return;
    }
    if bits == 64 {
        *k = val;
    } else {
        *k = (*k << bits) | val;
    }
}

/// Appends `bits` low bits of `val` into 128-bit accumulator `(hi, lo)`.
#[inline]
pub fn rank_pack128_push(hi: &mut u64, lo: &mut u64, bits: u8, val: u64) {
    if bits == 0 {
        return;
    }
    if bits == 64 {
        *hi = *lo;
        *lo = val;
    } else {
        *hi = (*hi << bits) | (*lo >> (64 - bits));
        *lo = (*lo << bits) | val;
    }
}

/// Returns true if a ranked key has too many distinct values and should demote to `RK_RAW`.
#[inline]
pub const fn rank_should_demote(typlen: i16, nd: u32, nrows: u64) -> bool {
    let mult: u64 = if typlen == -1 { 2 } else { 4 };
    (nd as u64).saturating_mul(mult) > nrows
}

/// Fast deterministic 32-bit hash for by-value datums in the rank interning hash table.
#[inline]
pub const fn rank_hash_u64(d: u64) -> u32 {
    let mut x = d ^ (d >> 32);
    x = x.wrapping_mul(0x9E37_79B1_85EB_CA87u64);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC2B2_AE3D_27D4_EB4Fu64);
    (x ^ (x >> 29)) as u32
}

/// Fast deterministic 32-bit hash for arbitrary byte slices in the rank interning hash table.
#[inline]
pub fn rank_hash_bytes(bytes: &[u8]) -> u32 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325u64 ^ (bytes.len() as u64);
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let mut word = [0u8; 8];
        word.copy_from_slice(c);
        h ^= u64::from_ne_bytes(word);
        h = h.wrapping_mul(0x100_0000_01B3u64);
    }
    for &b in chunks.remainder() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01B3u64);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCDu64);
    ((h ^ (h >> 33)) as u32) ^ 1
}

fn lsd_radix_sort_by<T: Copy + Default>(
    rows: &mut [T],
    passes: usize,
    extract_byte: impl Fn(&T, usize) -> usize,
    small_cmp: impl Fn(&T, &T) -> Ordering,
) {
    let n = rows.len();
    if n <= 1 {
        return;
    }
    if n <= 64 {
        sift_host::sort::sort_unstable_by(&mut rows[..], &mut |a, b| small_cmp(a, b));
        return;
    }
    let mut scratch = vec![T::default(); n];
    let mut in_scratch = false;

    for pass in 0..passes {
        let src: &[T] = if in_scratch { &scratch } else { rows };
        let mut counts = [0usize; 256];
        let first_byte = extract_byte(&src[0], pass);
        let mut all_same = true;
        for r in src {
            let b = extract_byte(r, pass);
            counts[b] += 1;
            if b != first_byte {
                all_same = false;
            }
        }
        if all_same {
            continue;
        }
        let mut offsets = [0usize; 256];
        let mut sum = 0usize;
        for i in 0..256 {
            offsets[i] = sum;
            sum += counts[i];
        }
        if in_scratch {
            for &r in &scratch {
                let b = extract_byte(&r, pass);
                rows[offsets[b]] = r;
                offsets[b] += 1;
            }
        } else {
            for &r in rows.iter() {
                let b = extract_byte(&r, pass);
                scratch[offsets[b]] = r;
                offsets[b] += 1;
            }
        }
        in_scratch = !in_scratch;
    }
    if in_scratch {
        rows.copy_from_slice(&scratch);
    }
}

/// Stable LSD 8-bit radix sort over `PackedRow` ordered by `(key, row)`.
pub fn rank_lsd_radix_sort_64(rows: &mut [PackedRow]) {
    lsd_radix_sort_by(
        rows,
        8,
        |r, pass| ((r.key >> (pass * 8)) & 0xFF) as usize,
        |a, b| a.key.cmp(&b.key).then_with(|| a.row.cmp(&b.row)),
    );
}

/// Stable LSD 8-bit radix sort over `PackedRow128` ordered by `(hi, lo, row)`.
pub fn rank_lsd_radix_sort_128(rows: &mut [PackedRow128]) {
    lsd_radix_sort_by(
        rows,
        16,
        |r, pass| {
            let v = if pass >= 8 { r.hi } else { r.lo };
            ((v >> ((pass & 7) * 8)) & 0xFF) as usize
        },
        |a, b| {
            a.hi.cmp(&b.hi)
                .then_with(|| a.lo.cmp(&b.lo))
                .then_with(|| a.row.cmp(&b.row))
        },
    );
}
