//! Server NaN addition operand-order probe replacing `src/core/nan_fold.c` and `src/core/nan_probe.c`.

use core::ffi::c_int;
use core::sync::atomic::{AtomicU8, Ordering};

const SIFT_NAN_NOPS: usize = 4;
const SIFT_NAN_ACC8: usize = 2;
const SIFT_NAN_ACC4: usize = 3;

/// Per-op bitmask indicating when `prev + next` keeps `next` (`src/core/nan_fold.h`).
#[unsafe(no_mangle)]
pub static sift_nan_next: [AtomicU8; SIFT_NAN_NOPS] = [const { AtomicU8::new(0) }; SIFT_NAN_NOPS];

use crate::r3_core_ffi::core_entry_pg_ops::flip7_nan_probe_add as sift_flip7_nan_probe_add;

/// Probes PostgreSQL's `float8pl`, `float4pl`, `float8_accum`, and `float4_accum`
/// NaN propagation rules and populates `sift_nan_next`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_nan_init() {
    let mut next_masks = [0u8; SIFT_NAN_NOPS];
    for (op, slot) in next_masks.iter_mut().enumerate() {
        let accum = op == SIFT_NAN_ACC8 || op == SIFT_NAN_ACC4;
        let limit = if accum { 2 } else { 4 };
        let mut mask = 0u8;
        for k in 0..limit {
            let mut want_bits = 0u64;
            // SAFETY: `sift_flip7_nan_probe_add` wraps PG fmgr calls in `PG_TRY`.
            let sum_bits = unsafe {
                sift_flip7_nan_probe_add(op as c_int, (k & 2) != 0, (k & 1) != 0, &mut want_bits)
            };
            if sum_bits == want_bits {
                mask |= 1u8 << k;
            }
        }
        if accum {
            mask |= mask << 2;
        }
        *slot = mask;
    }
    for (slot, val) in sift_nan_next.iter().zip(next_masks) {
        slot.store(val, Ordering::Release);
    }
}
