use crate::cube::abi::SiftScopeSectionC;
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::scope::store::abi::CFuseScope;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostSnap;
#[inline]
pub(crate) unsafe fn sift_pg_v3_all_pair_edits(
    p: &crate::scope::store::structs::CScopeParts,
    ch_out: &mut *mut i64,
    n_out: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    let mut ok = false;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            ok = crate::scope::store::cur_rt::sift_f2s_all_pair_edits(p, ch_out, n_out)
        })
    }?;
    Ok(ok)
}
#[inline]
pub(crate) unsafe fn sift_pg_v3_range_resume_start(
    ow: *mut c_void,
    ord: i32,
    old: *const c_void,
    sn: *mut HostSnap,
    sm_out: &mut i64,
) -> Result<bool, sift_host::SiftError> {
    let mut ok = false;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            ok = crate::scope::store::cur_rt::sift_f2s_range_resume_start(ow.cast(), ord, old.cast(), sn, sm_out)
        })
    }?;
    Ok(ok)
}
#[inline]
pub(crate) unsafe fn sift_pg_v3_checkpoint_changes(
    ow: *mut c_void,
    h: *mut c_void,
    cfg: *const c_void,
    old: *const c_void,
    sn: *mut HostSnap,
    d: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::scope::store::cur_rt::sift_f2s_checkpoint_changes(
                ow.cast(),
                h.cast(),
                cfg.cast(),
                old.cast(),
                sn,
                d.cast(),
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_fuse_pm_view(
    h: *mut c_void,
    fs: *const CFuseScope,
    out: &mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let fsp = &*fs;
            let base = h.byte_add(fsp.pairs_off);
            *out = crate::scope::store::pair_pages_rt::sift_f2s_pair_attach((&raw const fsp.pairs).cast(), base);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_pck2_overlay_pm(
    sec: *const c_void,
    nkeys: u32,
) -> Result<*mut SiftScopePairMapC, sift_host::SiftError> {
    let mut found = core::ptr::null_mut();
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            found = crate::f2::cube::api::sift_pck2_overlay_pairmap(
                (*sec.cast::<SiftScopeSectionC>()).get(),
                ptr::null_mut(),
                ptr::null(),
                0,
                nkeys,
            )
        })
    }?;
    Ok(found)
}
