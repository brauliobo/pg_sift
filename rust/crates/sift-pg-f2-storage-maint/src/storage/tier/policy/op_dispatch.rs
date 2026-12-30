use super::{CTierPgOp, tier_op_c};
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::storage::abi::consts::SIFT_COMPACT_TRY_JOIN;
use crate::f2::storage::abi::structs::CSiftCompactCut;
use crate::f2::storage::abi::{
    SIFT_PARTENTRY_HAS_COL_DELTA, sift_f2_pg_next_full_xid, sift_f2st_phase_visit,
};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::pg_try::{part_has_col_delta, pg_try};
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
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
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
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
            sift_rs_tier_file_put(be, key, src.cast(), sha256_hex, info, tier_err, rc)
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
    fn pg_strong_random(buf: *mut u8, len: usize) -> bool;
}
#[inline]
pub(crate) fn sift_r3_tier_file_ops() -> *const c_void {
    (&raw const FILE_OPS).cast()
}
#[inline]
pub(crate) unsafe fn sift_r3_tier_src_len(src: *const CTierSrc) -> u64 {
    unsafe { (&*src).len }
}
pub(crate) unsafe fn sift_r3_tier_src_read_try(
    src: *const CTierSrc,
    off: u64,
    n: u64,
    dst: *mut u8,
) -> Result<(), SiftError> {
    sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try())?;
    unsafe {
        pg_try(move || {
            let s = &*src;
            if let Some(read) = s.read {
                read(s.arg, off, n, dst.cast());
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_tier_pf_register_cb(
    owner_cx: *mut sift_abi::HostMemCtx,
    pf_slot: *mut *mut c_void,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::f2::storage::col_delta::sift_host_mcxt_register_cb(
            owner_cx,
            pf_slot_cb_cleanup,
            pf_slot.cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_r3_tier_host_pf_open_try(
    rel: *mut HostRel,
    remote: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::tier::build_anchor::sift_tier_host_pf_open(rel, remote.cast())
                .cast()
        })
    }
}
pub(crate) unsafe fn sift_r3_tier_obj_digest_try(
    obj: *mut CTierObj,
    crc: *mut u32,
    sha: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::tier::obj::sift_tier_obj_digest(
                obj.cast::<SiftTierObjC>(),
                crc,
                sha,
            );
        })
    }
}
#[inline]
unsafe fn be_ops(be: *const CTierBackend) -> &'static CTierBackendOps {
    unsafe {
        let be_ref = &*be;
        &*be_ref.ops.cast::<CTierBackendOps>()
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_be_has_get_batch(be: *const CTierBackend) -> bool {
    unsafe { !be.is_null() && !(&*be).ops.is_null() && be_ops(be).get_batch.is_some() }
}
pub(crate) unsafe fn sift_r3_be_head_try(
    be: *mut CTierBackend,
    key: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || match be_ops(be).head {
            Some(f) => f(be, key, info, tier_err),
            None => SIFT_TIER_OK,
        })
    }
}
pub(crate) unsafe fn sift_r3_be_get_try(
    be: *mut CTierBackend,
    key: *const c_char,
    off: u64,
    len: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || match be_ops(be).get {
            Some(f) => f(be, key, off, len, dst.cast(), tier_err),
            None => SIFT_TIER_OK,
        })
    }
}
pub(crate) unsafe fn sift_r3_be_get_batch_try(
    be: *mut CTierBackend,
    gets: *const CTierRangeGet,
    n: c_int,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || match be_ops(be).get_batch {
            Some(f) => f(be, gets, n, tier_err),
            None => SIFT_TIER_OK,
        })
    }
}
pub(crate) unsafe fn sift_r3_be_del_try(
    be: *mut CTierBackend,
    key: *const c_char,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || match be_ops(be).del {
            Some(f) => f(be, key, tier_err),
            None => SIFT_TIER_OK,
        })
    }
}
pub(crate) unsafe fn sift_r3_be_list_try(
    be: *mut CTierBackend,
    prefix: *const c_char,
    page: *mut CTierListing,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || match be_ops(be).list {
            Some(f) => f(be, prefix, page, tier_err),
            None => SIFT_TIER_OK,
        })
    }
}
pub(crate) unsafe fn sift_r3_be_put_empty_try(
    be: *mut CTierBackend,
    key: *const c_char,
    sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            let empty: CTierSrc = sift_pg_base::zero::FromZeros::new_zeroed();
            match be_ops(be).put {
                Some(f) => f(
                    be,
                    key,
                    (&raw const empty).cast(),
                    sha256_hex,
                    info,
                    tier_err,
                ),
                None => SIFT_TIER_OK,
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_be_upload_try(
    be: *mut CTierBackend,
    key: *const c_char,
    obj: *mut CTierObj,
    use_multipart: bool,
    sha_hex: *const c_char,
    crc: *mut u32,
    sha: *mut u8,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            let obj_ref = &*obj.cast::<SiftTierObjC>();
            let src_p = (&raw const obj_ref.src).cast::<CTierSrc>();
            let ops = be_ops(be);
            if use_multipart {
                ops.multipart.map_or(SIFT_TIER_OK, |f| {
                    f(be, key, src_p.cast(), crc, sha, info, tier_err)
                })
            } else {
                ops.put.map_or(SIFT_TIER_OK, |f| {
                    f(be, key, src_p.cast(), sha_hex, info, tier_err)
                })
            }
        })
    }
}
pub(crate) unsafe fn sift_r3_cache_read_staged_try(
    cache: *mut CSiftTierCache,
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    dst: *mut u8,
    stage: *mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::tier::cache_api::sift_tier_cache_read_staged(
                cache,
                be,
                key,
                rref,
                off,
                len,
                dst.cast(),
                stage,
                tier_err,
            )
        })
    }
}
pub(crate) unsafe fn sift_r3_cache_read_batch_staged_try(
    cache: *mut CSiftTierCache,
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    reqs: *const CTierReadReq,
    nreqs: c_int,
    stage: *mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        sift_f2st_phase_visit(4);
        pg_try(move || {
            crate::f2::storage::tier::cache_api::sift_tier_cache_read_batch_staged(
                cache, be, key, rref, reqs, nreqs, stage, tier_err,
            )
        })
    }
}
pub(crate) unsafe fn sift_r3_pf_read_try(
    pf: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    handled: *mut bool,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        *handled = false;
        pg_try(move || {
            crate::f2::storage::tier::remote_api::sift_tier_pf_read(
                pf.cast(),
                off,
                len,
                dst,
                handled,
                tier_err,
            )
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
            9 => super::tier_op_manifest_refs(a),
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
                    let e_ref = &*a.e;
                    let anc = if (e_ref.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                        crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(
                            a.rel,
                            a.e.cast(),
                        )
                    } else {
                        sift_pg_base::zero::FromZeros::new_zeroed()
                    };
                    a.b0 = crate::f2::storage::compact::core::sift_drop_time_dirty(
                        (&raw const anc).cast(),
                        a.n0,
                    );
                }
                13 => {
                    let part_id = (&*a.e).part_id;
                    let mut rel_ext = ptr::null_mut();
                    let mut nrel =
                        crate::f2::storage::tier::build_anchor::sift_tier_release_extents(
                            a.rel,
                            part_id,
                            a.p0,
                            a.n0,
                            a.p1.cast(),
                            a.n1,
                            a.b0,
                            &mut rel_ext,
                        );
                    if a.b0 && a.n1 > 0 {
                        nrel =
                            crate::f2::storage::compact::runner::drop_api::sift_drop_wide_extents(
                                a.rel,
                                a.store,
                                part_id as u32,
                                a.p0.cast(),
                                a.n0,
                                a.p1.cast(),
                                a.n1,
                                &mut rel_ext,
                                nrel,
                            );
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
                        nrelease: a.i0 as c_int,
                        ..Default::default()
                    };
                    let _ = crate::f2::manifest::mf::rt_write::sift_manifest_commit(a.rel, &ed);
                    if a.b2 {
                        sift_derived_request_for_base(a.rel.cast());
                    }
                }
                16 => {
                    let e_ref = &*a.e;
                    let store_ref = &*a.store;
                    let mut res: CSiftCompactResult = sift_pg_base::zero::FromZeros::new_zeroed();
                    let cut = CSiftCompactCut {
                        slot: a.n1,
                        at: a.i0,
                        ..sift_pg_base::zero::FromZeros::new_zeroed()
                    };
                    let _ = crate::f2::storage::compact::runner::compact_api::sift_partition_compact_opts(
                        a.rel,
                        e_ref.part_id,
                        e_ref.key_lo.as_ptr(),
                        a.p0.cast(),
                        a.n0,
                        &raw const store_ref.spec,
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
                    let part_id = (&*a.e).part_id as u32;
                    a.p0 = crate::f2::storage::part::base::api::sift_part_open_desc(
                        a.rel,
                        a.d.cast(),
                        part_id,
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
