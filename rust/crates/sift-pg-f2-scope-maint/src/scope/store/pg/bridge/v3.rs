use crate::cube::abi::SiftScopeSectionC;
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::scope::store::abi::CFuseScope;
use core::ffi::c_void;
use core::ptr;
#[inline]
pub(crate) unsafe fn sift_pg_v3_all_pair_edits(
    p: &crate::scope::store::structs::CScopeParts,
    ch_out: &mut *mut i64,
    n_out: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    let mut ok = false;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let mut edits = crate::shared::SiftConnKeysC::default();
            ok = crate::scope::store::cur_rt::sift_f2s_all_pair_edits(p, &mut edits);
            if ok {
                *ch_out = edits.keys;
                *n_out = edits.n;
            }
        })
    }?;
    Ok(ok)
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
    sec: *const SiftScopeSectionC,
    nkeys: u32,
) -> Result<*mut SiftScopePairMapC, sift_host::SiftError> {
    let mut found = core::ptr::null_mut();
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            found =
                crate::f2::cube::api::sift_pck2_overlay_pairmap((*sec).get(), ptr::null_mut(), ptr::null(), 0, nkeys)
        })
    }?;
    Ok(found)
}
