pub use crate::core::order_bound::SiftBoundC;
use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_BOUND_COMPS;
use sift_f1_store::wire::SiftBound;
pub use sift_pg_col::host::types::{SiftKeyRangeC, SiftRangeC};
use std::sync::Mutex;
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
pub extern "C" fn sift_rs_f1_wbuf_xst_store(xid: u32, status: u8) {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.xst_last = xid;
        st.xst_last_st = status;
    });
}
pub extern "C" fn wbuf_xst_forget() {
    STATE.with(|s| {
        s.borrow_mut().xst_last = 0;
    });
}
static MADE_RING_FN: Mutex<Option<extern "C" fn() -> u32>> = Mutex::new(None);
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_set_made_ring_fn(f: extern "C" fn() -> u32) {
    *MADE_RING_FN.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}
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
pub extern "C" fn sift_rs_f1_maint_tick_due(index_oid: u32, now_us: i64, naptime_us: i64) -> bool {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let (mut oldest, mut found) = (0usize, None);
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
pub type SiftColLeafKeysFn =
    unsafe extern "C" fn(c_int, *const c_void, *mut i64, *mut i64, *mut bool) -> bool;
pub unsafe extern "C" fn sift_rs_f1_key_range_build(
    cut: *const c_int,
    ncut: c_int,
    leaf_keys: Option<SiftColLeafKeysFn>,
    arg: *const c_void,
    out: *mut SiftKeyRangeC,
) -> bool {
    unsafe {
        let Some(cb) = leaf_keys else {
            return false;
        };
        if out.is_null() {
            return false;
        }
        let ncut_u = ncut.max(0) as usize;
        let cuts = opt_slice(cut, ncut_u);
        let lim = ncut_u.min(SIFT_BOUND_COMPS);
        let mut eq = SiftBound::empty();
        let mut bounded = false;
        let shared = ncut_u > SIFT_BOUND_COMPS;
        for &leaf in &cuts[..lim] {
            let mut lo = i64::MIN;
            let mut hi = i64::MAX;
            let mut is_null = false;
            let ok = cb(leaf, arg, &mut lo, &mut hi, &mut is_null);
            if !ok || (!is_null && lo > hi) {
                break;
            }
            bounded = true;
            if is_null {
                let _ = eq.push_null();
            } else if lo == hi {
                let _ = eq.push_i64(lo);
            } else {
                let (mut from, mut upto) = (eq, eq);
                if lo != i64::MIN {
                    let _ = from.push_i64(lo);
                }
                if hi != i64::MAX {
                    let _ = upto.push_i64(hi);
                }
                let hi_bound = upto.prefix_next().unwrap_or_else(SiftBound::empty);
                *out = SiftKeyRangeC {
                    keys: SiftRangeC {
                        lo: from.into(),
                        hi: hi_bound.into(),
                    },
                    shared,
                };
                return true;
            }
        }
        let hi_bound = eq.prefix_next().unwrap_or_else(SiftBound::empty);
        *out = SiftKeyRangeC {
            keys: SiftRangeC {
                lo: eq.into(),
                hi: hi_bound.into(),
            },
            shared,
        };
        bounded
    }
}
