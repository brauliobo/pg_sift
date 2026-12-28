use crate::f2::cube::abi::SiftScopePairMapC;
use crate::scope::store::abi::CFuseScope;
use crate::scope::store::pg::host_try_copy;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
pub(crate) struct SiftPgV3ProbePairsArgs<'a0, 'a1> {
    pub(crate) heap: *mut HostRel,
    pub(crate) rel: *mut HostRel,
    pub(crate) cfg: *const c_void,
    pub(crate) snap: *mut HostSnap,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) fkeys: *const i64,
    pub(crate) nfkeys: u32,
    pub(crate) out: &'a0 mut *mut SiftScopePairMapC,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_v3_probe_pairs(
    SiftPgV3ProbePairsArgs {
        heap,
        rel,
        cfg,
        snap,
        km,
        fkeys,
        nfkeys,
        out,
        err,
    }: SiftPgV3ProbePairsArgs<'_, '_>,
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
    out: &mut *mut SiftScopePairMapC,
    err: &mut SiftErrBuf,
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
    ch_out: &mut *mut i64,
    n_out: &mut u32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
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
    sm_out: &mut i64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::cur_rt::sift_f2s_range_resume_start(
                ow.cast(),
                ord,
                old.cast(),
                sn,
                sm_out,
            )
        })
    }
}
pub(crate) struct SiftPgV3CheckpointChangesArgs<'a0, 'a1> {
    pub(crate) ow: *mut c_void,
    pub(crate) h: *mut c_void,
    pub(crate) cfg: *const c_void,
    pub(crate) old: *const c_void,
    pub(crate) sn: *mut HostSnap,
    pub(crate) d: *mut c_void,
    pub(crate) ok_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_v3_checkpoint_changes(
    SiftPgV3CheckpointChangesArgs {
        ow,
        h,
        cfg,
        old,
        sn,
        d,
        ok_out,
        err,
    }: SiftPgV3CheckpointChangesArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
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
pub(crate) unsafe fn sift_pg_fuse_pm_view(
    h: *mut c_void,
    fs: *const CFuseScope,
    out: &mut SiftScopePairMapC,
    err: &mut SiftErrBuf,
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
    out: &mut *mut SiftScopePairMapC,
    err: &mut SiftErrBuf,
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
