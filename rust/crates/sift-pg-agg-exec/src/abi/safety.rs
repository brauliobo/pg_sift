use core::ffi::{c_int, c_void};
use std::cell::RefCell;
const EXEC_FLAG_REWIND: c_int = 0x0004;
const EXEC_FLAG_BACKWARD: c_int = 0x0008;
const EXEC_FLAG_MARK: c_int = 0x0010;
const SAFE_AGG_FNS: [u32; 78] = [
    2803, 2147, 2517, 2518, 2519, 3100, 3101, 3102, 3103, 3104, 2109, 2108, 2107, 2102, 2101, 2100,
    2156, 2155, 2154, 2714, 2713, 2712, 2726, 2725, 2724, 2150, 2149, 2148, 2643, 2642, 2641, 2720,
    2719, 2718, 2335, 3538, 3545, 3984, 2133, 2132, 2131, 2134, 2135, 2136, 2146, 2138, 2139, 2140,
    2142, 2143, 2144, 2141, 2145, 2245, 2798, 3565, 4190, 5100, 2117, 2116, 2115, 2118, 2119, 2120,
    2130, 2122, 2123, 2124, 2126, 2127, 2128, 2125, 2129, 2244, 2797, 3564, 4189, 5099,
];
const SAFE_WINFNS: [u32; 8] = [3106, 3107, 3108, 3109, 3110, 3111, 3112, 3113];
const WIDEN_F8_FNS: [u32; 4] = [235, 316, 482, 311];
#[unsafe(no_mangle)]
pub extern "C" fn agg_eflags_rescannable(eflags: c_int) -> bool {
    (eflags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0
}
pub extern "C" fn agg_fn_raises(fid: u32) -> bool {
    !SAFE_AGG_FNS.contains(&fid)
}
pub extern "C" fn sift_rs_agg_winfunc_always_safe(fid: u32) -> bool {
    SAFE_WINFNS.contains(&fid)
}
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
                unsafe { *out = s.has_rls };
                return true;
            }
        }
        false
    })
}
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
