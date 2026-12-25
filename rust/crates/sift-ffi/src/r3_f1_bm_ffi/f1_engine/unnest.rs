//! Pure-Rust bitmask helpers for Format 1 LATERAL unnest (`f1_pg_eng_unnest_a.c`).

use core::ffi::c_int;

/// Pure-Rust test-need mask combinator for `store_ops_unnest_test.c`.
///
/// # Safety
/// `held`, `yes`, `known`, `mask` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_unnest_apply_need(
    need: c_int,
    nullable: bool,
    words: u32,
    held: *const u64,
    yes: *const u64,
    known: *const u64,
    mask: *mut u64,
) {
    let w = words as usize;
    // SAFETY: all bitmap pointers have at least `w` u64 words.
    let (h, y, k, m) = unsafe {
        (
            core::slice::from_raw_parts(held, w),
            core::slice::from_raw_parts(yes, w),
            core::slice::from_raw_parts(known, w),
            core::slice::from_raw_parts_mut(mask, w),
        )
    };
    for i in 0..w {
        let pass = match need {
            0 => u64::MAX,
            1 => y[i],
            _ => {
                if nullable {
                    k[i] & !y[i]
                } else {
                    !y[i]
                }
            }
        };
        m[i] &= !h[i] | pass;
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_unnest_need_met(
    need: c_int,
    nullable: bool,
    yes: bool,
    known: bool,
) -> bool {
    match need {
        0 => true,
        1 => yes,
        _ => {
            if nullable {
                known && !yes
            } else {
                !yes
            }
        }
    }
}
