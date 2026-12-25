//! Thin Rust leaf wrappers backed by `sift_f2s_pg_op_b` and direct `sift-ffi`
//! calls inside `host_try_copy` (`SIFT_HOST_TRY`).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CSiftExtent, CSiftGranuleDesc, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};

use super::super::cfg_structs::{
    CF2Store, CGranuleView, CPartDict, CPreaggPartPrefix, CRowBuf, CScopeMapMeasures, CScopeSpec,
};
use super::super::map_cells::{CSiftGranuleDict, CSiftStrCell};
use super::super::scope_open_rt::CScopeLayoutFull;
use super::super::scope_structs::{CScopeDv, CScopeDvGran, CScopeParts};
use super::super::store_structs::{CManifestRead, CSiftPartMove, CSourcePage};
use super::super::w5a_structs::{CChainStamp, CPlanSnapshot, CTimeStride};
use super::super::w6_structs::{CDerivedLedger, CDerivedLinkHeader, CDerivedRecord, CExtVec};
use super::{F2ScopeArgs, host_try_copy, pg_b, sift_col_meta_read};

/* ---- Direct `host_try_copy` wrappers around Rust-already `sift-ffi` functions ---- */

pub(crate) unsafe fn sift_pg_part_open(
    rel: *mut c_void,
    blk: u32,
    gen_id: u64,
    part_id: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_part_open(
                    rel, blk, gen_id, part_id,
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_part_open_desc(
    rel: *mut c_void,
    d: *const c_void,
    part_id: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(
                    rel,
                    d.cast(),
                    part_id,
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_part_read_sec(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    bytes_out: *mut u64,
    ptr_out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ptr_out = ptr::null_mut();
        *bytes_out = 0;
        host_try_copy(
            || {
                *ptr_out = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section(
                    rel,
                    part.cast(),
                    tag,
                    bytes_out,
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_part_read_sec_bytes(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSiftSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_bytes(
                    rel,
                    part.cast(),
                    sec.cast(),
                    off,
                    len,
                    dst,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_part_blocks(
    part: *const c_void,
    n_out: *mut i32,
    ext_out: *mut *mut CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *n_out = 0;
        *ext_out = ptr::null_mut();
        host_try_copy(
            || {
                *ext_out =
                    crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_blocks(part.cast(), n_out)
                        .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_part_move_tail<M>(
    rel: *mut c_void,
    part: *const c_void,
    cut: u32,
    to: *const c_void,
    nto: i32,
    mv_out: *mut M,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let mv = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_move_tail(
                    rel,
                    part.cast(),
                    cut,
                    to.cast(),
                    nto,
                );
                ptr::copy_nonoverlapping(
                    (&raw const mv).cast::<u8>(),
                    mv_out.cast::<u8>(),
                    core::mem::size_of::<M>(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_part_move_tail_guarded(
    rel: *mut c_void,
    part: *const c_void,
    cut: u32,
    to: *const CSiftExtent,
    nto: i32,
    guard: *mut c_void,
    mv_out: *mut CSiftPartMove,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let mv = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_move_tail_guarded(
                    rel,
                    part.cast(),
                    cut,
                    to.cast(),
                    nto,
                    guard,
                );
                super::pg_copy_val(&mv, mv_out.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_col_meta_tail_apply(
    page: *mut c_void,
    compat_bit: u64,
    mask: u64,
    data: *mut c_void,
    len: usize,
    crc_off: usize,
    crc_from: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_tail_apply(
                    page.cast(),
                    compat_bit,
                    mask,
                    data.cast(),
                    len,
                    crc_off,
                    crc_from,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_col_meta_read_tail(
    index: *mut c_void,
    buf: *mut c_void,
    cap: usize,
    tlen_out: *mut usize,
    meta_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let m = crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_read_tail(
                    index,
                    buf.cast(),
                    cap,
                    tlen_out,
                );
                super::pg_copy_val(&m, meta_out);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_col_meta_upgrade_minor(
    rel: *mut c_void,
    minor: u16,
    compat: u64,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        host_try_copy(
            || {
                crate::f2d_storage_ffi::f2_root_rel_ffi::meta::sift_col_meta_upgrade_minor(
                    rel, minor, compat,
                );
            },
            err,
        )
    };
}

pub(crate) unsafe fn sift_pg_w5b_col_meta_manifest_ver(
    rel: *mut c_void,
    ver_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *ver_out = super::leaves_a::sift_pg_col_meta_manifest_version(rel);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6a_col_meta_ro_compat(
    index: *mut c_void,
    flags_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let m = sift_col_meta_read(index);
                *flags_out = m.common.ro_compat_flags as u32;
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_manifest_read_scopes(
    rel: *mut c_void,
    out: *mut *mut CSiftManifestScopeRef,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        *n_out = 0;
        host_try_copy(
            || {
                let m = sift_col_meta_read(rel);
                *out = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_scopes(
                    rel,
                    (&raw const m).cast(),
                    n_out,
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6b_manifest_read_scopes(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    refs_out: *mut *mut CSiftManifestScopeRef,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *refs_out = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_scopes(
                    rel,
                    meta.cast(),
                    n_out,
                )
                .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_manifest_commit_scopes(
    rel: *mut c_void,
    upd: *mut CSiftManifestScopeRef,
    nupd: i32,
    exp: *const CSiftManifestScopeRef,
    release: *const CSiftExtent,
    nrelease: i32,
    applied_out: *mut bool,
    committed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut app = !applied_out.is_null() && *applied_out;
        let mut com = !committed_out.is_null() && *committed_out;
        let app_p = if applied_out.is_null() {
            ptr::null_mut()
        } else {
            &raw mut app
        };
        let com_p = if committed_out.is_null() {
            ptr::null_mut()
        } else {
            &raw mut com
        };
        let st = host_try_copy(
            || {
                let mut ed: crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit =
                    core::mem::zeroed();
                ed.update_scopes = upd.cast();
                ed.nupdate_scopes = nupd;
                ed.expect_scopes = exp.cast();
                ed.scope_applied = app_p;
                ed.committed = com_p;
                ed.release = release.cast_mut().cast();
                ed.nrelease = nrelease;
                let _ = crate::f2_fsm_manifest_ffi::mf_rt_write::sift_manifest_commit_directory(
                    rel, &mut ed,
                );
            },
            err,
        );
        if !applied_out.is_null() {
            *applied_out = app;
        }
        if !committed_out.is_null() {
            *committed_out = com;
        }
        st
    }
}

pub(crate) unsafe fn sift_pg_w6b_commit_scope_move(
    rel: *mut c_void,
    upd: *const CSiftManifestScopeRef,
    cur: *const CSiftManifestScopeRef,
    freed: *const c_void,
    nfreed: i32,
    applied_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_manifest_commit_scopes(
            rel,
            upd.cast_mut(),
            1,
            cur,
            freed.cast(),
            nfreed,
            applied_out,
            ptr::null_mut(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6b_settled_manifest(
    rel: *mut c_void,
    store: *const c_void,
    out: *mut CManifestRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let sp = &raw const (*(store.cast::<CF2Store>())).spec;
                let r = crate::f2d_storage_ffi::f2_root_dml_ffi::write::sift_f2_settled_manifest(
                    rel,
                    sp.cast(),
                );
                ptr::copy_nonoverlapping(
                    (&raw const r).cast::<u8>(),
                    out.cast::<u8>(),
                    core::mem::size_of::<CManifestRead>(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6b_try_settled_manifest(
    rel: *mut c_void,
    store: *const c_void,
    budget: u64,
    out: *mut CManifestRead,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let sp = &raw const (*(store.cast::<CF2Store>())).spec;
                *ok_out =
                    crate::f2d_storage_ffi::f2_root_dml_ffi::write::sift_f2_try_settled_manifest(
                        rel,
                        sp.cast(),
                        budget,
                        out.cast(),
                    );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_fsm_release(
    rel: *mut c_void,
    ext: *const CSiftExtent,
    n: i32,
    horizon_u64: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_release(
                    rel,
                    ext.cast(),
                    n,
                    horizon_u64,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_fsm_alloc_below(
    rel: *mut c_void,
    want: u64,
    cut: u32,
    out: *mut CSiftExtent,
    max_pieces: i32,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *n_out = 0;
        host_try_copy(
            || {
                *n_out = crate::f2_fsm_manifest_ffi::fsm_rt_core::sift_fsm_alloc_below(
                    rel,
                    want,
                    cut,
                    false,
                    out.cast(),
                    max_pieces,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_fsm_move_meta_below(
    rel: *mut c_void,
    cut: u32,
    nmeta: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out =
                    crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_move_meta_below(rel, cut, nmeta);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6b_fsm_reclaim(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let _ = crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_reclaim(rel);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_tail_write_below_cut(
    rel: *mut c_void,
    need: u64,
    cut: u32,
    guard: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let _ = crate::f2d_storage_ffi::f2_tail_ffi::sift_tail_write_below_cut(
                    rel, need, cut, guard, cb, arg,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_uncommitted_track_extents(
    guard: *mut c_void,
    ext: *const CSiftExtent,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_uncommitted_guard_track_extents(
                    guard.cast(),
                    ext.cast(),
                    n,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_uncommitted_track_part(
    build: *mut c_void,
    d: *const c_void,
    part_id: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = build;
    a.p[1] = d.cast_mut();
    a.u[1] = part_id;
    a.u[2] = 1;
    unsafe { pg_b(31, &mut a, err) }
}

pub(crate) unsafe fn sift_pg_uncommitted_track_part_guard(
    guard: *mut c_void,
    d: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = guard;
    a.p[1] = d.cast_mut();
    unsafe { pg_b(31, &mut a, err) }
}

pub(crate) unsafe fn sift_pg_derived_append(
    build: *mut c_void,
    rec: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2c_preagg_derived_ffi::derived_ledger_api::sift_derived_append(
                    build.cast(),
                    rec.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_derived_move_idle_tail<L>(
    ix: *mut c_void,
    prev: *const L,
    guard: *mut c_void,
    sg: u64,
    moved_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *moved_out = false;
        host_try_copy(
            || {
                *moved_out =
                    crate::f2c_preagg_derived_ffi::derived_maint_api::tail::sift_derived_move_idle_tail(
                        ix,
                        prev.cast(),
                        guard,
                        sg,
                    );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_derived_tail_cut<L>(
    ix: *mut c_void,
    prev: *const L,
    hw: u32,
    cut_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out =
                    crate::f2c_preagg_derived_ffi::derived_maint_api::tail::sift_derived_tail_cut(
                        ix,
                        prev.cast(),
                        hw,
                        cut_out,
                    );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_derived_get<L, R>(
    l: *const L,
    idx: i32,
    out: *mut R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let _ = crate::f2c_preagg_derived_ffi::derived_ledger_api::sift_derived_get(
                    l.cast(),
                    idx,
                    out.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_derived_tail_take_extents(
    to: *const CSiftExtent,
    nto: i32,
    ta: *mut i32,
    tu: *mut u32,
    need: u64,
    out: *mut *mut CSiftExtent,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        *n_out = 0;
        host_try_copy(
            || {
                *out =
                    crate::f2c_preagg_derived_ffi::derived_maint_api::tail::sift_derived_tail_take_extents(
                        to.cast(),
                        nto,
                        ta,
                        tu,
                        need,
                        n_out,
                    )
                    .cast();
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_derived_ledger_account_part<L, R>(
    l: *mut L,
    r: *const R,
    add: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2c_preagg_derived_ffi::derived_ledger_api::sift_derived_ledger_account_part(
                    l.cast(),
                    r.cast(),
                    add,
                );
            },
            err,
        )
    }
}

#[allow(unused_imports)]
pub(crate) use super::leaves_b_2::*;
#[allow(unused_imports)]
pub(crate) use super::leaves_b_3::*;
#[allow(unused_imports)]
pub(crate) use super::leaves_b_4::*;
