//! `SIFT_HOST_TRY`-guarded Rust-to-Rust bridges replacing the old temporary C
//! trampolines (`sift_pg_over_*`, `sift_pg_scan_*`, `sift_pg_v3_*`,
//! `sift_pg_w4_*`, `sift_pg_dims_*`, `sift_pg_slot_*`, `sift_pg_decode_*`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::SiftScopePairMapC;

use crate::scope::store::abi::CFuseScope;
use crate::scope::store::pg::host_try_copy;

pub(crate) unsafe fn sift_pg_v3_probe_pairs(
    heap: *mut HostRel,
    rel: *mut HostRel,
    cfg: *const c_void,
    snap: *mut HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    fkeys: *const i64,
    nfkeys: u32,
    out: &mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::scope::store::twohop_rt::sift_f2s_probe_pairs(
                heap,
                rel,
                cfg.cast(),
                snap,
                km,
                fkeys,
                nfkeys,
            )
        })
    }
}

pub(crate) unsafe fn sift_pg_v3_probe_edited(
    p: *mut crate::scope::store::structs::CScopeParts,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::scope::store::twohop_rt::sift_f2s_probe_edited(p)
        })
    }
}

pub(crate) unsafe fn sift_pg_v3_all_pair_edits(
    p: *mut crate::scope::store::structs::CScopeParts,
    ch_out: *mut *mut i64,
    n_out: *mut u32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::cur_rt::sift_f2s_all_pair_edits(p, ch_out, n_out)
        })
    }
}

pub(crate) unsafe fn sift_pg_v3_range_resume_start(
    ow: *mut c_void,
    ord: i32,
    old: *const c_void,
    sn: *mut HostSnap,
    sm_out: *mut i64,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::cur_rt::sift_f2s_range_resume_start(
                ow,
                ord,
                old.cast(),
                sn,
                sm_out,
            )
        })
    }
}

pub(crate) unsafe fn sift_pg_v3_checkpoint_changes(
    ow: *mut c_void,
    h: *mut c_void,
    cfg: *const c_void,
    old: *const c_void,
    sn: *mut HostSnap,
    d: *mut c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::cur_rt::sift_f2s_checkpoint_changes(
                ow,
                h.cast(),
                cfg.cast(),
                old.cast(),
                sn,
                d.cast(),
            )
        })
    }
}

pub(crate) unsafe fn sift_pg_fuse_pm_view(
    h: *mut c_void,
    fs: *const CFuseScope,
    out: &mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            let fsp = &*fs;
            let base = h.byte_add(fsp.pairs_off);
            *out = crate::scope::store::pair_pages_rt::sift_f2s_pair_attach(
                (&raw const fsp.pairs).cast(),
                base,
            );
        })
    }
}

pub(crate) unsafe fn sift_pg_pck2_overlay_pm(
    sec: *const c_void,
    nkeys: u32,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::f2::cube::api::sift_pck2_overlay_pairmap(
                sec.cast(),
                ptr::null_mut(),
                ptr::null(),
                0,
                nkeys,
            )
        })
    }
}
