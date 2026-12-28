use super::{CTierPgOp, tier_op_c};
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::storage::abi::consts::SIFT_COMPACT_TRY_JOIN;
use crate::f2::storage::abi::structs::CSiftCompactCut;
use crate::f2::storage::abi::{
    SIFT_PARTENTRY_HAS_COL_DELTA, sift_f2_pg_next_full_xid, sift_f2st_phase_visit,
};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::pg_try::{part_has_col_delta, pg_try, pg_try_into_err};
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2::storage::root::rel::meta_ops::sift_col_meta_read;
use crate::f2::storage::tier::cache::CSiftTierCache;
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::io::{
    CTierBackend, CTierBackendOps, CTierListing, CTierObjInfo, CTierRangeGet, sift_r3_file_close,
    sift_r3_file_del, sift_r3_file_get, sift_r3_file_get_batch, sift_r3_file_head,
    sift_rs_tier_file_list, sift_rs_tier_file_put,
};
use crate::f2::storage::tier::obj::{SiftTierObjC, SiftTierPartRefC};
use crate::f2::storage::tier::upload::{CTierObj, CTierReadReq, CTierReadStage};
use crate::host::{
    sift_cache_create_context_in, sift_derived_request_for_base, sift_wal_snapshot_conflict,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
const SIFT_TIER_CACHE_CHUNK: u32 = 65536;
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CTierSrc {
    pub len: u64,
    pub read: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub arg: *mut c_void,
}
sift_pg_base::from_zeros!(CTierSrc);
unsafe extern "C" fn file_put_tramp(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const c_void,
    sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_file_put(be, key, src, sha256_hex, info, tier_err, rc)
        })
    }
}
unsafe extern "C" fn file_list_tramp(
    be: *mut CTierBackend,
    prefix: *const c_char,
    page: *mut CTierListing,
    tier_err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_file_list(be, prefix, page, tier_err, rc)
        })
    }
}
static FILE_OPS: CTierBackendOps = CTierBackendOps {
    put: Some(file_put_tramp),
    head: Some(sift_r3_file_head),
    get: Some(sift_r3_file_get),
    del: Some(sift_r3_file_del),
    list: Some(file_list_tramp),
    close: Some(sift_r3_file_close),
    multipart: None,
    get_batch: Some(sift_r3_file_get_batch),
    async_submit: None,
    async_step: None,
    async_pop: None,
    async_cancel: None,
};
unsafe extern "C" fn pf_slot_cb_cleanup(arg: *mut c_void) {
    unsafe {
        let slot = arg.cast::<*mut crate::f2::storage::tier::prefetch::RustTierPrefetch>();
        if !(*slot).is_null() {
            crate::f2::storage::tier::prefetch::sift_tier_pf_close(*slot);
            *slot = ptr::null_mut();
        }
    }
}
unsafe extern "C" {
    fn pg_strong_random(buf: *mut c_void, len: usize) -> bool;
}
#[inline]
pub(crate) fn sift_r3_tier_file_ops() -> *const c_void {
    (&raw const FILE_OPS).cast()
}
#[inline]
pub(crate) unsafe fn sift_r3_tier_src_len(src: *const c_void) -> u64 {
    unsafe { (*src.cast::<CTierSrc>()).len }
}
pub(crate) unsafe fn sift_r3_tier_src_read_try(
    src: *const c_void,
    off: u64,
    n: u64,
    dst: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st_int = sift_f2_pg_check_interrupts_try(err);
        sift_pg_base::try_status!(st_int);
        pg_try_into_err(err, move || {
            let s = &*src.cast::<CTierSrc>();
            if let Some(read) = s.read {
                read(s.arg, off, n, dst);
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_tier_pf_register_cb(
    owner_cx: *mut sift_abi::HostMemCtx,
    pf_slot: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::col_delta::sift_host_mcxt_register_cb(
            owner_cx,
            pf_slot_cb_cleanup,
            pf_slot.cast(),
            err,
        )
    }
}
pub(crate) unsafe fn sift_r3_tier_host_pf_open_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    out_pf: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_pf = ptr::null_mut();
        pg_try_into_err(err, move || {
            *out_pf = crate::f2::storage::tier::build_anchor::sift_tier_host_pf_open(rel, remote);
        })
    }
}
pub(crate) unsafe fn sift_r3_tier_obj_digest_try(
    obj: *mut CTierObj,
    crc: *mut u32,
    sha: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            crate::f2::storage::tier::obj::sift_tier_obj_digest(
                obj.cast::<SiftTierObjC>(),
                crc,
                sha,
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_be_has_get_batch(be: *const CTierBackend) -> bool {
    unsafe {
        !be.is_null()
            && !(*be).ops.is_null()
            && (*(*be).ops.cast::<CTierBackendOps>()).get_batch.is_some()
    }
}
pub(crate) unsafe fn sift_r3_be_head_try(
    be: *mut CTierBackend,
    key: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).head {
                *rc_out = f(be, key, info, tier_err);
            }
        })
    }
}
pub(crate) struct SiftR3BeGetTryArgs<'a0> {
    pub(crate) be: *mut CTierBackend,
    pub(crate) key: *const c_char,
    pub(crate) off: u64,
    pub(crate) len: u64,
    pub(crate) dst: *mut c_void,
    pub(crate) tier_err: *mut SiftTierErrC,
    pub(crate) rc_out: *mut c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_be_get_try(
    SiftR3BeGetTryArgs {
        be,
        key,
        off,
        len,
        dst,
        tier_err,
        rc_out,
        err,
    }: SiftR3BeGetTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).get {
                *rc_out = f(be, key, off, len, dst, tier_err);
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_be_get_batch_try(
    be: *mut CTierBackend,
    gets: *const CTierRangeGet,
    n: c_int,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).get_batch {
                *rc_out = f(be, gets, n, tier_err);
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_be_del_try(
    be: *mut CTierBackend,
    key: *const c_char,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).del {
                *rc_out = f(be, key, tier_err);
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_be_list_try(
    be: *mut CTierBackend,
    prefix: *const c_char,
    page: *mut CTierListing,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).list {
                *rc_out = f(be, prefix, page, tier_err);
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_be_put_empty_try(
    be: *mut CTierBackend,
    key: *const c_char,
    sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            let empty: CTierSrc = FromZeros::new_zeroed();
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).put {
                *rc_out = f(
                    be,
                    key,
                    (&raw const empty).cast(),
                    sha256_hex,
                    info,
                    tier_err,
                );
            }
        })
    }
}
pub(crate) struct SiftR3BeUploadTryArgs<'a0> {
    pub(crate) be: *mut CTierBackend,
    pub(crate) key: *const c_char,
    pub(crate) obj: *mut CTierObj,
    pub(crate) use_multipart: bool,
    pub(crate) sha_hex: *const c_char,
    pub(crate) crc: *mut u32,
    pub(crate) sha: *mut u8,
    pub(crate) info: *mut CTierObjInfo,
    pub(crate) tier_err: *mut SiftTierErrC,
    pub(crate) rc_out: *mut c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_be_upload_try(
    SiftR3BeUploadTryArgs {
        be,
        key,
        obj,
        use_multipart,
        sha_hex,
        crc,
        sha,
        info,
        tier_err,
        rc_out,
        err,
    }: SiftR3BeUploadTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            let src_p = (&raw const (*obj.cast::<SiftTierObjC>()).src).cast::<CTierSrc>();
            let ops = &*(*be).ops.cast::<CTierBackendOps>();
            if use_multipart {
                if let Some(f) = ops.multipart {
                    *rc_out = f(be, key, src_p.cast(), crc, sha, info, tier_err);
                }
            } else if let Some(f) = ops.put {
                *rc_out = f(be, key, src_p.cast(), sha_hex, info, tier_err);
            }
        })
    }
}
pub(crate) struct SiftR3CacheReadStagedTryArgs<'a0> {
    pub(crate) cache: *mut c_void,
    pub(crate) be: *mut CTierBackend,
    pub(crate) key: *const c_char,
    pub(crate) rref: *const SiftTierPartRefC,
    pub(crate) off: u64,
    pub(crate) len: u64,
    pub(crate) dst: *mut c_void,
    pub(crate) stage: *mut CTierReadStage,
    pub(crate) tier_err: *mut SiftTierErrC,
    pub(crate) rc_out: *mut c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_cache_read_staged_try(
    SiftR3CacheReadStagedTryArgs {
        cache,
        be,
        key,
        rref,
        off,
        len,
        dst,
        stage,
        tier_err,
        rc_out,
        err,
    }: SiftR3CacheReadStagedTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        pg_try_into_err(err, move || {
            *rc_out = crate::f2::storage::tier::cache_api::sift_tier_cache_read_staged(
                cache.cast::<CSiftTierCache>(),
                be,
                key,
                rref,
                off,
                len,
                dst,
                stage,
                tier_err,
            );
        })
    }
}
pub(crate) struct SiftR3CacheReadBatchStagedTryArgs<'a0> {
    pub(crate) cache: *mut c_void,
    pub(crate) be: *mut CTierBackend,
    pub(crate) key: *const c_char,
    pub(crate) rref: *const SiftTierPartRefC,
    pub(crate) reqs: *const CTierReadReq,
    pub(crate) nreqs: c_int,
    pub(crate) stage: *mut CTierReadStage,
    pub(crate) tier_err: *mut SiftTierErrC,
    pub(crate) rc_out: *mut c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_cache_read_batch_staged_try(
    SiftR3CacheReadBatchStagedTryArgs {
        cache,
        be,
        key,
        rref,
        reqs,
        nreqs,
        stage,
        tier_err,
        rc_out,
        err,
    }: SiftR3CacheReadBatchStagedTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        sift_f2st_phase_visit(4);
        pg_try_into_err(err, move || {
            *rc_out = crate::f2::storage::tier::cache_api::sift_tier_cache_read_batch_staged(
                cache.cast::<CSiftTierCache>(),
                be,
                key,
                rref,
                reqs,
                nreqs,
                stage,
                tier_err,
            );
        })
    }
}
pub(crate) struct SiftR3PfReadTryArgs<'a0> {
    pub(crate) pf: *mut c_void,
    pub(crate) off: u64,
    pub(crate) len: u64,
    pub(crate) dst: *mut c_void,
    pub(crate) handled: *mut bool,
    pub(crate) tier_err: *mut SiftTierErrC,
    pub(crate) rc_out: *mut c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_pf_read_try(
    SiftR3PfReadTryArgs {
        pf,
        off,
        len,
        dst,
        handled,
        tier_err,
        rc_out,
        err,
    }: SiftR3PfReadTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        *handled = false;
        pg_try_into_err(err, move || {
            *rc_out = crate::f2::storage::tier::remote_api::sift_tier_pf_read(
                pf.cast(),
                off,
                len,
                dst,
                handled,
                tier_err,
            );
        })
    }
}
pub(crate) fn dispatch_tier_op(op: c_int, a: &mut CTierPgOp) -> Result<(), SiftError> {
    unsafe {
        match op {
            1..=5 | 7 | 8 | 10 | 22 | 24 | 25 | 27 => tier_op_c(op, a),
            11 if a.n0 != 0 && a.n0 != 1 => tier_op_c(op, a),
            6 => {
                let parent = a.p1;
                a.p0 = pg_try(move || {
                    sift_cache_create_context_in(parent.cast(), c"sift cache tier policy".as_ptr())
                })?
                .cast();
                Ok(())
            }
            26 => {
                let mut v = 0u64;
                let vp = &raw mut v;
                a.b0 = pg_try(move || pg_strong_random(vp.cast(), 8))?;
                a.u0 = v;
                Ok(())
            }
            23 => {
                let rel = a.rel;
                a.b0 = pg_try(move || crate::host::sift_tbl_check_publication(rel))?;
                Ok(())
            }
            _ => dispatch_tier_op_rs(op, a),
        }
    }
}
fn dispatch_tier_op_rs(op: c_int, a: &mut CTierPgOp) -> Result<(), SiftError> {
    let ap: *mut CTierPgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match op {
                9 => {
                    let meta = sift_col_meta_read(a.rel);
                    a.u0 = u64::from(meta.ntier_parts);
                    a.u1 = meta.tier_dir_gen;
                    a.u2 = meta.common.ro_compat_flags;
                    a.i0 = meta.common.compat_flags as i64;
                    if a.n0 == 1 {
                        a.p0 = crate::f2::manifest::mf::rt_parts::sift_manifest_read_tier(
                            a.rel, &meta, &mut a.n1,
                        )
                        .cast();
                    } else if a.n0 == 2 {
                        a.u0 = a.i1 as u64;
                        a.b0 = crate::f2::manifest::mf::rt_parts::sift_manifest_find_tier(
                            a.rel,
                            &meta,
                            a.u0,
                            a.p0.cast(),
                            a.p1.cast(),
                        );
                    } else if a.n0 == 3 {
                        a.n1 = crate::f2::manifest::mf::rt_parts::sift_manifest_find_tier_batch(
                            a.rel,
                            &meta,
                            a.p0.cast(),
                            a.n1,
                            a.p1.cast(),
                            a.p2.cast(),
                            ptr::null_mut(),
                        );
                    }
                }
                11 => {
                    if a.n0 == 0 {
                        crate::f2::storage::tier::build_anchor::sift_tier_lock_part(a.rel, a.u0);
                    } else {
                        a.b0 = crate::f2::storage::tier::build_anchor::sift_tier_lock_compaction(
                            a.rel, a.u0,
                        );
                    }
                }
                12 => {
                    let anc = if ((*a.e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                        crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(
                            a.rel,
                            a.e.cast(),
                        )
                    } else {
                        FromZeros::new_zeroed()
                    };
                    a.b0 = crate::f2::storage::compact::core::sift_drop_time_dirty(
                        (&raw const anc).cast(),
                        a.n0,
                    );
                }
                13 => {
                    let mut rel_ext = ptr::null_mut();
                    let mut nrel =
                        crate::f2::storage::tier::build_anchor::sift_tier_release_extents(
                            crate::f2::storage::tier::build_anchor::SiftTierReleaseExtentsArgs {
                                p_0: a.rel,
                                p_1: (*a.e).part_id,
                                p_2: a.p0,
                                p_3: a.n0,
                                p_4: a.p1.cast(),
                                p_5: a.n1,
                                p_6: a.b0,
                                p_7: &mut rel_ext,
                            },
                        );
                    if a.b0 && a.n1 > 0 {
                        nrel =
                            crate::f2::storage::compact::runner::drop_api::sift_drop_wide_extents(crate::f2::storage::compact::runner::drop_api::SiftDropWideExtentsArgs { rel: a.rel, store: a.store, part_id: (*a.e).part_id as u32, parts: a.p0.cast(), np: a.n0, gens: a.p1.cast(), ngens: a.n1, release: &mut rel_ext, nrelease: nrel });
                    }
                    a.p2 = rel_ext.cast();
                    a.n2 = nrel;
                }
                14 => {
                    crate::f2::storage::compact::runner::drop_api::sift_drop_clear_vm(
                        a.rel,
                        a.p0.cast(),
                        a.n0,
                        a.p1.cast(),
                        a.n1,
                    );
                    let _ = sift_wal_snapshot_conflict(
                        a.rel,
                        INVALID_BLOCK_NUMBER,
                        sift_f2_pg_next_full_xid(),
                    );
                }
                15 => {
                    let ed = CSiftManifestEdit {
                        part_id: a.u0,
                        key_lo: a.p0.cast(),
                        drop_gens: a.p1.cast(),
                        ndrop: a.n0,
                        update_parts: a.p2.cast(),
                        nupdate: a.n1,
                        set_tier: if a.b0 { a.p3.cast() } else { ptr::null() },
                        nset_tier: if a.b0 { a.n2 } else { 0 },
                        drop_tier_gens: if a.b1 { a.p3.cast() } else { ptr::null() },
                        ndrop_tier: if a.b1 { a.n2 } else { 0 },
                        release: a.s0.cast(),
                        nrelease: a.i0 as i32,
                        ..Default::default()
                    };
                    let _ = crate::f2::manifest::mf::rt_write::sift_manifest_commit(a.rel, &ed);
                    if a.b2 {
                        sift_derived_request_for_base(a.rel.cast());
                    }
                }
                16 => {
                    let mut res: CSiftCompactResult = FromZeros::new_zeroed();
                    let cut = CSiftCompactCut {
                        slot: a.n1,
                        at: a.i0,
                        ..FromZeros::new_zeroed()
                    };
                    let _ = crate::f2::storage::compact::runner::compact_api::sift_partition_compact_opts(
                        a.rel,
                        (*a.e).part_id,
                        (*a.e).key_lo.as_ptr(),
                        a.p0.cast(),
                        a.n0,
                        &raw const (*a.store).spec,
                        cut,
                        a.u0,
                        SIFT_COMPACT_TRY_JOIN,
                        false,
                        a.b0,
                        false,
                        &mut res,
                    );
                }
                17 => {
                    a.p0 = crate::f2::storage::part::base::api::sift_part_open_desc(
                        a.rel,
                        a.d.cast(),
                        (*a.e).part_id as u32,
                    )
                    .cast();
                }
                18 => {
                    a.b0 = crate::f2::storage::root::trampolines::sift_f2_exc_has_wide_blob(
                        a.rel, a.part,
                    );
                }
                19 => {
                    a.b0 = part_has_col_delta(a.rel, a.e);
                }
                20 => {
                    a.b0 = crate::host::sift_tbl_decoded(a.rel);
                }
                21 => {
                    a.p0 = crate::f2::storage::store::sift_f2_store_open(a.rel).cast();
                }
                28 => {
                    crate::f2::storage::tier::io::sift_tier_list_close(a.p0.cast(), a.p1.cast());
                }
                29 => {
                    a.p0 = crate::f2::storage::tier::cache_api::sift_tier_cache_open_ext(
                        a.s0,
                        a.u0,
                        SIFT_TIER_CACHE_CHUNK,
                        a.b0,
                        a.p1.cast(),
                    )
                    .cast();
                }
                30 => {
                    crate::f2::storage::tier::cache_api::sift_tier_cache_close(a.p0.cast());
                }
                _ => {}
            }
        })
    }
}
