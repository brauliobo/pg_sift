//! Rust orchestration for Format 1 engine misc helpers (`f1_pg_eng_misc_{a,b}.c`):
//! TID narrowing, JSON key-exists/type batching, dictionary text pass, hybrid batch
//! conversion/folding, scope member dedup, and match TID page grouping.

use core::ffi::{c_char, c_int, c_void};

use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::SiftStrViewC;

/// Narrows `mask` in place via `keeps_cb(ctx, tag[r])`, returning true if any bit remains set.
///
/// # Safety
/// `mask` must have at least `(n + 63) / 64` words; `tags` must have `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_tid_narrow_loop(
    n: c_int,
    mask: *mut u64,
    tags: *const u64,
    keeps_cb: unsafe extern "C" fn(ctx: *mut c_void, tag: u64) -> bool,
    ctx: *mut c_void,
) -> bool {
    let nu = n.max(0) as usize;
    let words = (nu + 63) / 64;
    for r in 0..nu {
        let w = r >> 6;
        let b = r & 63;
        if ((unsafe { *mask.add(w) } >> b) & 1) != 0 && !unsafe { keeps_cb(ctx, *tags.add(r)) } {
            unsafe { *mask.add(w) &= !(1u64 << b) };
        }
    }
    let mut left = 0u64;
    for w in 0..words {
        left |= unsafe { *mask.add(w) };
    }
    left != 0
}

/// Batches set rows needing heap JSONB key-exists checks in chunks of `vec_len`.
///
/// # Safety
/// All bitmaps must have at least `(nrow + 63) / 64` words.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_filter_key_loop(
    nrow: u32,
    given: *const u64,
    bits: *mut u64,
    ovf: *const u64,
    known: bool,
    rootless: bool,
    vec_len: usize,
    flush_cb: unsafe extern "C" fn(ctx: *mut c_void, rows: *const u32, n: c_int),
    ctx: *mut c_void,
) -> bool {
    let mut rows = Vec::with_capacity(vec_len);
    for r in 0..nrow {
        let w = (r >> 6) as usize;
        let b = r & 63;
        if ((unsafe { *given.add(w) } >> b) & 1) == 0 {
            continue;
        }
        if ((unsafe { *bits.add(w) } >> b) & 1) != 0 {
            continue;
        }
        if known && !rootless && (ovf.is_null() || ((unsafe { *ovf.add(w) } >> b) & 1) == 0) {
            continue;
        }
        if rows.len() == vec_len {
            unsafe { flush_cb(ctx, rows.as_ptr(), rows.len() as c_int) };
            rows.clear();
        }
        rows.push(r);
    }
    if !rows.is_empty() {
        unsafe { flush_cb(ctx, rows.as_ptr(), rows.len() as c_int) };
    }
    let words = ((nrow + 63) / 64) as usize;
    for w in 0..words {
        if unsafe { *bits.add(w) } != 0 {
            return true;
        }
    }
    false
}

/// Unpacks a bitmap `lut` into `pass[0..ndict]` (negated when `negate` is true).
///
/// # Safety
/// `lut` must have `(ndict + 63) / 64` words and `pass` must have `ndict` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_lut_to_pass(
    ndict: u32,
    lut: *const u64,
    negate: bool,
    pass: *mut bool,
) {
    for c in 0..ndict {
        let bit = ((unsafe { *lut.add((c >> 6) as usize) } >> (c & 63)) & 1) != 0;
        unsafe { *pass.add(c as usize) = bit != negate };
    }
}

/// Applies dictionary `pass` table to `bits` over `nrow` rows, returning true if any row remains.
///
/// # Safety
/// `bits` and optional `ovf`/`isnull`/`codes` must be valid for `nrow` rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_text_pass_rows(
    nrow: u32,
    bits: *mut u64,
    ovf: *const u64,
    isnull: *const u8,
    codes: *const u32,
    pass: *const bool,
) -> bool {
    let mut left = false;
    for r in 0..nrow {
        let w = (r >> 6) as usize;
        let b = r & 63;
        if ((unsafe { *bits.add(w) } >> b) & 1) == 0 {
            continue;
        }
        let is_ovf = !ovf.is_null() && ((unsafe { *ovf.add(w) } >> b) & 1) != 0;
        let drop_row = !is_ovf
            && ((!isnull.is_null() && unsafe { *isnull.add(r as usize) } != 0)
                || !unsafe { *pass.add(*codes.add(r as usize) as usize) });
        if drop_row {
            unsafe { *bits.add(w) &= !(1u64 << b) };
        } else {
            left = true;
        }
    }
    left
}

/// Extracts `isnull[0..n]` from `valid` bitmap and unpacks `SiftStrView` bytes/lengths when `is_str`.
///
/// # Safety
/// Non-null output arrays must have capacity `n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_hyb_unpack_vec(
    n: c_int,
    valid: *const u64,
    isnull_out: *mut bool,
    str_views: *const SiftStrViewC,
    s_out: *mut *const c_char,
    slen_out: *mut u32,
) {
    let nu = n.max(0) as usize;
    if !isnull_out.is_null() && !valid.is_null() {
        for r in 0..nu {
            let bit = (unsafe { *valid.add(r >> 6) } >> (r & 63)) & 1;
            unsafe { *isnull_out.add(r) = bit == 0 };
        }
    }
    if !str_views.is_null() {
        for r in 0..nu {
            let sv = unsafe { &*str_views.add(r) };
            let ptr = if sv.len <= 12 {
                sv.prefix.as_ptr().cast::<c_char>()
            } else {
                sv.u as usize as *const c_char
            };
            unsafe {
                *s_out.add(r) = ptr;
                *slen_out.add(r) = sv.len;
            }
        }
    }
}

/// Builds the chunk active bitmask for `hybrid_fold_batch_scored` (including optional `maybe` recheck).
///
/// # Safety
/// `mask_out` must hold `(n + 63) / 64` words.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_hyb_fold_mask(
    off: c_int,
    n: c_int,
    live: *const u64,
    maybe: *const u64,
    tid: *const u64,
    recheck_cb: Option<unsafe extern "C" fn(arg: *mut c_void, tag: u64) -> bool>,
    recheck_arg: *mut c_void,
    mask_out: *mut u64,
) {
    let nu = n.max(0) as usize;
    let offu = off.max(0) as usize;
    let words = (nu + 63) / 64;
    let live_off = offu / 64;
    for w in 0..words {
        unsafe { *mask_out.add(w) = *live.add(live_off + w) };
    }
    if !maybe.is_null() {
        if let Some(rc) = recheck_cb {
            for r in 0..nu {
                let idx = offu + r;
                if ((unsafe { *maybe.add(idx >> 6) } >> (idx & 63)) & 1) != 0
                    && unsafe { rc(recheck_arg, *tid.add(idx)) }
                {
                    unsafe { *mask_out.add(r >> 6) |= 1u64 << (r & 63) };
                }
            }
        }
    }
    if (nu & 63) != 0 && words > 0 {
        unsafe { *mask_out.add(words - 1) &= (1u64 << (nu & 63)) - 1 };
    }
}

/// Packs `isnull[off..off+n]` into a `valid` bitmap (`vec_words` words).
///
/// # Safety
/// `valid` must have `vec_words` words; `isnull` must have `off + n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_isnull_to_valid(
    off: c_int,
    n: c_int,
    isnull: *const bool,
    valid: *mut u64,
    vec_words: usize,
) {
    for w in 0..vec_words {
        unsafe { *valid.add(w) = 0 };
    }
    let offu = off.max(0) as usize;
    for r in 0..(n.max(0) as usize) {
        if !unsafe { *isnull.add(offu + r) } {
            unsafe { *valid.add(r >> 6) |= 1u64 << (r & 63) };
        }
    }
}

/// Groups sorted `(block, offset)` pairs into per-block offset bitmasks and invokes `add_page_cb`.
///
/// # Safety
/// `blks` and `offs` must have `nt` entries; `offmask_words` is `SIFT_OFFMASK_WORDS`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_group_tids_by_block(
    blks: *const u32,
    offs: *const u16,
    nt: c_int,
    offmask_words: usize,
    add_page_cb: unsafe extern "C" fn(ctx: *mut c_void, blk: u32, offmask: *const u64),
    ctx: *mut c_void,
) {
    let n = nt.max(0) as usize;
    let mut offmask = vec![0u64; offmask_words];
    let mut i = 0usize;
    while i < n {
        offmask.fill(0);
        let blk = unsafe { *blks.add(i) };
        while i < n && unsafe { *blks.add(i) } == blk {
            let bit = usize::from(unsafe { *offs.add(i) }.saturating_sub(1));
            if (bit >> 6) < offmask_words {
                offmask[bit >> 6] |= 1u64 << (bit & 63);
            }
            i += 1;
        }
        unsafe { add_page_cb(ctx, blk, offmask.as_ptr()) };
    }
}
