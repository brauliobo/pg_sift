//! Aggregate/window function safety tables, RLS memo cache, and execution flag helpers
//! replacing core logic of `src/agg/{safety,safety_expr,safety_rls,sort_raises}.c`.

use core::ffi::{c_int, c_void};
use std::cell::RefCell;

const EXEC_FLAG_REWIND: c_int = 0x0004;
const EXEC_FLAG_BACKWARD: c_int = 0x0008;
const EXEC_FLAG_MARK: c_int = 0x0010;

/// Builtin aggregate/window function OIDs that never raise on valid inputs (`agg_fn_raises`).
const SAFE_AGG_FNS: [u32; 78] = [
    2803, 2147, 2517, 2518, 2519, 3100, 3101, 3102, 3103, 3104, 2109, 2108, 2107, 2102, 2101, 2100,
    2156, 2155, 2154, 2714, 2713, 2712, 2726, 2725, 2724, 2150, 2149, 2148, 2643, 2642, 2641, 2720,
    2719, 2718, 2335, 3538, 3545, 3984, 2133, 2132, 2131, 2134, 2135, 2136, 2146, 2138, 2139, 2140,
    2142, 2143, 2144, 2141, 2145, 2245, 2798, 3565, 4190, 5100, 2117, 2116, 2115, 2118, 2119, 2120,
    2130, 2122, 2123, 2124, 2126, 2127, 2128, 2125, 2129, 2244, 2797, 3564, 4189, 5099,
];

/// Builtin lag/lead/first_value/last_value window function OIDs.
const SAFE_WINFNS: [u32; 8] = [3106, 3107, 3108, 3109, 3110, 3111, 3112, 3113];

/// Builtin widening-to-float8 cast function OIDs.
const WIDEN_F8_FNS: [u32; 4] = [235, 316, 482, 311];

/// Returns whether executor flags require rescan support (`agg_eflags_rescannable`).
#[unsafe(no_mangle)]
pub extern "C" fn agg_eflags_rescannable(eflags: c_int) -> bool {
    (eflags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0
}

/// Returns whether aggregate/window function `fid` may raise (`agg_fn_raises`).
#[unsafe(no_mangle)]
pub extern "C" fn agg_fn_raises(fid: u32) -> bool {
    !SAFE_AGG_FNS.contains(&fid)
}

/// Returns whether window function `fid` is unconditionally safe (`lag`/`lead`/`first_value`/`last_value`).
pub extern "C" fn sift_rs_agg_winfunc_always_safe(fid: u32) -> bool {
    SAFE_WINFNS.contains(&fid)
}

/// Returns whether `fid` widens an integer or float4 to float8.
pub extern "C" fn sift_rs_agg_float8_widened_fn(fid: u32) -> bool {
    WIDEN_F8_FNS.contains(&fid)
}

#[derive(Copy, Clone, Default)]
struct RlsMemoSlot {
    root: usize,
    parse: usize,
    has_rls: bool,
}

struct RlsMemoCache {
    slots: [RlsMemoSlot; 8],
    next: usize,
}

thread_local! {
    static RLS_MEMO: RefCell<RlsMemoCache> = const {
        RefCell::new(RlsMemoCache {
            slots: [RlsMemoSlot { root: 0, parse: 0, has_rls: false }; 8],
            next: 0,
        })
    };
}

/// Looks up cached RLS status for `(root, parse)` (`agg_query_has_rls`).
///
/// # Safety
/// `out` must be writable.
pub unsafe extern "C" fn sift_rs_rls_memo_get(
    root: *const c_void,
    parse: *const c_void,
    out: *mut bool,
) -> bool {
    let (r, p) = (root as usize, parse as usize);
    RLS_MEMO.with(|cell| {
        let m = cell.borrow();
        for s in &m.slots {
            if s.root == r && s.parse == p && r != 0 {
                // SAFETY: caller provides writable `out`.
                unsafe { *out = s.has_rls };
                return true;
            }
        }
        false
    })
}

/// Stores cached RLS status for `(root, parse)` (`agg_query_has_rls`).
pub extern "C" fn sift_rs_rls_memo_put(root: *const c_void, parse: *const c_void, has_rls: bool) {
    let (r, p) = (root as usize, parse as usize);
    RLS_MEMO.with(|cell| {
        let mut m = cell.borrow_mut();
        let idx = m.next & 7;
        m.next = m.next.wrapping_add(1);
        m.slots[idx] = RlsMemoSlot {
            root: r,
            parse: p,
            has_rls,
        };
    });
}

/// Evicts any cached RLS memo entry matching `root` (invoked on planner context reset).
pub extern "C" fn sift_rs_rls_memo_evict(root: *const c_void) {
    let r = root as usize;
    RLS_MEMO.with(|cell| {
        let mut m = cell.borrow_mut();
        for s in &mut m.slots {
            if s.root == r {
                s.root = 0;
                s.parse = 0;
            }
        }
    });
}
