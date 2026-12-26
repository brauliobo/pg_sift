//! Live C-ABI cutover for `src/col/f2/part/vis.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    CDv, CGranuleDesc, CPartDesc, CPendDelRec, CRowVer, CVisStats, INVALID_BLOCK_NUMBER,
    SEC_TID_INDEX, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT, SIFT_PART_FLAG_ALL_VISIBLE,
    SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_UNFROZEN, pg_free, sift_f2d_dv_cursor_find,
    sift_f2d_dv_cursor_init, sift_f2d_dv_granule, sift_f2d_dv_read_try, sift_f2d_mcxt_create,
    sift_f2d_mcxt_delete, sift_f2d_mcxt_switch, sift_f2d_part_granule_dir_try,
    sift_f2d_part_open_desc_try, sift_f2d_part_read_sec_try, sift_f2d_part_read_tids_try,
    sift_f2d_part_read_vers_try, sift_f2d_pdel_idx_build, sift_f2d_pdel_idx_has,
    sift_f2d_pdel_idx_may_hit, sift_f2d_read_next_fxid, sift_f2d_snap_info,
    sift_f2d_xid_cache_init, sift_f2d_xid_cache_snap_type, sift_f2d_xid_fxid_at,
    sift_f2d_xid_horizon_status, sift_f2d_xid_horizon_value, sift_f2d_xid_snapshot_sees,
    sift_f2d_xid_visible_cached,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf};
use crate::ffi_guard;

#[allow(unused_imports)]
use crate::abi::consts::SNAPSHOT_MVCC;
use crate::f2::storage::abi::consts::SNAPSHOT_ANY;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_VIS_GRANULE_SETTLED;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_VIS_PER_ROW;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_VIS_PART_SETTLED_DV;
use crate::f2::storage::abi::consts::SIFT_VIS_PART_CLEAN;

use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_NEW;
use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_OLD;

use crate::f2::storage::abi::consts::SIFT_PD_TID_MASK;
use crate::f2::storage::abi::consts::SIFT_PD_TID_SUCC;
const SIFT_DV_FLAG_ALL_SETTLED: u32 = 1u32 << 1;
const TID_INDEX_ENTRY_SIZE: usize = 24;

#[inline]
const fn fxid_is_valid(fxid: u64) -> bool {
    fxid != 0
}

#[inline]
const fn xid_is_normal(xid: u32) -> bool {
    xid >= 3
}

#[inline]
const fn older(a: u64, snap_xmin: u64) -> bool {
    !fxid_is_valid(a) || a < snap_xmin
}

#[inline]
fn granule_inserts_settled(d: &CPartDesc, g: &CGranuleDesc, snap_xmin: u64) -> bool {
    fxid_is_valid(snap_xmin)
        && ((g.flags & SIFT_GDESC_ALL_FROZEN) != 0
            || ((d.flags & (SIFT_PART_FLAG_ALL_VISIBLE as u16)) != 0
                && older(g.max_xid, snap_xmin)))
}

#[inline]
fn granule_dv_settled(d: &CPartDesc, dv_xid_max: u64, snap_xmin: u64) -> bool {
    !fxid_is_valid(dv_xid_max)
        || ((d.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0 && older(dv_xid_max, snap_xmin))
}

/// # Safety
/// `snap` is null or a valid PostgreSQL `Snapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_snap_xmin(snap: *const c_void) -> u64 {
    if snap.is_null() {
        return 0;
    }
    let mut snap_type: c_int = -1;
    let mut xmin: u32 = 0;
    // SAFETY: reads `snap->snapshot_type` and `snap->xmin`.
    unsafe { sift_f2d_snap_info(snap, &mut snap_type, &mut xmin) };
    if snap_type != SNAPSHOT_MVCC {
        return 0;
    }
    // SAFETY: calls `ReadNextFullTransactionId` and `sift_xid_fxid_at`.
    let next = unsafe { sift_f2d_read_next_fxid() };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe { sift_f2d_xid_fxid_at(next, xmin) }
}

/// # Safety
/// `d` points to a readable `SiftPartDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_part_inserts_settled(
    d: *const CPartDesc,
    snap_xmin: u64,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: `d` is readable.
    let dr = unsafe { &*d };
    fxid_is_valid(snap_xmin)
        && (dr.flags & (SIFT_PART_FLAG_ALL_VISIBLE as u16)) != 0
        && older(dr.max_xid, snap_xmin)
}

/// # Safety
/// `d` points to a readable `SiftPartDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_part_class(
    d: *const CPartDesc,
    has_pend_del: bool,
    snap_xmin: u64,
) -> c_int {
    // SAFETY: `d` is readable.
    if has_pend_del || !unsafe { sift_vis_part_inserts_settled(d, snap_xmin) } {
        return SIFT_VIS_PER_ROW;
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let dr = unsafe { &*d };
    if dr.dv_blk == INVALID_BLOCK_NUMBER {
        return SIFT_VIS_PART_CLEAN;
    }
    if (dr.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0 && older(dr.dv_max_xid, snap_xmin) {
        SIFT_VIS_PART_SETTLED_DV
    } else {
        SIFT_VIS_PER_ROW
    }
}

/// # Safety
/// `d` and `g` are valid readable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_granule_inserts_settled(
    d: *const CPartDesc,
    g: *const CGranuleDesc,
    snap_xmin: u64,
) -> bool {
    if d.is_null() || g.is_null() {
        return false;
    }
    // SAFETY: pointers are valid.
    granule_inserts_settled(unsafe { &*d }, unsafe { &*g }, snap_xmin)
}

/// # Safety
/// `d` and `g` are valid readable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_granule_class(
    d: *const CPartDesc,
    g: *const CGranuleDesc,
    dv_xid_max: u64,
    pend_hit: bool,
    snap_xmin: u64,
) -> c_int {
    if d.is_null() || g.is_null() || pend_hit {
        return SIFT_VIS_PER_ROW;
    }
    // SAFETY: pointers are valid.
    let (dr, gr) = unsafe { (&*d, &*g) };
    if !granule_inserts_settled(dr, gr, snap_xmin) || !granule_dv_settled(dr, dv_xid_max, snap_xmin)
    {
        SIFT_VIS_PER_ROW
    } else {
        SIFT_VIS_GRANULE_SETTLED
    }
}

/// # Safety
/// `snap` is a valid PostgreSQL `Snapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_inserted(xmin: u32, cmin: u32, snap: *const c_void) -> bool {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    !xid_is_normal(xmin) || unsafe { sift_f2d_xid_snapshot_sees(snap, xmin, cmin, true) }
}

/// # Safety
/// `snap` is a valid PostgreSQL `Snapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_deleted(xmax: u32, cmax: u32, snap: *const c_void) -> bool {
    let mut snap_type: c_int = -1;
    let mut xmin: u32 = 0;
    // SAFETY: reads `snap->snapshot_type`.
    unsafe { sift_f2d_snap_info(snap, &mut snap_type, &mut xmin) };
    if snap_type == SNAPSHOT_ANY {
        return false;
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    !xid_is_normal(xmax) || unsafe { sift_f2d_xid_snapshot_sees(snap, xmax, cmax, false) }
}

/// # Safety
/// `c` is a valid `SiftXidCache*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_inserted_cached(c: *mut c_void, xmin: u32, cmin: u32) -> bool {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    !xid_is_normal(xmin) || unsafe { sift_f2d_xid_visible_cached(c, xmin, cmin, true) }
}

/// # Safety
/// `c` is a valid `SiftXidCache*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_deleted_cached(c: *mut c_void, xmax: u32, cmax: u32) -> bool {
    // SAFETY: reads `c->snap->snapshot_type`.
    if unsafe { sift_f2d_xid_cache_snap_type(c) } == SNAPSHOT_ANY {
        return false;
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    !xid_is_normal(xmax) || unsafe { sift_f2d_xid_visible_cached(c, xmax, cmax, false) }
}

/// # Safety
/// `d` points to a readable `SiftPartDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_seal_due(d: *const CPartDesc, horizon: u64) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: `d` is readable.
    let dr = unsafe { &*d };
    (dr.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) != 0
        && (dr.flags & (SIFT_PART_FLAG_ALL_VISIBLE as u16)) == 0
        && older(dr.max_xid, horizon)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_inserts_visible`.
pub unsafe extern "C" fn sift_rs_part_inserts_visible(
    rel: *mut c_void,
    part: *const c_void,
    snap: *const c_void,
    out_vis: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut dir_ptr: *mut CGranuleDesc = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded granule dir read.
            unsafe { sift_f2d_part_granule_dir_try(rel, part, &mut dir_ptr, eb) }
        })?;
        // SAFETY: `part` points to a valid `SiftPart`.
        let ng = unsafe { (*part.cast::<CSiftPart>()).hdr.ngranules };
        let mut xc = [0u64; 67]; // 536 bytes == sizeof(SiftXidCache)
        // SAFETY: initializes `SiftXidCache`.
        unsafe { sift_f2d_xid_cache_init(xc.as_mut_ptr().cast::<c_void>(), snap) };
        for g in 0..ng {
            // SAFETY: `g < ng`.
            let gd = unsafe { &*dir_ptr.add(g as usize) };
            if (gd.flags & SIFT_GDESC_ALL_FROZEN) != 0 {
                continue;
            }
            if (gd.flags & SIFT_GDESC_SINGLE_XACT) != 0 {
                let xmin = gd.min_xid as u32;
                // SAFETY: checks cached visibility.
                if !unsafe {
                    sift_vis_inserted_cached(xc.as_mut_ptr().cast::<c_void>(), xmin, gd.single_cmin)
                } {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { *out_vis = false };
                    return Ok(());
                }
                continue;
            }
            let mut vers: *mut CRowVer = ptr::null_mut();
            let mut veb = SiftErrBuf::zeroed();
            // SAFETY: SIFT_HOST_TRY-guarded version read.
            let vst =
                unsafe { sift_f2d_part_read_vers_try(rel, part, dir_ptr, g, &mut vers, &mut veb) };
            if vst != SiftStatus::Ok {
                return Err(err_from_buf(vst, &veb));
            }
            let mut vis = true;
            for r in 0..usize::from(gd.nrows) {
                // SAFETY: `r < gd.nrows`.
                let rv = unsafe { *vers.add(r) };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                if !unsafe {
                    sift_vis_inserted_cached(xc.as_mut_ptr().cast::<c_void>(), rv.xmin, rv.cmin)
                } {
                    vis = false;
                    break;
                }
            }
            // SAFETY: `vers` was palloc'd.
            unsafe { pg_free(vers.cast::<c_void>()) };
            if !vis {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { *out_vis = false };
                return Ok(());
            }
        }
        // SAFETY: `out_vis` is writable.
        unsafe { *out_vis = true };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_try_seal`.
pub unsafe extern "C" fn sift_rs_part_try_seal(
    rel: *mut c_void,
    part_id: u32,
    d: *mut CPartDesc,
    hc: *mut c_void,
    out_sealed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_sealed` is writable.
        unsafe { *out_sealed = false };
        // SAFETY: reads `hc->horizon.value`.
        let horizon = unsafe { sift_f2d_xid_horizon_value(hc) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if !unsafe { sift_part_seal_due(d, horizon) } {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates scratch MemoryContext.
        let cx =
            unsafe { sift_f2d_mcxt_create(ptr::null_mut(), c"sift part seal".as_ptr(), &mut eb) };
        if cx.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        // SAFETY: switches into scratch context and guarantees restoration before returning.
        let old = unsafe { sift_f2d_mcxt_switch(cx) };
        let res = (|| -> Result<bool, sift_host::SiftError> {
            // SAFETY: opens part and granule directory inside scratch context.
            let (part_ptr, dir_ptr, ng) = unsafe { open_part_and_gdir(rel, d, part_id)? };
            for g in 0..ng {
                let mut vers: *mut CRowVer = ptr::null_mut();
                let mut veb = SiftErrBuf::zeroed();
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let vst = unsafe {
                    sift_f2d_part_read_vers_try(rel, part_ptr, dir_ptr, g, &mut vers, &mut veb)
                };
                if vst != SiftStatus::Ok {
                    return Err(err_from_buf(vst, &veb));
                }
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let nrows = usize::from(unsafe { (*dir_ptr.add(g as usize)).nrows });
                if !vers.is_null() {
                    let mut all_ok = true;
                    for r in 0..nrows {
                        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                        let xmin = unsafe { (*vers.add(r)).xmin };
                        if !xid_is_normal(xmin) {
                            continue;
                        }
                        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                        let hst = unsafe { sift_f2d_xid_horizon_status(hc, xmin) };
                        if hst != SIFT_H_COMMITTED_OLD && hst != SIFT_H_COMMITTED_NEW {
                            all_ok = false;
                            break;
                        }
                    }
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { pg_free(vers.cast::<c_void>()) };
                    if !all_ok {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })();
        // SAFETY: always restore old MemoryContext and delete scratch context.
        unsafe {
            sift_f2d_mcxt_switch(old);
            sift_f2d_mcxt_delete(cx);
        }
        let sealed = res?;
        if sealed {
            // SAFETY: `d` is writable.
            unsafe { (*d).flags |= SIFT_PART_FLAG_ALL_VISIBLE as u16 };
        }
        // SAFETY: `out_sealed` is writable.
        unsafe { *out_sealed = sealed };
        Ok(())
    })
}

unsafe fn open_part_and_gdir(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
) -> Result<(*mut c_void, *mut CGranuleDesc, u32), sift_host::SiftError> {
    let mut part_ptr: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: opens part under `SIFT_HOST_TRY`.
        unsafe { sift_f2d_part_open_desc_try(rel, d, part_id, &mut part_ptr, eb) }
    })?;
    let mut dir_ptr: *mut CGranuleDesc = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: reads granule directory under `SIFT_HOST_TRY`.
        unsafe { sift_f2d_part_granule_dir_try(rel, part_ptr, &mut dir_ptr, eb) }
    })?;
    // SAFETY: `part_ptr` points to a valid `SiftPart`.
    let ng = unsafe { (*part_ptr.cast::<CSiftPart>()).hdr.ngranules };
    Ok((part_ptr, dir_ptr, ng))
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_count_visible`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_part_count_visible(
    rel: *mut c_void,
    d_in: *const CPartDesc,
    part_id: u32,
    pend: *const CPendDelRec,
    npend: c_int,
    snap: *const c_void,
    st: *mut CVisStats,
    out_count: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `snap` and `d_in` are valid.
        let sx = unsafe { sift_vis_snap_xmin(snap) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let mut d = unsafe { *d_in };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let mut pc = unsafe { sift_vis_part_class(&d, npend > 0, sx) };
        if pc == SIFT_VIS_PART_CLEAN {
            // SAFETY: `st` and `out_count` are writable.
            unsafe {
                (*st).parts_clean += 1;
                *out_count = d.nrows;
            }
            return Ok(());
        }
        let mut xc = [0u64; 67];
        let xc_ptr = xc.as_mut_ptr().cast::<c_void>();
        // SAFETY: initializes xid cache.
        unsafe { sift_f2d_xid_cache_init(xc_ptr, snap) };

        let px = if npend > 0 && !pend.is_null() {
            // SAFETY: `pend` has `npend` entries.
            let pslice = unsafe { slice::from_raw_parts(pend, npend as usize) };
            let mut seen: Vec<u64> = Vec::with_capacity(pslice.len());
            for rec in pslice {
                if (rec.tid & SIFT_PD_TID_SUCC) == 0
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    && unsafe { sift_vis_deleted_cached(xc_ptr, rec.xmax, rec.cmax) }
                {
                    seen.push(rec.tid & SIFT_PD_TID_MASK);
                }
            }
            if seen.is_empty() {
                ptr::null_mut()
            } else {
                // SAFETY: builds pending delete index from `seen`.
                unsafe { sift_f2d_pdel_idx_build(seen.as_ptr(), seen.len() as c_int) }
            }
        } else {
            ptr::null_mut()
        };

        // SAFETY: opens part and granule directory under `SIFT_HOST_TRY`.
        let (part_ptr, dir_ptr, ng) = unsafe { open_part_and_gdir(rel, &d, part_id)? };
        let mut grows: Vec<u16> = Vec::with_capacity((ng as usize).max(1));
        for g in 0..ng {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            grows.push(unsafe { (*dir_ptr.add(g as usize)).nrows });
        }

        let mut tix: *mut c_void = ptr::null_mut();
        if !px.is_null() {
            let mut tlen = 0u64;
            let mut teb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let tst = unsafe {
                sift_f2d_part_read_sec_try(
                    rel,
                    part_ptr,
                    SEC_TID_INDEX,
                    &mut tlen,
                    &mut tix,
                    &mut teb,
                )
            };
            if tst != SiftStatus::Ok {
                return Err(err_from_buf(tst, &teb));
            }
            if tix.is_null() || tlen != u64::from(ng) * (TID_INDEX_ENTRY_SIZE as u64) {
                return Err(corrupt_err("The part has no usable TID index."));
            }
        }

        let mut dv: *mut CDv = ptr::null_mut();
        if d.dv_blk != INVALID_BLOCK_NUMBER {
            let mut dveb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let dvst = unsafe {
                sift_f2d_dv_read_try(rel, &d, part_id, grows.as_ptr(), &mut dv, &mut dveb)
            };
            if dvst != SiftStatus::Ok {
                return Err(err_from_buf(dvst, &dveb));
            }
            // SAFETY: `dv` is valid.
            let dvr = unsafe { &*dv };
            d.dv_max_xid = dvr.stream_xid_max;
            d.flags = (d.flags & !(SIFT_PART_FLAG_DV_SETTLED as u16))
                | if (u32::from(dvr.stream_flags) & SIFT_DV_FLAG_ALL_SETTLED) != 0 {
                    SIFT_PART_FLAG_DV_SETTLED as u16
                } else {
                    0
                };
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            pc = unsafe { sift_vis_part_class(&d, npend > 0, sx) };
        }
        if pc == SIFT_VIS_PART_SETTLED_DV {
            // SAFETY: `st` is writable.
            unsafe { (*st).parts_settled_dv += 1 };
        }

        let mut count = 0u64;
        for g in 0..ng {
            // SAFETY: `g < ng`.
            let gd = unsafe { &*dir_ptr.add(g as usize) };
            let dg = if dv.is_null() {
                ptr::null()
            } else {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_dv_granule(dv, g) }
            };
            let hit = !px.is_null()
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                && unsafe {
                    sift_f2d_pdel_idx_may_hit(
                        px,
                        tix.cast::<u8>().add((g as usize) * TID_INDEX_ENTRY_SIZE).cast::<c_void>(),
                    )
                };
            let dv_xid = if dg.is_null() {
                0
            } else {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { (*dg).xid_max }
            };
            let gc = if pc == SIFT_VIS_PART_SETTLED_DV {
                pc
            } else {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_vis_granule_class(&d, gd, dv_xid, hit, sx) }
            };
            let dv_outright = pc == SIFT_VIS_PART_SETTLED_DV
                || (fxid_is_valid(sx) && granule_dv_settled(&d, dv_xid, sx));

            if gc == SIFT_VIS_GRANULE_SETTLED {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { (*st).granules_settled += 1 };
            } else if gc == SIFT_VIS_PER_ROW {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { (*st).granules_per_row += 1 };
            }

            let mut vers: *mut CRowVer = ptr::null_mut();
            if !granule_inserts_settled(&d, gd, sx) {
                let mut veb = SiftErrBuf::zeroed();
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let vst = unsafe {
                    sift_f2d_part_read_vers_try(rel, part_ptr, dir_ptr, g, &mut vers, &mut veb)
                };
                if vst != SiftStatus::Ok {
                    return Err(err_from_buf(vst, &veb));
                }
            }
            let mut tids: *mut u64 = ptr::null_mut();
            if hit {
                let mut teb = SiftErrBuf::zeroed();
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let tst = unsafe {
                    sift_f2d_part_read_tids_try(rel, part_ptr, dir_ptr, g, &mut tids, &mut teb)
                };
                if tst != SiftStatus::Ok {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { pg_free(vers.cast::<c_void>()) };
                    return Err(err_from_buf(tst, &teb));
                }
            }
            let nrows = usize::from(gd.nrows);
            if vers.is_null() && tids.is_null() && (dg.is_null() || dv_outright) {
                if gc == SIFT_VIS_PER_ROW {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { (*st).rows_checked += nrows as u64 };
                }
                let ndead = if dg.is_null() {
                    0u64
                } else {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { (*dg).ndead }.max(0) as u64
                };
                count += (nrows as u64).saturating_sub(ndead);
                continue;
            }
            let mut dc = [0u64; 2]; // 16 bytes == sizeof(SiftDvCursor)
            // SAFETY: initializes DV cursor for `dg`.
            unsafe { sift_f2d_dv_cursor_init(dc.as_mut_ptr().cast::<c_void>(), dg) };
            for r in 0..nrows {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let x = unsafe {
                    sift_f2d_dv_cursor_find(dc.as_mut_ptr().cast::<c_void>(), r as c_int)
                };
                if gc == SIFT_VIS_PER_ROW {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { (*st).rows_checked += 1 };
                }
                if !vers.is_null() {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let rv = unsafe { *vers.add(r) };
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    if !unsafe { sift_vis_inserted_cached(xc_ptr, rv.xmin, rv.cmin) } {
                        continue;
                    }
                }
                if !x.is_null() {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let xr = unsafe { *x };
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    if dv_outright || unsafe { sift_vis_deleted_cached(xc_ptr, xr.xmax, xr.cmax) } {
                        continue;
                    }
                }
                if !tids.is_null() {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let tid = unsafe { *tids.add(r) };
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    if unsafe { sift_f2d_pdel_idx_has(px, tid) } {
                        continue;
                    }
                }
                count += 1;
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe {
                pg_free(vers.cast::<c_void>());
                pg_free(tids.cast::<c_void>());
            }
        }
        // SAFETY: `out_count` is writable.
        unsafe { *out_count = count };
        Ok(())
    })
}
