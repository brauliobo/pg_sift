//! Pure-Rust star-join dense/hash table sizing, arena growth, bitmap iteration,
//! and dense-reserve planning (`src/agg/star/{dense,exec}.h`).

pub const STAR_MAX_KEYS: usize = 8;
pub const STAR_MAX_PAY: usize = 16;
pub const STAR_SSC_INT: u32 = 0;
pub const STAR_SSC_STR: u32 = 2;

pub(crate) const STAR_MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
pub(crate) const STAR_MAXALIGN: u64 = 8;
pub const STAR_DENSE_KEY_MAX: i64 = i64::MAX / 4;
pub(crate) const STAR_DENSE_MIN_CAP: u64 = 64;
pub(crate) const STAR_DENSE_SMALL_BYTES: u64 = 16_384;

const INDEX_ROW_BYTES: u64 = 4 + 20;
const RANGE_ROW_BYTES: u64 = 20 + 32 + 24;

#[inline]
pub(crate) const fn star_maxalign(len: u64) -> u64 {
    (len + (STAR_MAXALIGN - 1)) & !(STAR_MAXALIGN - 1)
}

#[inline]
pub(crate) const fn star_bitmap_bytes(cap: u64) -> u64 {
    cap.div_ceil(64) * 8
}

#[inline]
pub(crate) const fn star_pay_width_for(pcls: u32, pwidth: u8) -> u32 {
    if pcls == STAR_SSC_INT {
        if pwidth != 0 { pwidth as u32 } else { 8 }
    } else {
        8
    }
}

/// Computes bytes used by the dense table for `cap` slots and `arena_cap` arena bytes.
pub fn star_dense_bytes_calc(
    npay: usize,
    pcls: &[u32],
    pwidth: &[u8],
    cap: u64,
    arena_cap: u64,
) -> u64 {
    let mut slot = 0u64;
    for c in 0..npay {
        slot += u64::from(star_pay_width_for(pcls[c], pwidth[c]))
            + if pcls[c] == STAR_SSC_STR { 4 } else { 0 };
    }
    cap * slot + star_bitmap_bytes(cap) * (1 + npay as u64) + arena_cap
}

/// Computes grown arena capacity to fit `len` additional bytes.
#[inline]
pub fn star_arena_grown_calc(arena_used: u64, arena_cap: u64, len: u64) -> u64 {
    let need = star_maxalign(arena_used) + len;
    if arena_cap > 0 && need <= arena_cap {
        arena_cap
    } else {
        (arena_cap * 2).max(need.max(1024))
    }
}

/// Minimum integer payload storage width (`1`, `2`, `4`, or `8` bytes) for `value`.
#[inline]
pub const fn star_payload_width(value: i64) -> u8 {
    if value >= i8::MIN as i64 && value <= i8::MAX as i64 {
        1
    } else if value >= i16::MIN as i64 && value <= i16::MAX as i64 {
        2
    } else if value >= i32::MIN as i64 && value <= i32::MAX as i64 {
        4
    } else {
        8
    }
}

/// Returns the first occupied slot `>= s` in dense bitmap `dhas`, or `dcap` if none.
pub fn star_dense_next_slot(dhas: &[u64], dcap: u64, s: u64) -> u64 {
    if s >= dcap {
        return dcap;
    }
    let nwords = dcap.div_ceil(64);
    let mut w = s >> 6;
    let mut bits = dhas[w as usize] & (!0u64 << (s & 63));
    while bits == 0 {
        w += 1;
        if w == nwords {
            return dcap;
        }
        bits = dhas[w as usize];
    }
    (w << 6) + u64::from(bits.trailing_zeros())
}

/// Slot bytes in hash form for a star dimension shape.
pub(crate) fn star_hash_slot_bytes(
    nkeys: usize,
    npay: usize,
    kcls: &[u32],
    pcls: &[u32],
    is_period: bool,
) -> u64 {
    let mut b = 0u64;
    for &c in kcls.iter().take(nkeys) {
        b += 9 + if c == STAR_SSC_STR { 4 } else { 0 };
    }
    for &c in pcls.iter().take(npay) {
        b += 9 + if c == STAR_SSC_STR { 4 } else { 0 };
    }
    b + if is_period { 17 } else { 0 }
}

#[derive(Debug)]
pub struct StarHashTableBytesArgs<'a0, 'a1> {
    pub nkeys: usize,
    pub npay: usize,
    pub kcls: &'a0 [u32],
    pub pcls: &'a1 [u32],
    pub is_period: bool,
    pub cap: u32,
    pub nrows: u32,
    pub arena_cap: u64,
    pub ht_cap: u32,
}
/// Total hash-form bytes for `cap`, `nrows`, `arena_cap`, `ht_cap`.
pub fn star_hash_table_bytes(
    StarHashTableBytesArgs {
        nkeys,
        npay,
        kcls,
        pcls,
        is_period,
        cap,
        nrows,
        arena_cap,
        ht_cap,
    }: StarHashTableBytesArgs<'_, '_>,
) -> u64 {
    u64::from(cap) * star_hash_slot_bytes(nkeys, npay, kcls, pcls, is_period)
        + arena_cap
        + u64::from(nrows)
            * if is_period {
                RANGE_ROW_BYTES
            } else {
                INDEX_ROW_BYTES
            }
        + u64::from(ht_cap) * 4
}

/// Minimum hash-table bytes for 1 row (`sift_star_min_hash_bytes`).
pub fn star_min_hash_bytes_calc(
    nkeys: usize,
    npay: usize,
    kcls: &[u32],
    pcls: &[u32],
    is_period: bool,
) -> u64 {
    let has_str = kcls.iter().take(nkeys).any(|&c| c == STAR_SSC_STR)
        || pcls.iter().take(npay).any(|&c| c == STAR_SSC_STR);
    star_hash_table_bytes(StarHashTableBytesArgs {
        nkeys,
        npay,
        kcls,
        pcls,
        is_period,
        cap: 64,
        nrows: 1,
        arena_cap: if has_str { 1024 } else { 0 },
        ht_cap: 0,
    })
}

/// Hash-form bytes for `nrows` rows and `arena_cap` arena bytes (`sift_star_hash_bytes`).
pub fn star_hash_bytes_calc(
    nkeys: usize,
    npay: usize,
    kcls: &[u32],
    pcls: &[u32],
    is_period: bool,
    nrows: u32,
    arena_cap: u64,
) -> u64 {
    let mut cap = 64u32;
    while cap < nrows && cap <= u32::MAX / 2 {
        cap *= 2;
    }
    star_hash_table_bytes(StarHashTableBytesArgs {
        nkeys,
        npay,
        kcls,
        pcls,
        is_period,
        cap,
        nrows,
        arena_cap,
        ht_cap: 0,
    })
}

/// Planner estimate of hash-form bytes (`sift_star_table_est`).
pub fn star_table_est_calc(
    nkeys: usize,
    npay: usize,
    kcls: &[u32],
    pcls: &[u32],
    is_period: bool,
    nrows: f64,
    str_bytes: f64,
) -> f64 {
    let cap = nrows.max(64.0).log2().ceil().exp2();
    let arena = if str_bytes > 0.0 {
        (nrows * str_bytes).max(1024.0).log2().ceil().exp2()
    } else {
        0.0
    };
    let row_b = if is_period {
        RANGE_ROW_BYTES
    } else {
        INDEX_ROW_BYTES
    } as f64;
    cap * (star_hash_slot_bytes(nkeys, npay, kcls, pcls, is_period) as f64) + arena + nrows * row_b
}

#[derive(Debug)]
pub struct StarDenseEstCalcArgs<'a0, 'a1> {
    pub dense_shape: bool,
    pub npay: usize,
    pub pcls: &'a0 [u32],
    pub pwidth: &'a1 [u8],
    pub budget: u64,
    pub dense_max_limit: i64,
    pub nrows: f64,
    pub span: f64,
    pub str_bytes: f64,
}
/// Planner estimate of dense-form bytes, or `-1.0` if ineligible (`sift_star_dense_est`).
pub fn star_dense_est_calc(
    StarDenseEstCalcArgs {
        dense_shape,
        npay,
        pcls,
        pwidth,
        budget,
        dense_max_limit,
        nrows,
        span,
        str_bytes,
    }: StarDenseEstCalcArgs<'_, '_>,
) -> f64 {
    let cap = (span * 1.5).max(64.0);
    if !dense_shape
        || dense_max_limit <= 0
        || !cap.is_finite()
        || cap < 0.0
        || cap > (dense_max_limit as f64)
    {
        return -1.0;
    }
    let base = star_dense_bytes_calc(npay, pcls, pwidth, cap as u64, 0) as f64;
    let arena = if str_bytes > 0.0 {
        (nrows * str_bytes).max(1024.0).log2().ceil().exp2()
    } else {
        0.0
    };
    let dense = base + arena;
    let max_b = budget.min(STAR_MAX_ALLOC_SIZE) as f64;
    if dense <= max_b { dense } else { -1.0 }
}

/// Computes maximum dense slots within `budget` and `arena_cap`.
pub fn star_dense_cap_slots(
    npay: usize,
    pcls: &[u32],
    pwidth: &[u8],
    budget: u64,
    arena_cap: u64,
) -> u64 {
    let limit = budget.min(STAR_MAX_ALLOC_SIZE);
    let one = star_dense_bytes_calc(npay, pcls, pwidth, 64, 0);
    let fixed = star_dense_bytes_calc(npay, pcls, pwidth, 0, arena_cap);
    if limit <= fixed || one == 0 {
        0
    } else {
        (limit - fixed) / one * 64
    }
}

pub(crate) struct StarDenseFitsHashArgs<'a0, 'a1, 'a2> {
    pub(crate) nkeys: usize,
    pub(crate) npay: usize,
    pub(crate) kcls: &'a0 [u32],
    pub(crate) pcls: &'a1 [u32],
    pub(crate) pwidth: &'a2 [u8],
    pub(crate) is_period: bool,
    pub(crate) dense_span: u32,
    pub(crate) est_rows: u32,
    pub(crate) cap: u64,
    pub(crate) nrows: u32,
}
/// Checks whether dense form with `cap` slots is compact relative to hash form.
pub(crate) fn star_dense_fits_hash(
    StarDenseFitsHashArgs {
        nkeys,
        npay,
        kcls,
        pcls,
        pwidth,
        is_period,
        dense_span,
        est_rows,
        cap,
        nrows,
    }: StarDenseFitsHashArgs<'_, '_, '_>,
) -> bool {
    let dense = star_dense_bytes_calc(npay, pcls, pwidth, cap, 0);
    let est = nrows.max(est_rows);
    if dense_span > 0 && cap <= u64::from(dense_span) * 2 {
        return true;
    }
    dense <= STAR_DENSE_SMALL_BYTES
        || dense <= star_hash_bytes_calc(nkeys, npay, kcls, pcls, is_period, est, 0) * 2
}

/// Plan returned by `star_dense_plan_reserve` for updating a dense dimension table.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DenseReservePlan {
    pub pay_grows: bool,
    pub need_widen: bool,
    pub new_base: i64,
    pub new_cap: u64,
}

#[derive(Debug)]
pub struct StarDensePlanReserveArgs<'a0, 'a1, 'a2, 'a3> {
    pub nkeys: usize,
    pub npay: usize,
    pub kcls: &'a0 [u32],
    pub pcls: &'a1 [u32],
    pub old_pwidth: &'a2 [u8],
    pub new_pwidth: &'a3 [u8],
    pub is_period: bool,
    pub dense_span: u32,
    pub est_rows: u32,
    pub budget: u64,
    pub dcap: u32,
    pub dbase: i64,
    pub nrows: u32,
    pub hull_min: i64,
    pub hull_max: i64,
    pub arena_cap: u64,
    pub grown_arena_cap: u64,
    pub strs: u64,
    pub k: i64,
    pub cap_lim: u64,
}
/// Pure planning decision for `sift_star_dense_reserve`.
pub fn star_dense_plan_reserve(
    StarDensePlanReserveArgs {
        nkeys,
        npay,
        kcls,
        pcls,
        old_pwidth,
        new_pwidth,
        is_period,
        dense_span,
        est_rows,
        budget,
        dcap,
        dbase,
        nrows,
        hull_min,
        hull_max,
        arena_cap,
        grown_arena_cap,
        strs,
        k,
        cap_lim,
    }: StarDensePlanReserveArgs<'_, '_, '_, '_>,
) -> Option<DenseReservePlan> {
    let limit = budget.min(STAR_MAX_ALLOC_SIZE);
    let pay_grows = (0..npay).any(|c| new_pwidth[c] != old_pwidth[c]);
    let need_widen = dcap == 0 || (k as u64).wrapping_sub(dbase as u64) >= u64::from(dcap);
    let mut cap = u64::from(dcap);
    let mut base = dbase;

    if need_widen {
        let lo = if nrows > 0 { hull_min.min(k) } else { k };
        let hi = if nrows > 0 { hull_max.max(k) } else { k };
        let span = (hi - lo) as u64 + 1;
        let clamped_lim = cap_lim.min(u64::from(u32::MAX / 2));
        cap = span
            .max(u64::from(dcap) * 2)
            .max(STAR_DENSE_MIN_CAP)
            .min(clamped_lim);
        if cap < span || cap <= u64::from(dcap) {
            return None;
        }
        if !star_dense_fits_hash(StarDenseFitsHashArgs {
            nkeys,
            npay,
            kcls,
            pcls,
            pwidth: new_pwidth,
            is_period,
            dense_span,
            est_rows,
            cap,
            nrows: nrows + 1,
        }) {
            return None;
        }
        base = if dcap == 0 {
            lo
        } else if k < dbase {
            lo - (cap - span) as i64
        } else {
            dbase.max(hi - cap as i64 + 1)
        };
        if dcap > 0 && base != dbase {
            let old_b = star_dense_bytes_calc(npay, pcls, new_pwidth, u64::from(dcap), arena_cap);
            let new_b = star_dense_bytes_calc(npay, pcls, new_pwidth, cap, 0);
            if old_b + new_b > limit {
                return None;
            }
        }
    } else if pay_grows {
        let b = star_dense_bytes_calc(npay, pcls, new_pwidth, u64::from(dcap), grown_arena_cap);
        if b > limit
            || !star_dense_fits_hash(StarDenseFitsHashArgs {
                nkeys,
                npay,
                kcls,
                pcls,
                pwidth: new_pwidth,
                is_period,
                dense_span,
                est_rows,
                cap: u64::from(dcap),
                nrows: nrows + 1,
            })
        {
            return None;
        }
    } else if strs > 0
        && star_dense_bytes_calc(npay, pcls, new_pwidth, u64::from(dcap), grown_arena_cap) > limit
    {
        return None;
    }

    Some(DenseReservePlan {
        pay_grows,
        need_widen,
        new_base: base,
        new_cap: cap,
    })
}
