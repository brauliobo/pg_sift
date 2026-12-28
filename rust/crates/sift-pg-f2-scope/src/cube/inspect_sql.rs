use super::abi::{F2aRemapRunC, SiftF2aPgArgs, SiftScopeMetaC, f2a_op};
use crate::f2::consts::SIFT_SCOPEREF_ACTIVE;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftManifestScopeRef;
use sift_pg_base::zero::FromZeros;
unsafe fn inspect_row(
    rsi: *mut c_void,
    rel: *mut HostRel,
    base: *mut c_void,
    sref: &SiftManifestScopeRef,
    section_sizes: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut m: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut a = SiftF2aPgArgs::new(
            &[3],
            &[
                rel.cast(),
                core::ptr::from_ref(sref).cast_mut().cast(),
                (&raw mut m).cast(),
            ],
        );
        crate::try_status!(f2a_op(17, &mut a, err));
        let bytes = a.u[0];
        let mm_blob_len = a.u[1];
        let em_len = a.u[2];
        let mm_null = a.b[0];
        let mut topk_keys = 0i32;
        if !section_sizes {
            let st_k = super::delta::patch::sift_rs_f2a_inspect_roots_with_ring(
                &raw const m,
                &mut topk_keys,
                err,
            );
            if st_k != SiftStatus::Ok {
                super::route_api::object::sift_scope_meta_close(&raw mut m);
                return st_k;
            }
        }
        let mut ea = SiftF2aPgArgs::new(
            &[4],
            &[
                rsi,
                rel.cast(),
                base,
                core::ptr::from_ref(sref).cast_mut().cast(),
                (&raw mut m).cast(),
            ],
        )
        .unsigned(&[bytes, mm_blob_len, em_len])
        .signed(&[i64::from(topk_keys)])
        .flags(&[section_sizes, mm_null]);
        f2a_op(17, &mut ea, err)
    }
}
pub unsafe extern "C" fn sift_rs_f2a_scope_inspect(
    fcinfo: *mut sift_abi::HostCallInfo,
    section_sizes: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut api_rel = [0u64; 8];
    let mut a = SiftF2aPgArgs::default();
    a.p[..2].copy_from_slice(&[fcinfo.cast(), api_rel.as_mut_ptr().cast()]);
    a.b[0] = section_sizes;
    crate::try_status!(unsafe { f2a_op(17, &mut a, err) });
    let kind = a.n[1];
    let rsi = a.p[2];
    let rel = a.p[3];
    let mut derived_base = [0u64; 8];
    let mut heap: *mut HostRel = ptr::null_mut();
    let mut vac_began = false;
    let mut res = SiftStatus::Ok;
    if kind == 1 {
        let mut sref = SiftManifestScopeRef::default();
        let mut ba = SiftF2aPgArgs::new(
            &[1],
            &[
                api_rel.as_mut_ptr().cast(),
                derived_base.as_mut_ptr().cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                (&raw mut sref).cast(),
            ],
        );
        res = unsafe { f2a_op(17, &mut ba, err) };
        heap = ba.p[2].cast();
        let base_rel = ba.p[3];
        vac_began = !base_rel.is_null();
        if res == SiftStatus::Ok && ba.b[0] {
            res =
                unsafe { inspect_row(rsi, rel.cast(), base_rel, &sref, section_sizes, &mut *err) };
        }
    } else if kind == 2 {
        let mut ra = SiftF2aPgArgs::new(&[2], &[api_rel.as_mut_ptr().cast()]);
        res = unsafe { f2a_op(17, &mut ra, err) };
        if res == SiftStatus::Ok {
            let refs = ra.p[1].cast::<SiftManifestScopeRef>();
            let nref = ra.n[1] as usize;
            for &sref in unsafe { sift_pg_base::guard::opt_slice(refs, nref) } {
                if (sref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                    res = unsafe {
                        inspect_row(
                            rsi,
                            rel.cast(),
                            ptr::null_mut(),
                            &sref,
                            section_sizes,
                            &mut *err,
                        )
                    };
                    if res != SiftStatus::Ok {
                        break;
                    }
                }
            }
        }
    }
    let mut ca = SiftF2aPgArgs::new(
        &[5],
        &[
            api_rel.as_mut_ptr().cast(),
            if heap.is_null() {
                ptr::null_mut()
            } else {
                derived_base.as_mut_ptr().cast()
            },
            heap.cast(),
        ],
    )
    .flags(&[vac_began]);
    let mut ig = SiftErrBuf::default();
    let _ = unsafe { f2a_op(17, &mut ca, &mut ig) };
    res
}
pub unsafe extern "C" fn sift_rs_f2a_remap_gidx(
    runs: *const F2aRemapRunC,
    nruns: u32,
    gidx: u32,
    out_ok: *mut bool,
) -> u32 {
    unsafe {
        let lo = crate::f2::cube::abi::pg::f2a_lower_bound(nruns, gidx, |m| {
            let r = *runs.add(m as usize);
            r.new_base + r.ngranules
        });
        if lo < nruns {
            let r = *runs.add(lo as usize);
            if gidx >= r.new_base && gidx < r.new_base + r.ngranules {
                *out_ok = true;
                return r.old_base + (gidx - r.new_base);
            }
        }
        *out_ok = false;
        0
    }
}
pub unsafe extern "C" fn sift_rs_f2a_remap_mmask_step(
    runs: *const F2aRemapRunC,
    nruns: u32,
    abs_pos: u32,
    rem: u32,
    old_first_out: *mut u32,
) -> u32 {
    unsafe {
        let lo = crate::f2::cube::abi::pg::f2a_lower_bound(nruns, abs_pos, |m| {
            let r = *runs.add(m as usize);
            r.new_base + r.ngranules
        });
        if lo >= nruns {
            return 0;
        }
        let r = *runs.add(lo as usize);
        *old_first_out = r.old_base + (abs_pos - r.new_base);
        rem.min(r.new_base + r.ngranules - abs_pos)
    }
}
