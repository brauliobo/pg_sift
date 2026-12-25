//! `SIFT_RS_CALL` entry points of the preaggregate granule readers.

use super::super::preagg_v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, gran_wire_range, preagg_read_bytes,
};
use super::gran::{dist_span_read_impl, gran_read_filled, gran_read_stored};
use super::{PREAGG_SPAN_BYTES, SIFT_SEC_BLOCK_SIZE, ensure_granule_dir_impl};
use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggCubeDesc, SiftPreaggDistRef};
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::SiftPreaggGranNulls;
use crate::f2d_storage_ffi::abi::{SIFT_SEC_FLAG_BLOCKED, sift_f2d_part_section};
use crate::ffi_guard;
use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::wire::{SIFT_PAG_HAS_DIM_NULLS, SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PDIST_PATCHED};

/* ---- SIFT_RS_CALL Entrypoints ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_gran_nulls_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_gran_nulls_read(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut SiftPreaggGranNulls,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp` is valid.
        let p = unsafe { &*pp };
        if (p.hdr.flags & SIFT_PAG_HAS_DIM_NULLS) == 0
            || cube < 0
            || cube >= c_int::from(p.hdr.ncubes)
            || g >= p.hdr.ngranules
        {
            // SAFETY: `ok_out` is writable.
            unsafe { ok_out.write(false) };
            return Ok(());
        }
        let off = p.hdr.cubes_off
            + u64::from(p.hdr.ncubes) * 152
            + ((cube as u64) * u64::from(p.hdr.ngranules) + u64::from(g)) * 8;
        preagg_read_bytes(rel, p, off, 8, out.cast())?;
        // SAFETY: `ok_out` is writable.
        unsafe { ok_out.write(true) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_ensure_granule_dir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_ensure_granule_dir(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cd: *const SiftPreaggCubeDesc,
    r: *mut CPreaggRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp`, `cd`, `r` are valid per caller contract.
        ensure_granule_dir_impl(rel, unsafe { &*pp }, unsafe { &*cd }, unsafe { &mut *r })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_gran_read_*`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_gran_read(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    borrow: bool,
    spec: *const c_void,
    out: *mut CPreaggGran,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp` and `out` are valid per caller contract.
        let (p, o) = unsafe { (&*pp, &mut *out) };
        if cube > 0 && (p.cube[cube as usize].flags & SIFT_PCUBE_ROLLUP_ELIDED) != 0 {
            gran_read_filled(rel, p, cube, g, borrow, spec, o)
        } else {
            gran_read_stored(rel, p, cube, g, borrow, spec, o)
        }
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_gran_wire_len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_gran_wire_len(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp` is valid.
        let p = unsafe { &*pp };
        if g >= p.hdr.ngranules {
            // SAFETY: `out_len` is writable.
            unsafe { out_len.write(0) };
            return Ok(());
        }
        let cd = &p.cube[cube as usize];
        // SAFETY: `cube < p.hdr.ncubes`.
        let r = unsafe { &mut *p.read.add(cube as usize) };
        ensure_granule_dir_impl(rel, p, cd, r)?;
        let (from, to) = gran_wire_range(cd, p.wire_layout, r.dir, g);
        // SAFETY: `out_len` is writable.
        unsafe { out_len.write(to.saturating_sub(from)) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_cube_skipped_grans`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_cube_skipped_grans(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    out_cnt: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp` is valid.
        let p = unsafe { &*pp };
        let cd = &p.cube[cube as usize];
        // SAFETY: `cube < p.hdr.ncubes`.
        let r = unsafe { &mut *p.read.add(cube as usize) };
        ensure_granule_dir_impl(rel, p, cd, r)?;
        let mut skipped = 0u32;
        for g in 0..(p.hdr.ngranules as usize) {
            // SAFETY: `g + 1 <= p.hdr.ngranules`.
            if unsafe { *r.dir.add(g + 1) == *r.dir.add(g) } {
                skipped += 1;
            }
        }
        // SAFETY: `out_cnt` is writable.
        unsafe { out_cnt.write(skipped) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_dist_span_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_dist_span_read(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
    out_ptr: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp` is valid.
        let ptr = dist_span_read_impl(rel, unsafe { &*pp }, off, len)?;
        // SAFETY: `out_ptr` is writable.
        unsafe { out_ptr.write(ptr) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_gran_dist_batch_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_gran_dist_batch_read(
    rel: *mut c_void,
    gran: *const CPreaggGran,
    refs: *const *const SiftPreaggDistRef,
    n: c_int,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if n <= 0 {
            return Ok(());
        }
        let nu = n as usize;
        // SAFETY: `gran`, `refs[..nu]`, and `out[..nu]` are valid per caller contract.
        let (gr, ref_s, out_s) = unsafe {
            (
                &*gran,
                slice::from_raw_parts(refs, nu),
                slice::from_raw_parts_mut(out, nu),
            )
        };
        let mut min_off = u64::MAX;
        let mut max_end = 0u64;
        let mut n_disk = 0usize;
        for i in 0..nu {
            let rp = ref_s[i];
            if rp.is_null() {
                out_s[i] = ptr::null();
                continue;
            }
            // SAFETY: `rp` is non-null valid `SiftPreaggDistRef`.
            let r = unsafe { &*rp };
            if r.len == 0 {
                out_s[i] = ptr::null();
                continue;
            }
            if (r.mode & SIFT_PDIST_PATCHED) != 0 {
                // SAFETY: `r.off + r.len <= gr.dist.len` per invariant.
                out_s[i] = unsafe { gr.dist.data.add(r.off as usize).cast_const() };
                continue;
            }
            out_s[i] = ptr::null();
            let ro = u64::from(r.off);
            let re = ro + u64::from(r.len);
            if ro < min_off {
                min_off = ro;
            }
            if re > max_end {
                max_end = re;
            }
            n_disk += 1;
        }
        if n_disk == 0 {
            return Ok(());
        }
        // SAFETY: `gr.pp` is valid.
        let pp = unsafe { &*gr.pp };
        // SAFETY: non-throwing section lookup.
        let sec = unsafe { sift_f2d_part_section(pp.part, pp.sec_tag) };
        // SAFETY: `sec` is null or valid `CSecDirEntry`.
        let is_blocked = !sec.is_null() && (unsafe { (*sec).flags } & SIFT_SEC_FLAG_BLOCKED) != 0;
        let max_span = if is_blocked {
            SIFT_SEC_BLOCK_SIZE
        } else {
            PREAGG_SPAN_BYTES
        };
        if max_end - min_off <= max_span {
            let span = dist_span_read_impl(rel, pp, min_off, max_end - min_off)?;
            for i in 0..nu {
                // SAFETY: `ref_s[i]` is null or valid.
                let r_opt = unsafe { ref_s[i].as_ref() };
                if let Some(r) = r_opt
                    && r.len > 0
                    && (r.mode & SIFT_PDIST_PATCHED) == 0
                {
                    // SAFETY: `r.off >= min_off` and within `span`.
                    out_s[i] = unsafe { span.add((u64::from(r.off) - min_off) as usize) };
                }
            }
            return Ok(());
        }
        let mut i = 0usize;
        while i < nu {
            // SAFETY: `ref_s[i]` is null or valid.
            let Some(r0) = (unsafe { ref_s[i].as_ref() }) else {
                i += 1;
                continue;
            };
            if r0.len == 0 || (r0.mode & SIFT_PDIST_PATCHED) != 0 {
                i += 1;
                continue;
            }
            let mut lo = u64::from(r0.off);
            let mut hi = lo + u64::from(r0.len);
            let mut end = i + 1;
            while end < nu {
                // SAFETY: `ref_s[end]` is null or valid.
                if let Some(rk) = unsafe { ref_s[end].as_ref() }
                    && rk.len > 0
                    && (rk.mode & SIFT_PDIST_PATCHED) == 0
                {
                    let nlo = lo.min(u64::from(rk.off));
                    let nhi = hi.max(u64::from(rk.off) + u64::from(rk.len));
                    if nhi - nlo > max_span {
                        break;
                    }
                    lo = nlo;
                    hi = nhi;
                }
                end += 1;
            }
            let span = dist_span_read_impl(rel, pp, lo, hi - lo)?;
            for k in i..end {
                // SAFETY: `ref_s[k]` is null or valid.
                if let Some(rk) = unsafe { ref_s[k].as_ref() }
                    && rk.len > 0
                    && (rk.mode & SIFT_PDIST_PATCHED) == 0
                {
                    // SAFETY: `rk.off >= lo` within `span`.
                    out_s[k] = unsafe { span.add((u64::from(rk.off) - lo) as usize) };
                }
            }
            i = end;
        }
        Ok(())
    })
}
