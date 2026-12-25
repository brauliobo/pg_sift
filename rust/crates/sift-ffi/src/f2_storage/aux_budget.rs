//! C-ABI FFI exports for `SiftAuxBudget` (`src/col/f2/aux_budget.h`),
//! replacing `src/col/f2/aux_budget.c`.

pub const SIFT_AUX_CAP_PERMILLE: u64 = 10;
pub const SIFT_AUX_COMP_CAP_PERMILLE: u64 = 15;
pub const SIFT_AUX_STATS_PERMYRIAD: u64 = 15;
pub const SIFT_AUX_SKIP_COMP_PERMILLE: u64 = 5;
pub const SIFT_AUX_STATS_MIN_ROWS: u32 = 4096;
pub const SIFT_AUX_SKIP_MIN_ROWS: u32 = 16384;
pub const SIFT_AUX_KLL_MIN_ROWS: u32 = 32768;
pub const SIFT_AUX_KLL_FULL_ROWS: u32 = 131_072;
pub const SIFT_AUX_KLL_SMALL_K: u32 = 100;
pub const SIFT_AUX_BLOOM_MIN_NDV: u64 = 65;
pub const SIFT_AUX_TRIGRAM_MIN_AVG: u64 = 12;
pub const SIFT_PACKED_SLOT_MAX_BYTES: u64 = 2000;

/// C-ABI mirror of `SiftAuxBudget` in `src/col/f2/aux_budget.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftAuxBudget {
    pub cap: u64,
    pub rem: u64,
    pub d_total: u64,
    pub d_comp: u64,
    pub nrows: u32,
    pub ng: u32,
    pub level: u32,
}

/// # Safety
/// `b` must point to writable `SiftAuxBudget` storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_begin(
    b: *mut SiftAuxBudget,
    d_total: u64,
    mut d_comp: u64,
    fixed_inline: u64,
    nrows: u32,
    ng: u32,
    level: u32,
) {
    if b.is_null() {
        return;
    }
    d_comp = d_comp.min(d_total);
    let mut cap = (d_total.wrapping_mul(SIFT_AUX_CAP_PERMILLE) / 1000)
        .min(d_comp.wrapping_mul(SIFT_AUX_COMP_CAP_PERMILLE) / 1000);
    if d_total.wrapping_add(fixed_inline) <= SIFT_PACKED_SLOT_MAX_BYTES {
        cap = 0;
    }
    // SAFETY: `b` is valid writable storage.
    unsafe {
        *b = SiftAuxBudget {
            cap,
            rem: cap,
            d_total,
            d_comp,
            nrows,
            ng,
            level,
        };
    }
}

/// # Safety
/// `b` must point to a valid `SiftAuxBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_charge(b: *mut SiftAuxBudget, bytes: u64) -> bool {
    if b.is_null() {
        return false;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    let fits = bytes <= br.rem;
    br.rem = if fits { br.rem - bytes } else { 0 };
    fits
}

/// # Safety
/// `b` must point to a valid `SiftAuxBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_marks(b: *mut SiftAuxBudget, nbytes: u64) -> bool {
    if b.is_null() {
        return false;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    if br.ng < 2 {
        return false;
    }
    br.rem -= br.rem.min(nbytes);
    true
}

/// # Safety
/// `b` must point to a valid `SiftAuxBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_col_stats(b: *mut SiftAuxBudget, nbytes: u64) -> bool {
    if b.is_null() {
        return false;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    let stats_cap = br
        .rem
        .min(br.d_total.wrapping_mul(SIFT_AUX_STATS_PERMYRIAD) / 10000);
    if br.ng <= 1 || br.nrows < SIFT_AUX_STATS_MIN_ROWS || nbytes > stats_cap {
        return false;
    }
    // SAFETY: `b` is valid.
    unsafe { sift_aux_charge(b, nbytes) }
}

/// # Safety
/// `b` must point to a valid `SiftAuxBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_skip_budget(b: *const SiftAuxBudget) -> u64 {
    if b.is_null() {
        return 0;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &*b };
    if br.nrows < SIFT_AUX_SKIP_MIN_ROWS {
        0
    } else {
        br.rem
            .min(br.d_comp.wrapping_mul(SIFT_AUX_SKIP_COMP_PERMILLE) / 1000)
    }
}

/// # Safety
/// `b` must point to a valid `SiftAuxBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_kll_k(b: *const SiftAuxBudget, spec_k: u32) -> u32 {
    if b.is_null() {
        return 0;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &*b };
    if br.level == 0 || br.nrows < SIFT_AUX_KLL_MIN_ROWS {
        0
    } else if br.nrows < SIFT_AUX_KLL_FULL_ROWS {
        spec_k.min(SIFT_AUX_KLL_SMALL_K)
    } else {
        spec_k
    }
}

/// # Safety
/// `b` must point to a valid `SiftAuxBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_bloom_ok(b: *const SiftAuxBudget, ndv: u64) -> bool {
    if b.is_null() {
        return false;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &*b };
    br.nrows >= SIFT_AUX_SKIP_MIN_ROWS && ndv >= SIFT_AUX_BLOOM_MIN_NDV
}

/// # Safety
/// `b` must point to a valid `SiftAuxBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_trigram_ok(
    b: *const SiftAuxBudget,
    is_text: bool,
    avg_len: u64,
    promoted_or_dict: bool,
) -> bool {
    if b.is_null() {
        return false;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &*b };
    br.nrows >= SIFT_AUX_SKIP_MIN_ROWS
        && is_text
        && avg_len >= SIFT_AUX_TRIGRAM_MIN_AVG
        && !promoted_or_dict
}
