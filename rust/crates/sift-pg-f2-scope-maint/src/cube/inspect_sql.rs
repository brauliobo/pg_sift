use super::abi::{F2aRemapRunC, SiftScopeMetaC};
use crate::f2::consts::SIFT_SCOPEREF_ACTIVE;
use crate::f2::cube::abi::pg::cube;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftManifestScopeRef;
unsafe fn inspect_row(
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    rel: *mut HostRel,
    base: *mut u8,
    sref: &SiftManifestScopeRef,
    section_sizes: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut m = MaybeUninit::<SiftScopeMetaC>::zeroed();
        let mut a_value0: u64 = Default::default();
        let mut a_value1: u64 = Default::default();
        let mut a_value2: u64 = Default::default();
        let mut a_flag0: bool = Default::default();
        crate::call_host_ptr(|err| {
            cube::sift_pg_cube_part_open(
                rel.cast(),
                core::ptr::from_ref(sref).cast_mut().cast(),
                m.as_mut_ptr().cast(),
                &raw mut a_value0,
                &raw mut a_value1,
                &raw mut a_value2,
                &raw mut a_flag0,
                err,
            )
        })?;
        let bytes = a_value0;
        let mm_blob_len = a_value1;
        let em_len = a_value2;
        let mm_null = a_flag0;
        let mut topk_keys = 0i32;
        if !section_sizes {
            if let Err(e) =
                super::delta::patch::sift_rs_f2a_inspect_roots_with_ring(m.as_ptr(), &mut topk_keys)
            {
                super::route_api::object::sift_scope_meta_close(m.as_mut_ptr());
                return Err(e);
            }
        }
        crate::call_host_ptr(|err| {
            cube::sift_pg_cube_scope_specs(
                rsi.cast(),
                rel.cast(),
                base.cast(),
                core::ptr::from_ref(sref).cast_mut().cast(),
                m.as_mut_ptr().cast(),
                i64::from(topk_keys),
                bytes,
                mm_blob_len,
                em_len,
                section_sizes,
                mm_null,
                err,
            )
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_scope_inspect(
    fcinfo: *mut sift_abi::HostCallInfo,
    section_sizes: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        unsafe {
            let mut api_rel = [0u64; 8];
            let mut kind = 0;
            let mut rsi = ptr::null_mut();
            let mut rel = ptr::null_mut();
            crate::call_host_ptr(|eb| {
                cube::sift_pg_cube_api_check_desc(
                    fcinfo.cast(),
                    api_rel.as_mut_ptr().cast(),
                    &mut rsi,
                    &mut rel,
                    &mut kind,
                    section_sizes,
                    eb,
                )
            })?;
            let mut derived_base = [0u64; 8];
            let mut heap: *mut HostRel = ptr::null_mut();
            let mut vac_began = false;
            let mut res: Result<(), sift_host::SiftError> = Ok(());
            if kind == 1 {
                let mut sref = SiftManifestScopeRef::default();
                let mut ba_ptr2: *mut u8 = core::ptr::null_mut();
                let mut ba_ptr3: *mut u8 = core::ptr::null_mut();
                let mut ba_flag0: bool = Default::default();
                res = crate::call_host_ptr(|eb| {
                    cube::sift_pg_cube_rel_must_exist(
                        api_rel.as_mut_ptr().cast(),
                        derived_base.as_mut_ptr().cast(),
                        (&raw mut ba_ptr2).cast(),
                        (&raw mut ba_ptr3).cast(),
                        (&raw mut sref).cast(),
                        &raw mut ba_flag0,
                        eb,
                    )
                });
                heap = ba_ptr2.cast();
                let base_rel = ba_ptr3;
                vac_began = !base_rel.is_null();
                if res.is_ok() && ba_flag0 {
                    res = inspect_row(
                        rsi.cast(),
                        rel.cast(),
                        base_rel.cast(),
                        &sref,
                        section_sizes,
                    );
                }
            } else if kind == 2 {
                let mut ra_ptr1: *mut u8 = core::ptr::null_mut();
                let mut ra_number1: u32 = Default::default();
                res = crate::call_host_ptr(|eb| {
                    cube::sift_pg_cube_col_meta_read(
                        api_rel.as_mut_ptr().cast(),
                        (&raw mut ra_ptr1).cast(),
                        &raw mut ra_number1,
                        eb,
                    )
                });
                if res.is_ok() {
                    let refs = ra_ptr1.cast::<SiftManifestScopeRef>();
                    let nref = ra_number1 as usize;
                    for &sref in sift_pg_base::guard::opt_slice(refs, nref) {
                        if (sref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                            res = inspect_row(
                                rsi.cast(),
                                rel.cast(),
                                ptr::null_mut(),
                                &sref,
                                section_sizes,
                            );
                            if res.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
            let mut ig = SiftErrBuf::zero();
            let _ = cube::sift_pg_cube_horizon_vacuum_read_end(
                api_rel.as_mut_ptr().cast(),
                if heap.is_null() {
                    ptr::null_mut()
                } else {
                    derived_base.as_mut_ptr().cast()
                },
                heap.cast(),
                vac_began,
                &mut ig,
            );
            res
        }
    })
}
#[unsafe(no_mangle)]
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
                {
                    *out_ok = true
                };
                return r.old_base + (gidx - r.new_base);
            }
        }
        {
            *out_ok = false
        };
        0
    }
}
#[unsafe(no_mangle)]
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
        {
            *old_first_out = r.old_base + (abs_pos - r.new_base)
        };
        rem.min(r.new_base + r.ngranules - abs_pos)
    }
}
