//! Plan query/load/unload/free C-ABI exports for `r3_col_ffi::gpu_plan`.

use crate::guard::host_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_gpu::{SIFT_VK_MAXCOLS, SiftVkKey, SiftVkTabKey, wire_gran_meta};
use sift_host::SiftError;

use crate::f2d_storage_ffi::granule_abi::CGranuleView;
use crate::ffi_guard;
use crate::r3_col_ffi::gpu_chunk::sift_gpu_chunk_fill;
use crate::r3_col_ffi::gpu_plan::{
    CSiftGpuDictView, CSiftGpuPlan, GpuPlanPriv, pg_hash_combine64, release_pins,
    sift_r3_gpu_load_granule_view,
};

/// Drops the boxed `GpuPlanPriv` from PG `MemoryContextCallback` on `mcxt` reset/delete.
///
/// # Safety
/// `priv_ptr` must be a raw pointer returned by `Box::into_raw` for `GpuPlanPriv`, called once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gpu_f2_drop_priv(priv_ptr: *mut c_void) {
    if priv_ptr.is_null() {
        return;
    }
    // SAFETY: `priv_ptr` was created via `Box::into_raw` and is dropped once on `mcxt` cleanup.
    let mut pv = unsafe { Box::from_raw(priv_ptr.cast::<GpuPlanPriv>()) };
    release_pins(&mut pv);
}

/// # Safety
/// `p` valid `SiftGpuPlan`; `out` writable `SiftVkTabKey`.
pub unsafe extern "C" fn sift_gpu_f2_tab_key(
    p: *const CSiftGpuPlan,
    g0: u32,
    g1: u32,
    out: *mut SiftVkTabKey,
) {
    // SAFETY: `p` and `p.priv_` are valid.
    let pv = unsafe { &*(*p).priv_.cast::<GpuPlanPriv>() };
    let key = SiftVkTabKey {
        spc: pv.loc.spc_oid,
        db: pv.loc.db_oid,
        rel: u64::from(pv.loc.rel_number),
        manifest_gen: pv.manifest,
        col_mask: pv.col_mask,
        granules: pg_hash_combine64(pg_hash_combine64(pv.sig, u64::from(g0)), u64::from(g1)),
        strided: 0,
    };
    // SAFETY: `out` is writable.
    unsafe { *out = key };
}

/// # Safety
/// `p` valid; `out` holds `p.ngran * p.ncols` writable `SiftVkKey`s.
pub unsafe extern "C" fn sift_gpu_f2_keys(p: *const CSiftGpuPlan, out: *mut SiftVkKey) {
    // SAFETY: caller guarantees valid `p` and `out`.
    unsafe {
        let plan = &*p;
        let n = (plan.ngran as usize) * (plan.ncols as usize);
        for i in 0..n {
            *out.add(i) = (*plan.chunk.add(i)).key;
        }
    }
}

/// # Safety
/// `p` valid; output pointers writable.
pub unsafe extern "C" fn sift_gpu_f2_locate(
    p: *const CSiftGpuPlan,
    i: u32,
    part_id: *mut u32,
    part_gen: *mut u64,
    granule: *mut u32,
) {
    // SAFETY: `p` and `p.priv_` are valid; `i < p.ngran`.
    unsafe {
        let pv = &*(*p).priv_.cast::<GpuPlanPriv>();
        let idx = i as usize;
        let pp = &pv.parts[pv.part_of[idx] as usize];
        *part_id = pp.part_id;
        *part_gen = pp.part_gen;
        *granule = pv.local[idx];
    }
}

/// # Safety
/// `p` valid; `g0`, `g1` writable.
pub unsafe extern "C" fn sift_gpu_f2_part(
    p: *const CSiftGpuPlan,
    i: u32,
    g0: *mut u32,
    g1: *mut u32,
) {
    // SAFETY: `p` and `p.priv_` are valid; `i < pv.parts.len()`.
    unsafe {
        let pv = &*(*p).priv_.cast::<GpuPlanPriv>();
        let pp = &pv.parts[i as usize];
        *g0 = pp.g0;
        *g1 = pp.g0 + pp.nsel;
    }
}

/// # Safety
/// `p` valid; `i < ndevice`, `slot < ncols`.
pub unsafe extern "C" fn sift_gpu_f2_dict(
    p: *const CSiftGpuPlan,
    i: u32,
    slot: c_int,
) -> CSiftGpuDictView {
    // SAFETY: `p` and `p.priv_` are valid.
    unsafe {
        let pv = &*(*p).priv_.cast::<GpuPlanPriv>();
        pv.parts[i as usize].dict[slot as usize]
    }
}

/// # Safety
/// `p` valid.
pub unsafe extern "C" fn sift_gpu_f2_covers(p: *const CSiftGpuPlan, part_gen: u64) -> bool {
    // SAFETY: `p` and `p.priv_` are valid; `pv.gens` is sorted ascending.
    let pv = unsafe { &*(*p).priv_.cast::<GpuPlanPriv>() };
    pv.gens.binary_search(&part_gen).is_ok()
}

pub(crate) unsafe fn sift_r3_gpu_plan_cx_delete(cx: *mut sift_abi::HostMemCtx) {
    // SAFETY: delegates to canonical `pg_mcxt_delete`.
    unsafe { crate::r3_f2_pc_ffi::pg_mcxt_delete(cx.cast()) };
}

pub(crate) unsafe fn sift_r3_gpu_load_cx_reset(cx: *mut sift_abi::HostMemCtx) {
    // SAFETY: delegates to canonical `pg_mcxt_reset`.
    unsafe { crate::r3_f2_pc_ffi::pg_mcxt_reset(cx.cast()) };
}

pub(crate) unsafe fn sift_r3_gpu_switch_cx(
    cx: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::HostMemCtx {
    // SAFETY: delegates to canonical `sift_f2d_mcxt_switch`.
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_mcxt_switch(cx) }
}

pub(crate) unsafe fn sift_r3_gpu_stage_has_pending(
    rel: *mut c_void,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call to `sift_stage_has_pending`.
    unsafe { *out = crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_has_pending(rel) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_gpu_dv_mask(
    rel: *mut c_void,
    pin: *mut c_void,
    gl: u32,
    snap: *mut c_void,
    mask_out: *mut u64,
    has_dg_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dg = ptr::null();
    // SAFETY: direct Rust call to `sift_r3_pin_dv_granule`.
    let st = unsafe {
        crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule(rel, pin, gl, &mut dg, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if dg.is_null() {
        // SAFETY: `has_dg_out` is writable.
        unsafe { *has_dg_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: `has_dg_out` is writable; direct Rust call to `sift_r3_dv_mask64`.
    unsafe { *has_dg_out = true };
    let mut n = 0u16;
    // SAFETY: direct Rust call to `sift_r3_dv_mask64`.
    unsafe {
        crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_mask64(
            dg, snap, mask_out, &mut n, err,
        )
    }
}

/// Direct C-ABI entrypoint replacing `sift_gpu_f2_plan`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_gpu_f2_plan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_f2_plan(
    q: *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftGpuPlan {
    // SAFETY: `SiftGpuQuery::rel` is at offset 0.
    let rel = unsafe { *q.cast::<*mut c_void>() };
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            super::gpu_plan::sift_rs_gpu_f2_plan(q, mcxt, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint replacing `sift_gpu_f2_load`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_gpu_f2_load`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_f2_load(
    p: *mut CSiftGpuPlan,
    g0: u32,
    gmax: u32,
    max_bytes: u64,
    resident: *const u8,
    g1: *mut u32,
    why: *mut *const c_char,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_rs_gpu_f2_load(p, g0, gmax, max_bytes, resident, g1, why, ok, eb)
        })
    }
}

/// # Safety
/// `p` valid; `resident` null or valid; `g1`, `why`, `ok_out`, `err` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_gpu_f2_load(
    p: *mut CSiftGpuPlan,
    g0: u32,
    gmax: u32,
    max_bytes: u64,
    resident: *const u8,
    g1: *mut u32,
    why: *mut *const c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `p` and `p.priv_` are valid.
        let plan = unsafe { &mut *p };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pv = unsafe { &mut *plan.priv_.cast::<GpuPlanPriv>() };
        let ncols = plan.ncols as usize;
        // SAFETY: switches to `load_cx` for chunk allocations during load.
        let old_cx = unsafe { sift_r3_gpu_switch_cx(pv.load_cx) };
        pv.loaded_lo = pv.loaded_lo.min(g0);
        let mut bytes = 0u64;
        let mut g = g0;
        let mut ok = true;
        let res = (|| -> Result<(), SiftError> {
            while g < gmax && ok {
                // SAFETY: `g < plan.ngran`.
                let has_dead = unsafe { !(*plan.gran.add(g as usize)).dead.is_null() };
                let meta = wire_gran_meta(plan.ncols, has_dead);
                if g > g0 && bytes + meta > max_bytes {
                    break;
                }
                let pp = &pv.parts[pv.part_of[g as usize] as usize];
                let gl = pv.local[g as usize];
                let mut chunks: [c_int; SIFT_VK_MAXCOLS] = [0; SIFT_VK_MAXCOLS];
                let mut col = [0usize; SIFT_VK_MAXCOLS];
                let mut n = 0usize;
                for c in 0..ncols {
                    let idx = (g as usize) * ncols + c;
                    // SAFETY: clears chunk fields while preserving `key`.
                    unsafe {
                        let ch = &mut *plan.chunk.add(idx);
                        let key = ch.key;
                        ptr::write_bytes(ch, 0, 1);
                        ch.key = key;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let is_res = !resident.is_null() && unsafe { *resident.add(idx) != 0 };
                    if !is_res {
                        chunks[n] = (pp.phys[c] as c_int) + 1;
                        col[n] = c;
                        n += 1;
                    }
                }
                let mut data = 0u64;
                if n > 0 {
                    // SAFETY: `g < plan.ngran`.
                    let expected_nrows = unsafe { (*plan.gran.add(g as usize)).nrows };
                    let mut view = core::mem::MaybeUninit::<CGranuleView>::zeroed();
                    let mut nrows_ok = false;
                    // SAFETY: loads selective chunks for granule `gl` into `load_cx`.
                    host_try(|eb| unsafe {
                        sift_r3_gpu_load_granule_view(
                            pv.rel,
                            pp.part,
                            gl,
                            expected_nrows,
                            chunks.as_ptr(),
                            n as c_int,
                            pv.load_cx,
                            view.as_mut_ptr(),
                            &mut nrows_ok,
                            eb,
                        )
                    })?;
                    if !nrows_ok {
                        if !why.is_null() {
                            // SAFETY: `why` is writable.
                            unsafe {
                                *why = c"a granule of the part is not the one planned".as_ptr()
                            };
                        }
                        ok = false;
                        break;
                    }
                    // SAFETY: initialized by `sift_r3_gpu_load_granule_view`.
                    let v = unsafe { view.assume_init() };
                    for &c in col.iter().take(n) {
                        let idx = (g as usize) * ncols + c;
                        // SAFETY: fills `CSiftVkChunk` from granule view.
                        let filled = unsafe {
                            let ch = plan.chunk.add(idx);
                            let z = pp.zone[c].add(gl as usize);
                            sift_gpu_chunk_fill(&v, pp.phys[c] as c_int, pv.kinds[c], z, ch, why)
                        };
                        if !filled {
                            ok = false;
                            break;
                        }
                        // SAFETY: `idx < plan.ngran * ncols`.
                        let clen = u64::from(unsafe { (*plan.chunk.add(idx)).len });
                        data += (clen + 7) & !7u64;
                    }
                }
                if !ok {
                    break;
                }
                if g > g0 && bytes + meta + data > max_bytes {
                    for c in 0..ncols {
                        // SAFETY: clears loaded chunk pointers for unaccepted granule.
                        unsafe { (*plan.chunk.add((g as usize) * ncols + c)).bytes = ptr::null() };
                    }
                    break;
                }
                bytes += meta + data;
                g += 1;
            }
            Ok(())
        })();
        // SAFETY: always restores caller's `MemoryContext`.
        unsafe { sift_r3_gpu_switch_cx(old_cx) };
        res?;
        pv.loaded_hi = pv.loaded_hi.max(if ok { g } else { g + 1 });
        // SAFETY: `g1` and `ok_out` are writable.
        unsafe {
            *g1 = g;
            *ok_out = ok;
        }
        Ok(())
    })
}

/// # Safety
/// `p` valid.
pub unsafe extern "C" fn sift_gpu_f2_unload(p: *mut CSiftGpuPlan) {
    // SAFETY: `p` and `p.priv_` are valid.
    unsafe {
        let plan = &mut *p;
        let pv = &mut *plan.priv_.cast::<GpuPlanPriv>();
        let lo = (pv.loaded_lo as usize) * (plan.ncols as usize);
        let hi = (pv.loaded_hi as usize) * (plan.ncols as usize);
        for i in lo..hi {
            (*plan.chunk.add(i)).bytes = ptr::null();
        }
        sift_r3_gpu_load_cx_reset(pv.load_cx);
        pv.loaded_lo = plan.ngran;
        pv.loaded_hi = 0;
    }
}

/// # Safety
/// `p` valid.
pub unsafe extern "C" fn sift_gpu_f2_free(p: *mut CSiftGpuPlan) {
    // SAFETY: `p` and `p.priv_` are valid.
    unsafe {
        let plan = &mut *p;
        let pv = &mut *plan.priv_.cast::<GpuPlanPriv>();
        release_pins(pv);
        if !pv.plan_cx.is_null() {
            sift_r3_gpu_plan_cx_delete(pv.plan_cx);
            pv.plan_cx = ptr::null_mut();
            pv.load_cx = ptr::null_mut();
        }
        pv.parts.clear();
        pv.part_of.clear();
        pv.local.clear();
        pv.gens.clear();
        plan.gran = ptr::null_mut();
        plan.chunk = ptr::null_mut();
        plan.est_chunk = ptr::null_mut();
    }
}
