//! C-ABI FFI exports for Format 1 small state machines and key-range builder:
//! - `wbuf/xst.c` (per-pass last-xid cache)
//! - `track/made.c` (recent transaction-created scope journal ring)
//! - `maint/tick.c` (4-slot per-index maintenance naptime tracker)
//! - `scan/keyrange.c` (key-cut range construction via `sift-f1-store::bound::SiftBound`)

use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_BOUND_COMPS;
use sift_abi::format::SIFT_BOUND_PAYLOAD;
use std::sync::Mutex;

use sift_f1_store::wire::SiftBound;

/// C-ABI mirror of `SiftBound` (`src/core/range.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBoundC {
    pub len: u8,
    pub ncomp: u8,
    pub bytes: [u8; SIFT_BOUND_PAYLOAD],
}

impl From<SiftBound> for SiftBoundC {
    #[inline]
    fn from(b: SiftBound) -> Self {
        Self {
            len: b.len,
            ncomp: b.ncomp,
            bytes: b.bytes,
        }
    }
}

/// C-ABI mirror of `SiftRange` (`src/core/range.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRangeC {
    pub lo: SiftBoundC,
    pub hi: SiftBoundC,
}

/// C-ABI mirror of `SiftKeyRange` (`src/core/range.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyRangeC {
    pub keys: SiftRangeC,
    pub shared: bool,
}

const MADE_N: usize = 8;
const LOOKS: usize = 4;

struct MiscState {
    xst_last: u32,
    xst_last_st: u8,
    made: [(u32, u32); MADE_N],
    #[cfg_attr(feature = "host-pg", allow(dead_code))]
    made_head: usize,
    looks: [(u32, i64); LOOKS],
}

impl MiscState {
    const fn new() -> Self {
        Self {
            xst_last: 0,
            xst_last_st: 0,
            made: [(0, 0); MADE_N],
            made_head: 0,
            looks: [(0, 0); LOOKS],
        }
    }
}

thread_local! {
    static STATE: RefCell<MiscState> = const { RefCell::new(MiscState::new()) };
}

/// Looks up the cached final status for `xid` (returns `0xFF` on cache miss).
pub extern "C" fn sift_rs_f1_wbuf_xst_cached(xid: u32) -> u8 {
    if xid == 0 {
        return 0xFF;
    }
    STATE.with(|s| {
        let st = s.borrow();
        if st.xst_last == xid {
            st.xst_last_st
        } else {
            0xFF
        }
    })
}

/// Stores the final status (`XST_COMMITTED` or `XST_ABORTED`) for `xid`.
pub extern "C" fn sift_rs_f1_wbuf_xst_store(xid: u32, status: u8) {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.xst_last = xid;
        st.xst_last_st = status;
    });
}

/// Clears the cached last-xid status (`wbuf_xst_forget`).
pub extern "C" fn wbuf_xst_forget() {
    STATE.with(|s| {
        s.borrow_mut().xst_last = 0;
    });
}

static MADE_RING_FN: Mutex<Option<extern "C" fn() -> u32>> = Mutex::new(None);

/// Registers the host `SIFT_RING_SLOT(made_ring, 8)` slot provider during PG init.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_set_made_ring_fn(f: extern "C" fn() -> u32) {
    *MADE_RING_FN.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

/// Records that `index_oid` was created at command id `cid` (`sift_col_track_made`).
pub extern "C" fn sift_rs_f1_track_made_push(index_oid: u32, cid: u32) {
    let ring_fn = *MADE_RING_FN.lock().unwrap_or_else(|e| e.into_inner());
    let ring_slot = ring_fn.map(|f| (f() as usize) % MADE_N);
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let slot = match ring_slot {
            Some(slot) => slot,
            None => {
                let s = st.made_head % MADE_N;
                st.made_head = st.made_head.wrapping_add(1);
                s
            }
        };
        st.made[slot] = (index_oid, cid);
    });
}

/// Returns whether `index_oid` was created before or at `snap_cid` (`sift_col_track_made_before`).
pub extern "C" fn sift_rs_f1_track_made_before(index_oid: u32, snap_cid: u32) -> bool {
    STATE.with(|s| {
        let st = s.borrow();
        for &(idx, cid) in &st.made {
            if idx == index_oid {
                return snap_cid >= cid;
            }
        }
        false
    })
}

/// Checks whether `index_oid` is due for a maintenance tick at `now_us` given `naptime_us`.
/// Updates the slot timestamp when due and returns true.
pub extern "C" fn sift_rs_f1_maint_tick_due(index_oid: u32, now_us: i64, naptime_us: i64) -> bool {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let mut oldest = 0usize;
        let mut found = None;
        for i in 0..LOOKS {
            if st.looks[i].0 == index_oid {
                found = Some(i);
                break;
            }
            if st.looks[i].1 < st.looks[oldest].1 {
                oldest = i;
            }
        }
        let slot = match found {
            Some(i) => i,
            None => {
                st.looks[oldest] = (index_oid, 0);
                oldest
            }
        };
        if now_us - st.looks[slot].1 < naptime_us {
            return false;
        }
        st.looks[slot].1 = now_us;
        true
    })
}

/// Callback type matching `SiftColLeafKeys` (`src/col/f1/scan/scan.h`).
pub type SiftColLeafKeysFn =
    unsafe extern "C" fn(c_int, *const c_void, *mut i64, *mut i64, *mut bool) -> bool;

/// Builds a `SiftKeyRange` over the leading key-cut leaves using `leaf_keys`
/// (core logic of `sift_col_key_range_by`).
///
/// # Safety
/// `cut` must hold `ncut` entries when `ncut > 0`; `leaf_keys` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f1_key_range_build(
    cut: *const c_int,
    ncut: c_int,
    leaf_keys: Option<SiftColLeafKeysFn>,
    arg: *const c_void,
    out: *mut SiftKeyRangeC,
) -> bool {
    let Some(cb) = leaf_keys else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    let ncut_u = ncut.max(0) as usize;
    // SAFETY: caller guarantees `cut` holds `ncut` entries.
    let cuts = unsafe { opt_slice(cut, ncut_u) };
    let lim = ncut_u.min(SIFT_BOUND_COMPS);
    let mut eq = SiftBound::empty();
    let mut bounded = false;
    let shared = ncut_u > SIFT_BOUND_COMPS;

    for &leaf in &cuts[..lim] {
        let mut lo = i64::MIN;
        let mut hi = i64::MAX;
        let mut is_null = false;
        // SAFETY: callback contract from `sift_col_key_range_by`.
        let ok = unsafe { cb(leaf, arg, &mut lo, &mut hi, &mut is_null) };
        if !ok || (!is_null && lo > hi) {
            break;
        }
        bounded = true;
        if is_null {
            let _ = eq.push_null();
        } else if lo == hi {
            let _ = eq.push_i64(lo);
        } else {
            let mut from = eq;
            let mut upto = eq;
            if lo != i64::MIN {
                let _ = from.push_i64(lo);
            }
            if hi != i64::MAX {
                let _ = upto.push_i64(hi);
            }
            let hi_bound = upto.prefix_next().unwrap_or_else(SiftBound::empty);
            // SAFETY: `out` is writable.
            unsafe {
                *out = SiftKeyRangeC {
                    keys: SiftRangeC {
                        lo: from.into(),
                        hi: hi_bound.into(),
                    },
                    shared,
                };
            }
            return true;
        }
    }
    let hi_bound = eq.prefix_next().unwrap_or_else(SiftBound::empty);
    // SAFETY: `out` is writable.
    unsafe {
        *out = SiftKeyRangeC {
            keys: SiftRangeC {
                lo: eq.into(),
                hi: hi_bound.into(),
            },
            shared,
        };
    }
    bounded
}
