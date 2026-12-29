use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::pg::{host_try_copy, sift_col_meta_read};
use crate::scope::store::types::{CManifestRead, CSiftPartMove};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::SiftColMetaPageData;
/* ---- Direct `host_try_copy` wrappers around Rust-already `sift-ffi` functions ---- */
pub(crate) unsafe fn sift_pg_part_open(
    rel: *mut HostRel,
    blk: u32,
    gen_id: u64,
    part_id: u32,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::host::sift_part_open(rel, blk, gen_id, part_id)
        })
    })
}
pub(crate) unsafe fn sift_pg_part_open_desc(
    rel: *mut HostRel,
    d: *const c_void,
    part_id: u32,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::host::sift_part_open_desc(rel, d.cast(), part_id)
        })
    })
}
pub(crate) unsafe fn sift_pg_part_read_sec(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    bytes_out: *mut u64,
    ptr_out: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ptr_out = ptr::null_mut();
        *bytes_out = 0;
        host_try_copy(err, || {
            *ptr_out = crate::host::sift_part_read_section(rel, part, tag, bytes_out).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_part_read_sec_bytes(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSiftSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::host::sift_part_read_section_bytes(rel, part, sec.cast(), off, len, dst.cast());
        })
    })
}
pub(crate) unsafe fn sift_pg_part_blocks(
    part: *const sift_pg_col::host::types::CSiftPart,
    n_out: &mut i32,
    ext_out: &mut *mut CSiftExtent,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *n_out = 0;
        *ext_out = ptr::null_mut();
        host_try_copy(err, || {
            *ext_out = crate::host::sift_part_blocks(part, n_out)
        })
    })
}
pub(crate) unsafe fn sift_pg_part_move_tail<M>(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const c_void,
    nto: i32,
    mv_out: *mut M,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let mv = crate::host::sift_part_move_tail(rel, part, cut, to.cast(), nto);
            ptr::copy_nonoverlapping(
                (&raw const mv).cast::<u8>(),
                mv_out.cast::<u8>(),
                core::mem::size_of::<M>(),
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_part_move_tail_guarded(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const CSiftExtent,
    nto: i32,
    guard: *mut sift_abi::HostBuildGuard,
    mv_out: *mut CSiftPartMove,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let mv = crate::host::sift_part_move_tail_guarded(rel, part, cut, to, nto, guard);
            crate::scope::store::pg::pg_copy_val(&mv, mv_out.cast());
        })
    })
}
pub(crate) unsafe fn sift_pg_col_meta_tail_apply(
    page: *mut u8,
    compat_bit: u64,
    mask: u64,
    data: *mut u8,
    len: usize,
    crc_off: usize,
    crc_from: usize,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::host::sift_col_meta_tail_apply(
                page.cast(),
                compat_bit,
                mask,
                data.cast(),
                len,
                crc_off,
                crc_from,
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_col_meta_read_tail(
    index: *mut HostRel,
    buf: *mut u8,
    cap: usize,
    tlen_out: &mut usize,
    meta_out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let m = crate::host::sift_col_meta_read_tail(index, buf.cast(), cap, tlen_out);
            super::pg_copy_val(&m, meta_out.cast());
        })
    })
}
pub(crate) unsafe fn sift_pg_col_meta_upgrade_minor(
    rel: *mut HostRel,
    minor: u16,
    compat: u64,
    err: &mut SiftErrBuf,
) {
    let _ = unsafe {
        host_try_copy(err, || {
            crate::host::sift_col_meta_upgrade_minor(rel, minor, compat);
        })
    };
}
pub(crate) unsafe fn sift_pg_w5b_col_meta_manifest_ver(
    rel: *mut HostRel,
    ver_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *ver_out = crate::scope::store::pg::phase_stats::sift_pg_col_meta_manifest_version(rel)
        })
    })
}
pub(crate) unsafe fn sift_pg_w6a_col_meta_ro_compat(
    index: *mut HostRel,
    flags_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let m = sift_col_meta_read(index);
            *flags_out = m.common.ro_compat_flags as u32;
        })
    })
}
pub(crate) unsafe fn sift_pg_manifest_read_scopes(
    rel: *mut HostRel,
    out: &mut *mut CSiftManifestScopeRef,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null_mut();
        *n_out = 0;
        host_try_copy(err, || {
            let m = sift_col_meta_read(rel);
            *out = crate::host::sift_manifest_read_scopes(rel, &raw const m, n_out).cast();
        })
    })
}
pub(crate) unsafe fn sift_pg_w6b_manifest_read_scopes(
    rel: *mut HostRel,
    meta: &SiftColMetaPageData,
    refs_out: &mut *mut CSiftManifestScopeRef,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *refs_out = crate::host::sift_manifest_read_scopes(rel, meta, n_out).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_manifest_commit_scopes(
    rel: *mut HostRel,
    upd: *mut CSiftManifestScopeRef,
    nupd: i32,
    exp: *const CSiftManifestScopeRef,
    release: *const CSiftExtent,
    nrelease: i32,
    applied_out: *mut bool,
    committed_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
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
        let st = host_try_copy(err, || {
            let mut ed: crate::shared::CSiftManifestEdit = core::mem::zeroed();
            ed.update_scopes = upd.cast();
            ed.nupdate_scopes = nupd;
            ed.expect_scopes = exp.cast();
            ed.scope_applied = app_p;
            ed.committed = com_p;
            ed.release = release.cast_mut();
            ed.nrelease = nrelease;
            let _ = crate::host::sift_manifest_commit_directory(rel, &mut ed);
        });
        sift_pg_base::guard::write_opt(applied_out, app);
        sift_pg_base::guard::write_opt(committed_out, com);
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_commit_scope_move(
    rel: *mut HostRel,
    upd: *const CSiftManifestScopeRef,
    cur: &CSiftManifestScopeRef,
    freed: *const c_void,
    nfreed: i32,
    applied_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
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
        )
    }
}
pub(crate) unsafe fn sift_pg_w6b_settled_manifest(
    rel: *mut HostRel,
    store: *const CF2Store,
    out: *mut CManifestRead,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let sp = &raw const (*(store)).spec;
            let r = crate::host::sift_f2_settled_manifest(rel, sp.cast());
            ptr::copy_nonoverlapping(
                (&raw const r).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CManifestRead>(),
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_w6b_try_settled_manifest(
    rel: *mut HostRel,
    store: *const CF2Store,
    budget: u64,
    out: *mut CManifestRead,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let sp = &raw const (*(store)).spec;
            *ok_out = crate::host::sift_f2_try_settled_manifest(rel, sp.cast(), budget, out.cast());
        })
    })
}
pub(crate) unsafe fn sift_pg_fsm_release(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    n: i32,
    horizon_u64: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::host::sift_fsm_release(rel, ext, n, horizon_u64);
        })
    })
}
pub(crate) unsafe fn sift_pg_fsm_alloc_below(
    rel: *mut HostRel,
    want: u64,
    cut: u32,
    out: *mut CSiftExtent,
    max_pieces: i32,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *n_out = 0;
        host_try_copy(err, || {
            *n_out = crate::host::sift_fsm_alloc_below(rel, want, cut, false, out, max_pieces)
        })
    })
}
pub(crate) unsafe fn sift_pg_fsm_move_meta_below(
    rel: *mut HostRel,
    cut: u32,
    nmeta: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::host::sift_fsm_move_meta_below(rel, cut, nmeta)
        })
    })
}
pub(crate) unsafe fn sift_pg_w6b_fsm_reclaim(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let _ = crate::host::sift_fsm_reclaim(rel);
        })
    })
}
pub(crate) unsafe fn sift_pg_tail_write_below_cut(
    rel: *mut HostRel,
    need: u64,
    cut: u32,
    guard: *mut sift_abi::HostBuildGuard,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let _ = crate::host::sift_tail_write_below_cut(rel, need, cut, guard.cast(), cb, arg);
        })
    })
}
pub(crate) unsafe fn sift_pg_uncommitted_track_extents(
    guard: *mut sift_abi::HostBuildGuard,
    ext: *const CSiftExtent,
    n: i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::host::sift_uncommitted_guard_track_extents(guard.cast(), ext, n);
        })
    })
}
pub(crate) unsafe fn sift_pg_uncommitted_track_part(
    build: *mut sift_abi::HostBuildGuard,
    d: *const c_void,
    part_id: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_uncommitted_guard_track_part(
            build,
            d.cast_mut().cast(),
            part_id,
            1,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_uncommitted_track_part_guard(
    guard: *mut sift_abi::HostBuildGuard,
    d: *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_uncommitted_guard_track_part(
            guard,
            d.cast_mut().cast(),
            0,
            0,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_derived_append(
    build: *mut c_void,
    rec: *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::f2::preagg::derived_ledger_api::sift_derived_append(build, rec.cast());
        })
    })
}
fn host_try_bool(out: &mut bool, f: impl FnOnce() -> bool) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        *out = false;
        unsafe { host_try_copy(err, || *out = f()) }
    })
}
pub(crate) unsafe fn sift_pg_derived_move_idle_tail<L>(
    ix: *mut sift_abi::HostRel,
    prev: *const L,
    guard: *mut sift_abi::HostBuildGuard,
    sg: u64,
    moved_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    host_try_bool(moved_out, || unsafe {
        crate::f2::preagg::derived_maint_api::tail::sift_derived_move_idle_tail(
            ix,
            prev.cast(),
            guard,
            sg,
        )
    })
}
pub(crate) unsafe fn sift_pg_derived_tail_cut<L>(
    ix: *mut sift_abi::HostRel,
    prev: *const L,
    hw: u32,
    cut_out: &mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    host_try_bool(ok_out, || unsafe {
        crate::f2::preagg::derived_maint_api::tail::sift_derived_tail_cut(
            ix,
            prev.cast(),
            hw,
            cut_out,
        )
    })
}
pub(crate) unsafe fn sift_pg_derived_get<L, R>(
    l: *const L,
    idx: i32,
    out: *mut R,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let _ =
                crate::f2::preagg::derived_ledger_api::sift_derived_get(l.cast(), idx, out.cast());
        })
    })
}
pub(crate) unsafe fn sift_pg_derived_tail_take_extents(
    to: *const CSiftExtent,
    nto: i32,
    ta: &mut i32,
    tu: &mut u32,
    need: u64,
    out: &mut *mut CSiftExtent,
    n_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null_mut();
        *n_out = 0;
        host_try_copy(err, || {
            *out = crate::f2::preagg::derived_maint_api::tail::sift_derived_tail_take_extents(
                to.cast(),
                nto,
                ta,
                tu,
                need,
                n_out,
            )
            .cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_derived_ledger_account_part<L, R>(
    l: *mut L,
    r: *const R,
    add: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::f2::preagg::derived_ledger_api::sift_derived_ledger_account_part(
                l.cast(),
                r.cast(),
                add,
            );
        })
    })
}
pub(crate) use crate::scope::store::pg::delta_keys::*;
pub(crate) use crate::scope::store::pg::derived_relations::*;
pub(crate) use crate::scope::store::pg::granule_reads::*;
