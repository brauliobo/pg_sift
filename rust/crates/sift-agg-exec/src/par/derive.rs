//! Safe compute-thread derivation loops for active row bitmaps (`#![forbid(unsafe_code)]`).
//!
//! Drained from `agg1_exec_ffi/par_derive.rs`.

/// Extracts minute (`unit_us == 60_000_000`) or hour (`unit_us != 60_000_000`) from a finite
/// PostgreSQL timestamp; returns `None` for +/-infinity.
#[inline]
#[must_use]
pub const fn vx_extract_one(ts: i64, unit_us: i64) -> Option<i64> {
    if ts == i64::MIN || ts == i64::MAX {
        return None;
    }
    let m = if unit_us == 60_000_000 { 60i64 } else { 24i64 };
    let q = ts / unit_us - if ts % unit_us < 0 { 1 } else { 0 };
    Some(((q % m) + m) % m)
}

/// Iterates `(dense_out_idx, raw_row_idx)` for every set bit in `active`.
#[inline]
pub fn for_each_active_bit(active: &[u64], mut f: impl FnMut(usize, usize)) {
    let mut i = 0usize;
    for (w, &word) in active.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            f(i, r);
            i += 1;
        }
    }
}

/// Gathers active `i64` values XORed with `xor_mask` into `out`.
pub fn gather_active_i64(active: &[u64], src: &[i64], xor_mask: u64, out: &mut [u64]) {
    for_each_active_bit(active, |i, r| {
        out[i] = (src[r] as u64) ^ xor_mask;
    });
}

/// Extracts minute/hour from active timestamps XORed with `xor_mask`, returning `false` if any
/// active row was infinite.
pub fn extract_active_ts(
    active: &[u64],
    src: &[i64],
    unit_us: i64,
    xor_mask: u64,
    out: &mut [u64],
) -> bool {
    let mut all_ok = true;
    for_each_active_bit(active, |i, r| {
        let x = match vx_extract_one(src[r], unit_us) {
            Some(v) => v,
            None => {
                all_ok = false;
                0
            }
        };
        out[i] = (x as u64) ^ xor_mask;
    });
    all_ok
}

/// NULL-aware generic active-row integer derivation into `out` with optional `knulls` and `nonnull_cnt`.
#[inline]
pub(crate) fn fill_active_int_with(
    active: &[u64],
    isnull: &[u8],
    xor_mask: u64,
    out: &mut [u64],
    mut knulls: Option<&mut [u64]>,
    kbit: u32,
    mut nonnull_cnt: Option<&mut [u64]>,
    mut eval_row: impl FnMut(usize) -> u64,
) -> bool {
    let mut saw_null = false;
    for_each_active_bit(active, |i, r| {
        if isnull[r] != 0 {
            saw_null = true;
            if let Some(ref mut kn) = knulls {
                out[i] = u64::MAX;
                kn[i] |= 1u64 << kbit;
            } else {
                out[i] = 0;
            }
            if let Some(ref mut nc) = nonnull_cnt {
                nc[i] = 0;
            }
            return;
        }
        out[i] = eval_row(r) ^ xor_mask;
        if let Some(ref mut nc) = nonnull_cnt {
            nc[i] = 1;
        }
    });
    saw_null
}

#[derive(Debug)]
pub struct FillActiveIntPlainArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub active: &'a0 [u64],
    pub src: &'a1 [i64],
    pub isnull: &'a2 [u8],
    pub xor_mask: u64,
    pub out: &'a3 mut [u64],
    pub knulls: Option<&'a4 mut [u64]>,
    pub kbit: u32,
    pub nonnull_cnt: Option<&'a5 mut [u64]>,
}
/// NULL-aware plain integer gather into `out` with optional `knulls` bitmask and `nonnull_cnt`.
pub fn fill_active_int_plain(
    FillActiveIntPlainArgs {
        active,
        src,
        isnull,
        xor_mask,
        out,
        knulls,
        kbit,
        nonnull_cnt,
    }: FillActiveIntPlainArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    fill_active_int_with(
        active,
        isnull,
        xor_mask,
        out,
        knulls,
        kbit,
        nonnull_cnt,
        |r| src[r] as u64,
    )
}

#[derive(Debug)]
pub struct FillActiveIntExtractArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub active: &'a0 [u64],
    pub src: &'a1 [i64],
    pub isnull: &'a2 [u8],
    pub unit_us: i64,
    pub xor_mask: u64,
    pub out: &'a3 mut [u64],
    pub knulls: Option<&'a4 mut [u64]>,
    pub kbit: u32,
    pub nonnull_cnt: Option<&'a5 mut [u64]>,
}
/// NULL-aware timestamp extract into `out`. Returns `(all_ok, saw_null)`.
pub fn fill_active_int_extract(
    FillActiveIntExtractArgs {
        active,
        src,
        isnull,
        unit_us,
        xor_mask,
        out,
        knulls,
        kbit,
        nonnull_cnt,
    }: FillActiveIntExtractArgs<'_, '_, '_, '_, '_, '_>,
) -> (bool, bool) {
    let mut all_ok = true;
    let saw_null = fill_active_int_with(
        active,
        isnull,
        xor_mask,
        out,
        knulls,
        kbit,
        nonnull_cnt,
        |r| match vx_extract_one(src[r], unit_us) {
            Some(v) => v as u64,
            None => {
                all_ok = false;
                0
            }
        },
    );
    (all_ok, saw_null)
}
