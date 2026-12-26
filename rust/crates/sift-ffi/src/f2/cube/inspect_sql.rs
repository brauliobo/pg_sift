//! Rust orchestration for `sift.scope_stats` / `sift.scope_section_sizes` and
//! remapped granule-source index lookup migrated out of `host_pg/f2_cube_pg*.c`.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftManifestScopeRef;

use super::abi::{F2aRemapRunC, SiftF2aPgArgs, SiftScopeMetaC, f2a_op};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPEREF_ACTIVE;

unsafe fn inspect_row(
    rsi: *mut c_void,
    rel: *mut c_void,
    base: *mut c_void,
    sref: &SiftManifestScopeRef,
    section_sizes: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = MaybeUninit::<SiftScopeMetaC>::zeroed();
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 3;
    a.p[0] = rel;
    a.p[1] = (sref as *const SiftManifestScopeRef).cast_mut().cast();
    a.p[2] = m.as_mut_ptr().cast();
    // SAFETY: opens scope part via `SIFT_HOST_TRY` op 17/3.
    let st = unsafe { f2a_op(17, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let bytes = a.u[0];
    let mm_blob_len = a.u[1];
    let em_len = a.u[2];
    let mm_null = a.b[0];
    let mut topk_keys = 0i32;
    if !section_sizes {
        // SAFETY: counts topk roots directly in Rust.
        let st_k = unsafe {
            super::delta::patch::sift_rs_f2a_inspect_roots_with_ring(
                m.as_ptr(),
                &mut topk_keys,
                err,
            )
        };
        if st_k != SiftStatus::Ok {
            // SAFETY: closes scope meta on error.
            unsafe { super::route_api::object::sift_scope_meta_close(m.as_mut_ptr()) };
            return st_k;
        }
    }
    let mut ea = SiftF2aPgArgs::default();
    ea.n[0] = 4;
    ea.p[0] = rsi;
    ea.p[1] = rel;
    ea.p[2] = base;
    ea.p[3] = (sref as *const SiftManifestScopeRef).cast_mut().cast();
    ea.p[4] = m.as_mut_ptr().cast();
    ea.b[0] = section_sizes;
    ea.b[1] = mm_null;
    ea.u[0] = bytes;
    ea.u[1] = mm_blob_len;
    ea.u[2] = em_len;
    ea.i[0] = i64::from(topk_keys);
    // SAFETY: emits row and closes `SiftScopeMeta` via `SIFT_HOST_TRY` op 17/4.
    unsafe { f2a_op(17, &mut ea, err) }
}

/// Rust entrypoint for `sift_scope_stats` and `sift_scope_section_sizes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_scope_inspect(
    fcinfo: *mut c_void,
    section_sizes: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut api_rel = [0u64; 8];
    let mut a = SiftF2aPgArgs::default();
    a.p[..2].copy_from_slice(&[fcinfo, api_rel.as_mut_ptr().cast()]);
    a.b[0] = section_sizes;
    // SAFETY: initializes SRF and opens relation via op 17/0.
    let st = unsafe { f2a_op(17, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let kind = a.n[1];
    let rsi = a.p[2];
    let rel = a.p[3];
    let mut derived_base = [0u64; 8];
    let mut heap: *mut c_void = ptr::null_mut();
    let mut vac_began = false;
    let mut res = SiftStatus::Ok;
    if kind == 1 {
        let mut sref = SiftManifestScopeRef::default();
        let mut ba = SiftF2aPgArgs::default();
        ba.n[0] = 1;
        ba.p[0] = api_rel.as_mut_ptr().cast();
        ba.p[1] = derived_base.as_mut_ptr().cast();
        ba.p[4] = (&raw mut sref).cast();
        // SAFETY: binds derived base and reads scope ref via op 17/1.
        res = unsafe { f2a_op(17, &mut ba, err) };
        heap = ba.p[2];
        let base_rel = ba.p[3];
        vac_began = !base_rel.is_null();
        if res == SiftStatus::Ok && ba.b[0] {
            // SAFETY: inspects the active scope summary row.
            res = unsafe { inspect_row(rsi, rel, base_rel, &sref, section_sizes, err) };
        }
    } else if kind == 2 {
        let mut ra = SiftF2aPgArgs::default();
        ra.n[0] = 2;
        ra.p[0] = api_rel.as_mut_ptr().cast();
        // SAFETY: reads manifest scope refs via op 17/2.
        res = unsafe { f2a_op(17, &mut ra, err) };
        if res == SiftStatus::Ok {
            let refs = ra.p[1].cast::<SiftManifestScopeRef>();
            let nref = ra.n[1] as usize;
            for i in 0..nref {
                // SAFETY: `refs` has `nref` valid entries.
                let sref = unsafe { *refs.add(i) };
                if (sref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                    // SAFETY: inspects active scope summary row.
                    res = unsafe {
                        inspect_row(rsi, rel, ptr::null_mut(), &sref, section_sizes, err)
                    };
                    if res != SiftStatus::Ok {
                        break;
                    }
                }
            }
        }
    }
    let mut ca = SiftF2aPgArgs::default();
    ca.n[0] = 5;
    ca.p[0] = api_rel.as_mut_ptr().cast();
    ca.p[1] = if heap.is_null() {
        ptr::null_mut()
    } else {
        derived_base.as_mut_ptr().cast()
    };
    ca.p[2] = heap;
    ca.b[0] = vac_began;
    let mut ig = SiftErrBuf::zeroed();
    // SAFETY: releases vacuum read guard, derived base, heap, and api_rel.
    let _ = unsafe { f2a_op(17, &mut ca, &mut ig) };
    res
}

/// Binary-searches `runs[0..nruns)` to map remapped granule `gidx` to old granule index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_remap_gidx(
    runs: *const F2aRemapRunC,
    nruns: u32,
    gidx: u32,
    out_ok: *mut bool,
) -> u32 {
    let lo = crate::f2::cube::abi::pg_leaf::f2a_lower_bound(nruns, gidx, |m| {
        // SAFETY: `m < nruns`.
        let r = unsafe { *runs.add(m as usize) };
        r.new_base + r.ngranules
    });
    if lo < nruns {
        // SAFETY: `lo < nruns`.
        let r = unsafe { *runs.add(lo as usize) };
        if gidx >= r.new_base && gidx < r.new_base + r.ngranules {
            // SAFETY: writes validity output.
            unsafe { *out_ok = true };
            return r.old_base + (gidx - r.new_base);
        }
    }
    // SAFETY: writes validity output.
    unsafe { *out_ok = false };
    0
}

/// Computes the next contiguous remapped chunk for `member_mask`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_remap_mmask_step(
    runs: *const F2aRemapRunC,
    nruns: u32,
    abs_pos: u32,
    rem: u32,
    old_first_out: *mut u32,
) -> u32 {
    let lo = crate::f2::cube::abi::pg_leaf::f2a_lower_bound(nruns, abs_pos, |m| {
        // SAFETY: `m < nruns`.
        let r = unsafe { *runs.add(m as usize) };
        r.new_base + r.ngranules
    });
    if lo >= nruns {
        return 0;
    }
    // SAFETY: `lo < nruns`.
    let r = unsafe { *runs.add(lo as usize) };
    // SAFETY: writes remapped start granule.
    unsafe { *old_first_out = r.old_base + (abs_pos - r.new_base) };
    rem.min(r.new_base + r.ngranules - abs_pos)
}
