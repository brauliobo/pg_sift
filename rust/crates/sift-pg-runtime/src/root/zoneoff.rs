use crate::crt::entry::{tz_is_utc, tz_local_offset, tz_next_dst};
use crate::guard::opt_slice;
use crate::root::host_alloc_in;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use sift_abi::HostMemCtx;
use sift_col_am::zoneoff::{
    SECS_PER_DAY, UNIX_TO_PG_SECS, USECS_PER_DAY, USECS_PER_SEC, cover_window, floor_secs,
    zone_local_offset_in, zone_piece,
};
pub use sift_pg_agg_exec::shared::sys::root_zoneoff::ZoneOff;
fn zone_push(z: &mut ZoneOff, from: i64, off: i64) {
    unsafe {
        if z.n == z.cap {
            let new_cap = if z.cap > 0 { z.cap * 2 } else { 16 };
            let len = z.n.max(0) as usize;
            let grew = crate::root::filter::grow_c_array(z.cxt, &mut z.from, len, new_cap as usize)
                && crate::root::filter::grow_c_array(z.cxt, &mut z.off, len, new_cap as usize);
            if !grew {
                return;
            }
            z.cap = new_cap;
        }
        let idx = z.n as usize;
        *z.from.add(idx) = from;
        *z.off.add(idx) = off;
        z.n += 1;
    }
}
unsafe fn offset_at_secs(tz: *const c_void, unix_secs: i64) -> i64 {
    let (mut before, mut boundary) = (0i64, 0i64);
    let _r = unsafe { tz_next_dst(tz, unix_secs, &mut before, &mut boundary) };
    before
}
unsafe fn changes_after(tz: *const c_void, unix_secs: i64) -> bool {
    unsafe {
        let first = offset_at_secs(tz, unix_secs);
        for quarter in 1..=4i64 {
            if offset_at_secs(tz, unix_secs + quarter * 91 * SECS_PER_DAY) != first {
                return true;
            }
        }
        false
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_open(cxt: *mut HostMemCtx, tz: *const c_void) -> *mut ZoneOff {
    unsafe {
        let z_ptr = (host_alloc_in(cxt, size_of::<ZoneOff>(), align_of::<ZoneOff>(), true))
            .cast::<ZoneOff>();
        if let Some(z) = z_ptr.as_mut() {
            z.tz = tz;
            z.cxt = cxt;
            z.lo = i64::MAX;
            z.hi = i64::MIN;
            z.reach = i64::MAX;
        }
        z_ptr
    }
}
pub unsafe extern "C" fn zone_is_utc(tz: *const c_void) -> bool {
    unsafe { tz_is_utc(tz) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_cover(z: *mut ZoneOff, lo: i64, hi: i64) {
    unsafe {
        let Some(z) = z.as_mut() else {
            return;
        };
        if z.n > 0 && lo >= z.lo && hi <= z.hi {
            return;
        }
        z.lo = z.lo.min(lo);
        z.hi = z.hi.max(hi);
        let (mut t, end) = cover_window(z.lo, z.hi);
        z.n = 0;
        z.reach = i64::MAX;
        loop {
            let at = floor_secs(t) + UNIX_TO_PG_SECS;
            let (mut before, mut boundary) = (0i64, 0i64);
            let r = tz_next_dst(z.tz, at, &mut before, &mut boundary);
            if r < 0 {
                break;
            }
            zone_push(z, t, before * USECS_PER_SEC);
            if r == 0 && changes_after(z.tz, at) {
                z.reach = t;
            }
            let next_t = (boundary - UNIX_TO_PG_SECS).saturating_mul(USECS_PER_SEC);
            if r == 0 || next_t > end {
                break;
            }
            t = next_t;
        }
    }
}
pub unsafe extern "C" fn zone_offset_at(z: *const ZoneOff, t: i64) -> i64 {
    unsafe {
        let Some(z) = z.as_ref() else {
            return 0;
        };
        if t < z.reach {
            let n = z.n.max(0) as usize;
            let (from, off) = (opt_slice(z.from, n), opt_slice(z.off, n));
            off.get(zone_piece(from, t)).copied().unwrap_or(0)
        } else {
            offset_at_secs(z.tz, floor_secs(t) + UNIX_TO_PG_SECS) * USECS_PER_SEC
        }
    }
}
pub unsafe fn zone_local_offset(z: *const ZoneOff, local: i64) -> i64 {
    unsafe {
        let Some(z) = z.as_ref() else {
            return 0;
        };
        if local.saturating_add(2 * USECS_PER_DAY) >= z.reach {
            return tz_local_offset(z.tz, local);
        }
        let n = z.n.max(0) as usize;
        let (from, off) = (opt_slice(z.from, n), opt_slice(z.off, n));
        zone_local_offset_in(from, off, local)
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_root_zoneoff: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    zone_cover as *const ::core::ffi::c_void,
    zone_is_utc as *const ::core::ffi::c_void,
    zone_open as *const ::core::ffi::c_void,
]);
