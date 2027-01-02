use crate::crt::entry::{tz_is_utc, tz_local_offset, tz_next_dst};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_int, c_void};
use sift_abi::HostMemCtx;
use sift_col_am::zoneoff::{
    SECS_PER_DAY, UNIX_TO_PG_SECS, USECS_PER_DAY, USECS_PER_SEC, cover_window, floor_secs, zone_local_offset_in,
    zone_piece,
};
use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::sys::root_zoneoff::ZoneOff;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_core::sys::root::HostArray;
/// The verdict of `pg_next_dst_boundary`, the offset before the next change, and the time of that change.
fn next_change(z: &ZoneOff, unix_secs: i64) -> (c_int, i64, i64) {
    let (mut before, mut boundary) = (0i64, 0i64);
    let r = unsafe { tz_next_dst(z.tz.cast(), unix_secs, &mut before, &mut boundary) };
    (r, before, boundary)
}
fn offset_at_secs(z: &ZoneOff, unix_secs: i64) -> i64 {
    next_change(z, unix_secs).1
}
fn changes_after(z: &ZoneOff, unix_secs: i64) -> bool {
    let first = offset_at_secs(z, unix_secs);
    (1..=4i64).any(|quarter| offset_at_secs(z, unix_secs + quarter * 91 * SECS_PER_DAY) != first)
}
/// The start of every piece and the offset in it.
fn pieces(z: &ZoneOff) -> (&[i64], &[i64]) {
    let n = z.n.max(0) as usize;
    unsafe { (opt_slice(z.from, n), opt_slice(z.off, n)) }
}
fn store_pieces(z: &mut ZoneOff, pieces: &[(i64, i64)]) -> Result<(), SiftError> {
    unsafe {
        let n = pieces.len();
        z.n = 0;
        if n > z.cap as usize {
            let cap = n.next_power_of_two().max(16);
            HostArray::borrow(z.cxt, &mut z.from, 0).grow(cap)?;
            HostArray::borrow(z.cxt, &mut z.off, 0).grow(cap)?;

            z.cap = cap as c_int;
        }
        let (from, off) = { (opt_slice_mut(z.from, n), opt_slice_mut(z.off, n)) };
        for ((from, off), &piece) in from.iter_mut().zip(off).zip(pieces) {
            (*from, *off) = piece;
        }
        z.n = n as c_int;
        Ok(())
    }
}
fn cover(z: &mut ZoneOff, lo: i64, hi: i64) -> Result<(), SiftError> {
    if z.n > 0 && lo >= z.lo && hi <= z.hi {
        return Ok(());
    }
    let (lo, hi) = (z.lo.min(lo), z.hi.max(hi));
    let (mut t, end) = cover_window(lo, hi);
    let (mut pieces, mut reach) = (Vec::new(), i64::MAX);
    loop {
        let at = floor_secs(t) + UNIX_TO_PG_SECS;
        let (r, before, boundary) = next_change(z, at);
        if r < 0 {
            break;
        }
        pieces.push((t, before * USECS_PER_SEC));
        if r == 0 && changes_after(z, at) {
            reach = t;
        }
        let next_t = (boundary - UNIX_TO_PG_SECS).saturating_mul(USECS_PER_SEC);
        if r == 0 || next_t > end {
            break;
        }
        t = next_t;
    }
    store_pieces(z, &pieces)?;
    (z.lo, z.hi, z.reach) = (lo, hi, reach);
    Ok(())
}
pub unsafe extern "C" fn zone_open(cxt: *mut HostMemCtx, tz: *const c_void) -> *mut ZoneOff {
    unsafe {
        pg_global::result_out(core::ptr::null_mut(), |out| {
            let z = alloc_typed_in::<ZoneOff>(cxt, 1, true)?;
            (*z).tz = tz;
            (*z).cxt = cxt;
            ((*z).lo, (*z).hi, (*z).reach) = (i64::MAX, i64::MIN, i64::MAX);
            *out = z;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn zone_is_utc(tz: *const c_void) -> bool {
    unsafe { tz_is_utc(tz.cast()) }
}
pub fn zone_day_window(
    tz: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::pg_tz>,
    cxt: sift_pg_base::pg::McxtRef<'_>,
    t: i64,
) -> Result<(i64, i64, i64, i32), SiftError> {
    let mut z = ZoneOff {
        tz: tz.as_ptr().cast(),
        cxt: cxt.as_ptr(),
        lo: i64::MAX,
        hi: i64::MIN,
        reach: i64::MAX,
        n: 0,
        cap: 0,
        from: core::ptr::null_mut(),
        off: core::ptr::null_mut(),
    };
    let span = 2 * USECS_PER_DAY;
    cover(&mut z, t - span, t + span)?;
    let (from, off) = pieces(&z);
    let i0 = if z.n > 1 { from[1] } else { 0 };
    let i1 = off[0];
    let i2 = if z.n > 1 { off[1] } else { off[0] };
    let s0 = if t >= z.reach || z.n > 2 { -1 } else { z.n };
    Ok((i0, i1, i2, s0))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_cover(z: *mut ZoneOff, lo: i64, hi: i64) {
    unsafe { pg_global::result(|| z.as_mut().map_or(Ok(()), |z| cover(z, lo, hi))) };
}
fn offset_at(z: &ZoneOff, t: i64) -> i64 {
    if t >= z.reach {
        return offset_at_secs(z, floor_secs(t) + UNIX_TO_PG_SECS) * USECS_PER_SEC;
    }
    let (from, off) = pieces(z);
    off.get(zone_piece(from, t)).copied().unwrap_or(0)
}
pub unsafe extern "C" fn zone_offset_at(z: *const ZoneOff, t: i64) -> i64 {
    unsafe { z.as_ref() }.map_or(0, |z| offset_at(z, t))
}
fn local_offset(z: &ZoneOff, local: i64) -> i64 {
    if local.saturating_add(2 * USECS_PER_DAY) >= z.reach {
        return unsafe { tz_local_offset(z.tz.cast(), local) };
    }
    let (from, off) = pieces(z);
    zone_local_offset_in(from, off, local)
}
pub unsafe fn zone_local_offset(z: *const ZoneOff, local: i64) -> i64 {
    unsafe { z.as_ref() }.map_or(0, |z| local_offset(z, local))
}
