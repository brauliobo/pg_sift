//! Rust-side dispatcher for Format 2 tiering ops (9, 11..21, 28..30) and
//! `SiftTierBackend` / cache / prefetch / src `SIFT_HOST_TRY` wrappers,
//! replacing ~400 LOC across `f2_tier_pg.c` and `f2_tier_pg_curl.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_storage::tier::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2_storage::tier_obj::{SiftTierObjC, SiftTierPartRefC};
use crate::f2d_storage_ffi::abi::CExtent;
use crate::f2d_storage_ffi::abi_structs::CSiftCompactCut;
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{
    part_has_col_delta, pg_try, pg_try_into_err,
};
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::r3_f2_pc_ffi::pg_rs_call_out;
use crate::r3_f2_pc_ffi::tier_cache_ffi::CSiftTierCache;
use crate::r3_f2_pc_ffi::tier_io::{
    CTierBackend, CTierListing, CTierObjInfo, CTierRangeGet, sift_r3_file_close, sift_r3_file_del,
    sift_r3_file_get, sift_r3_file_get_batch, sift_r3_file_head, sift_rs_tier_file_list,
    sift_rs_tier_file_put,
};
use crate::r3_f2_pc_ffi::tier_upload::{CTierObj, CTierReadReq, CTierReadStage};

use super::{CTierPgOp, tier_op_c};

const SIFT_PARTENTRY_HAS_COL_DELTA: u32 = 1 << 5;
const SIFT_COMPACT_TRY_JOIN: c_int = 0;
const SIFT_TIER_CACHE_CHUNK: u32 = 65536;

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CTierSrc {
    pub len: u64,
    pub read: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub arg: *mut c_void,
}

#[repr(C)]
struct CTierBackendOps {
    put: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *const CTierSrc,
            *const c_char,
            *mut CTierObjInfo,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    head: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *mut CTierObjInfo,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    get: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            u64,
            u64,
            *mut c_void,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    del: Option<unsafe extern "C" fn(*mut CTierBackend, *const c_char, *mut SiftTierErrC) -> c_int>,
    list: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *mut CTierListing,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    close: Option<unsafe extern "C" fn(*mut CTierBackend)>,
    multipart: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *const CTierSrc,
            *mut u32,
            *mut u8,
            *mut CTierObjInfo,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    get_batch: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const CTierRangeGet,
            c_int,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    async_submit: *const c_void,
    async_step: *const c_void,
    async_pop: *const c_void,
    async_cancel: *const c_void,
}

// SAFETY: `CTierBackendOps` holds only immutable static C function pointers.
unsafe impl Sync for CTierBackendOps {}

unsafe extern "C" fn file_put_tramp(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const CTierSrc,
    sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_file_put(be, key, src.cast(), sha256_hex, info, tier_err, rc, eb)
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
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_file_list(be, prefix, page, tier_err, rc, eb)
        })
    }
}

static R3_FILE_OPS: CTierBackendOps = CTierBackendOps {
    put: Some(file_put_tramp),
    head: Some(sift_r3_file_head),
    get: Some(sift_r3_file_get),
    del: Some(sift_r3_file_del),
    list: Some(file_list_tramp),
    close: Some(sift_r3_file_close),
    multipart: None,
    get_batch: Some(sift_r3_file_get_batch),
    async_submit: ptr::null(),
    async_step: ptr::null(),
    async_pop: ptr::null(),
    async_cancel: ptr::null(),
};

unsafe extern "C" fn pf_slot_cb_cleanup(arg: *mut c_void) {
    // SAFETY: `arg` points to a `SiftTierPrefetch *` slot owned by the memory context.
    unsafe {
        let slot = arg.cast::<*mut crate::r3_f2_pc_ffi::tier_prefetch::RustTierPrefetch>();
        if !(*slot).is_null() {
            crate::r3_f2_pc_ffi::tier_prefetch::sift_tier_pf_close(*slot);
            *slot = ptr::null_mut();
        }
    }
}

unsafe extern "C" {
    fn sift_col_meta_read(rel: *mut c_void) -> sift_f2_manifest::wire::SiftColMetaPageData;
    fn sift_wal_snapshot_conflict(rel: *mut c_void, blk: u32, xid: u64) -> bool;
    fn sift_derived_request_for_base(rel: *mut c_void);
    fn sift_f2_pg_next_full_xid() -> u64;
    fn sift_f2_pg_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_f2st_phase_visit(which: c_int);
    fn sift_cache_create_context_in(parent: *mut c_void, name: *const c_char) -> *mut c_void;
    fn pg_strong_random(buf: *mut c_void, len: usize) -> bool;
}

#[inline]
pub(crate) fn sift_r3_tier_file_ops() -> *const c_void {
    (&raw const R3_FILE_OPS).cast()
}

#[inline]
pub(crate) unsafe fn sift_r3_tier_src_len(src: *const c_void) -> u64 {
    // SAFETY: `src` is a valid `SiftTierSrc`.
    unsafe { (*src.cast::<CTierSrc>()).len }
}

pub(crate) unsafe fn sift_r3_tier_src_read_try(
    src: *const c_void,
    off: u64,
    n: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st_int = unsafe { sift_f2_pg_check_interrupts_try(err) };
    if st_int != SiftStatus::Ok {
        return st_int;
    }
    unsafe {
        pg_try_into_err(err, move || {
            let s = &*src.cast::<CTierSrc>();
            if let Some(read) = s.read {
                read(s.arg, off, n, dst);
            }
        })
    }
}

pub(crate) unsafe fn sift_r3_tier_pf_register_cb(
    owner_cx: *mut c_void,
    pf_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2_storage::col_delta::sift_host_mcxt_register_cb(
            owner_cx.cast(),
            pf_slot_cb_cleanup,
            pf_slot.cast(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_tier_host_pf_open_try(
    rel: *mut c_void,
    remote: *mut c_void,
    out_pf: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_pf = ptr::null_mut() };
    unsafe {
        pg_try_into_err(err, move || {
            *out_pf =
                crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_tier_host_pf_open(rel, remote);
        })
    }
}

pub(crate) unsafe fn sift_r3_tier_obj_digest_try(
    obj: *mut CTierObj,
    crc: *mut u32,
    sha: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            crate::f2_storage::tier_obj::sift_tier_obj_digest(obj.cast::<SiftTierObjC>(), crc, sha);
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_be_has_get_batch(be: *const CTierBackend) -> bool {
    // SAFETY: `be` is null or a valid `CTierBackend`.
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
        pg_try_into_err(err, move || {
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).head {
                *rc_out = f(be, key, info, tier_err);
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_be_get_try(
    be: *mut CTierBackend,
    key: *const c_char,
    off: u64,
    len: u64,
    dst: *mut c_void,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
        pg_try_into_err(err, move || {
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).list {
                *rc_out = f(be, prefix, page, tier_err);
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_be_put_empty_try(
    be: *mut CTierBackend,
    key: *const c_char,
    sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
        pg_try_into_err(err, move || {
            let empty: CTierSrc = zeroed();
            if let Some(f) = (*(*be).ops.cast::<CTierBackendOps>()).put {
                *rc_out = f(be, key, &empty, sha256_hex, info, tier_err);
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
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
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
        pg_try_into_err(err, move || {
            let src_p = (&raw const (*obj.cast::<SiftTierObjC>()).src).cast::<CTierSrc>();
            let ops = &*(*be).ops.cast::<CTierBackendOps>();
            if use_multipart {
                if let Some(f) = ops.multipart {
                    *rc_out = f(be, key, src_p, crc, sha, info, tier_err);
                }
            } else if let Some(f) = ops.put {
                *rc_out = f(be, key, src_p, sha_hex, info, tier_err);
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_cache_read_staged_try(
    cache: *mut c_void,
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    stage: *mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rc_out = SIFT_TIER_OK };
    unsafe {
        pg_try_into_err(err, move || {
            *rc_out = crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_cache_read_staged(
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_cache_read_batch_staged_try(
    cache: *mut c_void,
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    reqs: *const CTierReadReq,
    nreqs: c_int,
    stage: *mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        sift_f2st_phase_visit(4);
        pg_try_into_err(err, move || {
            *rc_out = crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_cache_read_batch_staged(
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_pf_read_try(
    pf: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    handled: *mut bool,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rc_out = SIFT_TIER_OK;
        *handled = false;
        pg_try_into_err(err, move || {
            *rc_out = crate::r3_f2_pc_ffi::tier_remote_api::sift_tier_pf_read(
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
    match op {
        1..=5 | 7 | 8 | 10 | 22 | 24 | 25 | 27 => tier_op_c(op, a),
        11 if a.n0 != 0 && a.n0 != 1 => tier_op_c(op, a),
        6 => {
            let parent = a.p1;
            a.p0 = unsafe {
                pg_try(move || {
                    sift_cache_create_context_in(parent, c"sift cache tier policy".as_ptr())
                })?
            };
            Ok(())
        }
        26 => {
            let mut v = 0u64;
            let vp = &raw mut v;
            a.b0 = unsafe { pg_try(move || pg_strong_random(vp.cast(), 8))? };
            a.u0 = v;
            Ok(())
        }
        23 => {
            let rel = a.rel;
            a.b0 = unsafe {
                pg_try(move || crate::flip4_table_f2::tbl_wal::sift_tbl_check_publication(rel))?
            };
            Ok(())
        }
        _ => dispatch_tier_op_rs(op, a),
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
                        a.p0 = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_tier(
                            a.rel, &meta, &mut a.n1,
                        )
                        .cast();
                    } else if a.n0 == 2 {
                        a.u0 = a.i1 as u64;
                        a.b0 = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_find_tier(
                            a.rel,
                            &meta,
                            a.u0,
                            a.p0.cast(),
                            a.p1.cast(),
                        );
                    } else if a.n0 == 3 {
                        a.n1 = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_find_tier_batch(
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
                        crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_tier_lock_part(
                            a.rel, a.u0,
                        );
                    } else {
                        a.b0 =
                            crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_tier_lock_compaction(
                                a.rel, a.u0,
                            );
                    }
                }
                12 => {
                    let anc = if ((*a.e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                        crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_col_delta(
                            a.rel,
                            a.e.cast(),
                        )
                    } else {
                        zeroed()
                    };
                    a.b0 = crate::f2_derived_compact_ffi::compact::sift_drop_time_dirty(
                        (&raw const anc).cast(),
                        a.n0,
                    );
                }
                13 => {
                    let mut rel_ext: *mut CExtent = ptr::null_mut();
                    let mut nrel =
                        crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_tier_release_extents(
                            a.rel,
                            (*a.e).part_id,
                            a.p0,
                            a.n0,
                            a.p1.cast(),
                            a.n1,
                            a.b0,
                            &mut rel_ext,
                        );
                    if a.b0 && a.n1 > 0 {
                        nrel =
                            crate::f2d_storage_ffi::compact_core_ffi::drop_api::sift_drop_wide_extents(
                                a.rel,
                                a.store,
                                (*a.e).part_id as u32,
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
                    crate::f2d_storage_ffi::compact_core_ffi::drop_api::sift_drop_clear_vm(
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
                    let _ =
                        crate::f2_fsm_manifest_ffi::mf_rt_write::sift_manifest_commit(a.rel, &ed);
                    if a.b2 {
                        sift_derived_request_for_base(a.rel);
                    }
                }
                16 => {
                    let mut res: CSiftCompactResult = zeroed();
                    let cut = CSiftCompactCut {
                        slot: a.n1,
                        at: a.i0,
                        ..zeroed()
                    };
                    let _ = crate::f2d_storage_ffi::compact_core_ffi::compact_api::sift_partition_compact_opts(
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
                    a.p0 = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(
                        a.rel,
                        a.d.cast(),
                        (*a.e).part_id as u32,
                    );
                }
                18 => {
                    a.b0 = crate::f2d_storage_ffi::trampolines_api::sift_f2_exc_has_wide_blob(
                        a.rel,
                        a.part.cast(),
                    );
                }
                19 => {
                    a.b0 = part_has_col_delta(a.rel, a.e);
                }
                20 => {
                    a.b0 = crate::flip4_table_f2::tbl_wal::sift_tbl_decoded(a.rel);
                }
                21 => {
                    a.p0 = crate::f2_storage::store::sift_f2_store_open(a.rel).cast();
                }
                28 => {
                    crate::r3_f2_pc_ffi::tier_io::sift_tier_list_close(a.p0.cast(), a.p1.cast());
                }
                29 => {
                    a.p0 = crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_cache_open_ext(
                        a.s0,
                        a.u0,
                        SIFT_TIER_CACHE_CHUNK,
                        a.b0,
                        a.p1.cast(),
                    )
                    .cast();
                }
                30 => {
                    crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_cache_close(a.p0.cast());
                }
                _ => {}
            }
        })
    }
}
