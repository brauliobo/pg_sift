//! C-ABI exports for `dv_core`.

pub(crate) mod tail;
pub use self::tail::{
    sift_r3_dv_extents, sift_r3_dv_extents_push, sift_r3_dv_gran_bits, sift_r3_dv_image_merge,
    sift_r3_dv_image_read, sift_r3_dv_read_masks, sift_r3_dv_read_stream, sift_r3_dv_release,
    sift_r3_dv_settle_part, sift_r3_dv_walk_begin, sift_r3_dv_walk_next,
};

use super::dv_core::*;
use super::*;
use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc, CPartDesc};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta::dvd_read_granule_impl;
use crate::r3_f2_gp_ffi::delvec_ffi::write::{
    dvb_finish_impl, dvb_gran_impl, dvb_raw_impl, serialize_dv, sift_dvb_new,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_alloc, scope_free, status_from_eb};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_granule(dv: *const CDv, granule: u32) -> *const CDvGran {
    // SAFETY: `dv` points to a valid `SiftDv`.
    let dv = unsafe { &*dv };
    let mut lo: c_int = 0;
    let mut hi: c_int = dv.ndirty - 1;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { dv.gran.add(mid as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let gid = unsafe { (*g).granule_id };
        if gid == granule {
            return g;
        }
        if gid < granule {
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    ptr::null()
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_granule_equal(
    left: *const CDv,
    lg: u32,
    right: *const CDv,
    rg: u32,
) -> bool {
    let a = if !left.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_dv_granule(left, lg) }
    } else {
        ptr::null()
    };
    let b = if !right.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_dv_granule(right, rg) }
    } else {
        ptr::null()
    };
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: `a` and `b` are non-null `CDvGran` pointers.
    let (ar, br) = unsafe { (&*a, &*b) };
    if ar.ndead != br.ndead {
        return false;
    }
    let n = ar.ndead as usize;
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    unsafe { slice::from_raw_parts(ar.rows, n) == slice::from_raw_parts(br.rows, n) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_ndead(dv: *const CDv) -> u64 {
    // SAFETY: `dv` points to a valid `SiftDv`.
    let dv = unsafe { &*dv };
    let mut n = 0u64;
    for i in 0..dv.ndirty as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        n += unsafe { (*dv.gran.add(i)).ndead as u64 };
    }
    n
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_find(
    g: *const CDvGran,
    row: u16,
    dead: *mut bool,
) -> *const CDvXmaxEntry {
    // SAFETY: `g` and `dead` are valid pointers.
    let g = unsafe { &*g };
    let mut lo: c_int = 0;
    let mut hi: c_int = g.ndead - 1;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { *g.rows.add(mid as usize) };
        if r == row {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *dead = true };
            return if g.xmax.is_null() {
                ptr::null()
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { g.xmax.add(mid as usize) }
            };
        }
        if r < row {
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *dead = false };
    ptr::null()
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_settle_due(d: *const CPartDesc, horizon: u64) -> bool {
    // SAFETY: `d` points to a valid `SiftPartDesc`.
    let dv_blk = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let flags = unsafe { *desc_u16_mut(d.cast_mut(), DESC_FLAGS_OFF) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dv_max_xid = unsafe { *desc_u64_mut(d.cast_mut(), DESC_DV_MAX_XID_OFF) };
    dv_blk != INVALID_BLOCK_NUMBER
        && (flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0
        && (!fxid_is_valid(dv_max_xid) || fxid_precedes(dv_max_xid, horizon))
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_image_header(image: *const CDvImage) -> *const CDvHeaderData {
    // SAFETY: `image` points to a valid `CDvImage`.
    unsafe { (*image).bytes.cast::<CDvHeaderData>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_image_dead(img: *const CDvImage, granule: u32, row: u16) -> bool {
    // SAFETY: `img` points to a valid `CDvImage`.
    let img = unsafe { &*img };
    let mut lo: c_int = 0;
    let mut hi: c_int = img.n as c_int - 1;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*img.g.add(mid as usize) };
        if s.granule_id == granule {
            if !s.ent.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                return raw_dead(unsafe { &*s.ent }, img.bytes, row);
            }
            let mut dead = false;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let _ = unsafe { sift_dv_find(&s.patch, row, &mut dead) };
            return dead;
        }
        if s.granule_id < granule {
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    false
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_gran_free(g: *mut CDvGran) {
    // SAFETY: `g` points to a `CDvGran` whose arrays were palloc'd.
    let g = unsafe { &*g };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(g.rows.cast()) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(g.xmax.cast()) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_walk_end(w: *mut CDvWalk) {
    // SAFETY: `w` was initialized by `sift_dv_walk_begin`.
    let w = unsafe { &*w };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let tail = unsafe { &*w.tail };
    for i in 0..tail.ndirty as usize {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_dv_gran_free(tail.gran.add(i)) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(tail.gran.cast()) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(w.tail.cast()) };
    if !w.bytes.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(w.bytes.cast_mut().cast()) };
    }
}

// ---- Throwing C entrypoints (invoked via R3_DV_CALL) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_row_deleted(
    g: *const CDvGran,
    row: u16,
    xc: *mut CXidCacheBuf,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut dead = false;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let x = unsafe { sift_dv_find(g, row, &mut dead) };
        let res = if !dead {
            false
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        } else if xc.is_null() || unsafe { (*g).xmax.is_null() } {
            true
        } else {
            let mut seen = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let xv = unsafe { *x };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_dv_vis_deleted_cached_try(xc, xv.xmax, xv.cmax, &mut seen, &mut eb)
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            seen
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = res };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_mask64(
    g: *const CDvGran,
    snap: *mut c_void,
    words128: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::write_bytes(words128, 0, SIFT_DV_MASK_WORDS) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !snap.is_null() && unsafe { *snap.cast::<c_int>() } == SNAPSHOT_ANY {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = 0 };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { &*g };
        let mut xc = CXidCacheBuf([0; 536]);
        if !snap.is_null() && !g.xmax.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_xid_cache_init(&mut xc, snap) };
        }
        let mut n = 0u16;
        for i in 0..g.ndead as usize {
            if dv_row_seen(g, i, snap, &mut xc)? {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let r = unsafe { *g.rows.add(i) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *words128.add((r >> 6) as usize) |= 1u64 << (r & 63) };
                n += 1;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_visible_rows(
    g: *const CDvGran,
    snap: *mut c_void,
    out_rows: *mut u16,
    max: u16,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { &*g };
        let mut xc = CXidCacheBuf([0; 536]);
        if !snap.is_null() && !g.xmax.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_xid_cache_init(&mut xc, snap) };
        }
        let mut n = 0u16;
        for i in 0..g.ndead as usize {
            if dv_row_seen(g, i, snap, &mut xc)? {
                if n < max {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out_rows.add(n as usize) = *g.rows.add(i) };
                }
                n += 1;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_conflict_out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_conflict_out(
    p_0: *const CDvGran,
    p_1: *mut c_void,
    p_2: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_1, |eb| sift_r3_dv_conflict_out(p_0, p_1, p_2, eb))
    };
}

pub unsafe extern "C" fn sift_r3_dv_conflict_out(
    g: *const CDvGran,
    rel: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let g = unsafe { &*g };
        if g.xmax.is_null() {
            return Ok(());
        }
        let mut xc = CXidCacheBuf([0; 536]);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_dv_xid_cache_init(&mut xc, snap) };
        let mut last = 0u32;
        for i in 0..g.ndead as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let xmax = unsafe { (*g.xmax.add(i)).xmax };
            if xmax == last
                || !xid_is_normal(xmax)
                || dv_row_seen(g, i, snap, &mut xc)?
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                || unsafe { sift_r3_dv_xid_is_current(xmax) }
            {
                continue;
            }
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st = unsafe { sift_r3_dv_conflict_out_try(rel, xmax, snap, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            last = xmax;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_settle(
    dv: *const CDv,
    horizon: u64,
    stripped: *mut u64,
    out_dv: *mut *mut CDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dv = unsafe { &*dv };
        let out = scope_alloc(core::mem::size_of::<CDv>(), true)?.cast::<CDv>();
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_dv_horizon_init_try(&mut hc, horizon, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let mut strip = 0u64;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *out = *dv;
            (*out).ndirty = 0;
            (*out).gran = scope_alloc(
                (dv.ndirty.max(1) as usize) * core::mem::size_of::<CDvGran>(),
                true,
            )?
            .cast();
        }
        for i in 0..dv.ndirty as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g = unsafe { &*dv.gran.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let o = unsafe { &mut *(*out).gran.add((*out).ndirty as usize) };
            *o = *g;
            o.ndead = 0;
            o.rows = scope_alloc((g.ndead as usize) * 2, false)?.cast();
            o.xmax = scope_alloc(
                (g.ndead as usize) * core::mem::size_of::<CDvXmaxEntry>(),
                false,
            )?
            .cast();
            for r in 0..g.ndead as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let mut x = unsafe { *g.xmax.add(r) };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if xid_is_valid(x.xmax) && unsafe { sift_r3_dv_horizon_older(&hc, x.xmax) } {
                    let mut hst = 0;
                    let mut eb2 = SiftErrBuf::zeroed();
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let st2 = unsafe {
                        sift_r3_dv_horizon_status_try(&mut hc, x.xmax, &mut hst, &mut eb2)
                    };
                    if st2 != SiftStatus::Ok {
                        return Err(err_from_buf(st2, &eb2));
                    }
                    if hst == SIFT_H_COMMITTED_OLD {
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        let f = unsafe { sift_r3_dv_xid_fxid_at(hc.next_fxid(), x.xmax) };
                        if !fxid_is_valid(strip) || fxid_follows(f, strip) {
                            strip = f;
                        }
                        x = CDvXmaxEntry { xmax: 0, cmax: 0 };
                    } else if hst == SIFT_H_ABORTED {
                        continue;
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *o.rows.add(o.ndead as usize) = *g.rows.add(r);
                    *o.xmax.add(o.ndead as usize) = x;
                }
                o.ndead += 1;
            }
            if o.ndead > 0 {
                let (_, hi) = xmax_bounds(o, hc.next_fxid());
                o.xid_max = hi;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { (*out).ndirty += 1 };
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *stripped = strip;
            *out_dv = out;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dv_write(
    rel: *mut c_void,
    dv: *const CDv,
    part_id: u32,
    desc: *mut CPartDesc,
    out_ext: *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut hz = unsafe { core::mem::zeroed::<CDvHorizon>() };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_dv_horizon_open_try(&mut hz, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let (bytes, len32) = serialize_dv(unsafe { &*dv }, ptr::null(), &hz.ops)?;
        let stream = CDvStream {
            bytes,
            len: len32,
            _pad: 0,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            dv_gen: unsafe { (*dv).dv_gen },
        };
        let mut dp = desc;
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st2 = unsafe {
            sift_r3_dv_write_streams_try(
                rel,
                part_id,
                &stream,
                &mut dp,
                1,
                ptr::null_mut(),
                &mut eb2,
            )
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(bytes.cast()) };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb2));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *out_ext = CExtent {
                start: *desc_u32_mut(desc, DESC_DV_BLK_OFF),
                nblocks: *desc_u32_mut(desc, DESC_DV_NBLOCKS_OFF),
            };
        }
        Ok(())
    })
}
