use crate::c::CAbiHost;
use crate::plan::common::{c_slice, req_mut};
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::check_interrupts;
pub use sift_pg_agg_exec::shared::plan::group_du64_grouped::SiftRsDu64G;
use sift_planner::distinct_du64g::Du64GCore;
use sift_planner::distinct_u64::{SiftDuStats, du64_pair_hash};
pub extern "C" fn sift_rs_du64g_create(budget_bytes: u64, radix_cap: u64) -> *mut SiftRsDu64G {
    Box::into_raw(Box::new(SiftRsDu64G(Du64GCore::new(
        budget_bytes,
        radix_cap,
    ))))
}
pub unsafe extern "C" fn sift_rs_du64g_drop(d: *mut c_void) {
    if !d.is_null() {
        unsafe { drop(Box::from_raw(d.cast::<SiftRsDu64G>())) };
    }
}
pub unsafe extern "C" fn sift_rs_du64g_set_budget(d: *mut SiftRsDu64G, budget_bytes: u64) {
    if let Some(set) = unsafe { d.as_mut() } {
        set.0.set_budget(budget_bytes);
    }
}
pub unsafe extern "C" fn sift_rs_du64g_bytes(d: *const SiftRsDu64G) -> u64 {
    unsafe { d.as_ref() }.map_or(0, |s| s.0.bytes())
}
pub unsafe extern "C" fn sift_rs_du64g_add(
    d: *mut SiftRsDu64G,
    gid: u32,
    value: u64,
    stats: *mut SiftDuStats,
) -> bool {
    let (Some(set), st) = (unsafe { d.as_mut() }, unsafe { stats.as_mut() }) else {
        return false;
    };
    set.0.put_one(gid, value, du64_pair_hash(value, gid), st)
}
pub unsafe fn sift_rs_du64g_add_batch(
    d: *mut SiftRsDu64G,
    gids: *const u32,
    vals: *const u64,
    n: u32,
    stats: *mut SiftDuStats,
    done_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let (set, done_slot, gs, vs, mut st) = unsafe {
        (
            req_mut(d, "sift_rs_du64g_add_batch")?,
            req_mut(done_out, "sift_rs_du64g_add_batch: done_out")?,
            c_slice(gids, n as usize),
            c_slice(vals, n as usize),
            stats.as_mut(),
        )
    };
    if gs.is_empty() || vs.is_empty() {
        *done_slot = 0;
        return Ok(());
    }
    let host = CAbiHost;
    for (i, (&g, &v)) in gs.iter().zip(vs.iter()).enumerate() {
        if (i & 255) == 0 {
            check_interrupts(&host)?;
        }
        if !set.0.put_one(g, v, du64_pair_hash(v, g), st.as_deref_mut()) {
            *done_slot = i as u32;
            return Ok(());
        }
    }
    *done_slot = n;
    Ok(())
}
pub unsafe extern "C" fn sift_rs_du64g_groups_prepare(
    d: *mut SiftRsDu64G,
    final_scratch_limit: u64,
    stats: *mut SiftDuStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let (set, st) =
                unsafe { (req_mut(d, "sift_rs_du64g_groups_prepare")?, stats.as_mut()) };
            let host = CAbiHost;
            set.0
                .prepare_groups(final_scratch_limit, st, || check_interrupts(&host))
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
unsafe fn cursor_next_pair(
    d: *const SiftRsDu64G,
    cursor: *mut u64,
    gid_out: *mut u32,
    second_out: *mut u64,
    next_fn: impl FnOnce(&Du64GCore, &mut u64) -> Option<(u32, u64)>,
) -> bool {
    let (Some(set), Some(cur), Some(gout), Some(sout)) = (unsafe {
        (
            d.as_ref(),
            cursor.as_mut(),
            gid_out.as_mut(),
            second_out.as_mut(),
        )
    }) else {
        return false;
    };
    if let Some((g, v)) = next_fn(&set.0, cur) {
        *gout = g;
        *sout = v;
        true
    } else {
        false
    }
}
pub unsafe extern "C" fn sift_rs_du64g_groups_next(
    d: *const SiftRsDu64G,
    cursor: *mut u64,
    gid_out: *mut u32,
    cnt_out: *mut u64,
) -> bool {
    unsafe { cursor_next_pair(d, cursor, gid_out, cnt_out, Du64GCore::groups_next) }
}
pub unsafe extern "C" fn sift_rs_du64g_pairs_prepare(
    d: *mut SiftRsDu64G,
    final_scratch_limit: u64,
    stats: *mut SiftDuStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let (set, st) = unsafe { (req_mut(d, "sift_rs_du64g_pairs_prepare")?, stats.as_mut()) };
            let host = CAbiHost;
            set.0
                .prepare_pairs(final_scratch_limit, st, || check_interrupts(&host))
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
pub unsafe extern "C" fn sift_rs_du64g_pairs_next(
    d: *const SiftRsDu64G,
    cursor: *mut u64,
    gid_out: *mut u32,
    val_out: *mut u64,
) -> bool {
    unsafe { cursor_next_pair(d, cursor, gid_out, val_out, Du64GCore::pairs_next) }
}
