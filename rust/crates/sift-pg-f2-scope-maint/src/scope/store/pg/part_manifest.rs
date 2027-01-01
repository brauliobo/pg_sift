use crate::host::UncommittedGuard;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::pg::{host_try_copy, sift_col_meta_read};
use crate::scope::store::types::{CManifestRead, CSiftPartMove};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::SiftColMetaPageData;
/* ---- Direct `host_try_copy` wrappers around Rust-already `sift-ffi` functions ---- */
#[inline]
pub(crate) unsafe fn sift_pg_part_open(
    rel: Option<&HostRel>,
    blk: u32,
    gen_id: u64,
    part_id: u32,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| {
            *out =
                crate::host::sift_part_open(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), blk, gen_id, part_id)
        })
    }
}
pub(crate) unsafe fn open_derived_part(
    rel: &HostRel,
    desc: &crate::shared::SiftPartDesc,
) -> Result<core::ptr::NonNull<sift_pg_col::host::types::CSiftPart>, sift_host::SiftError> {
    use crate::shared::SiftPartDesc;
    use sift_pg_base::abi::sift_types::CSiftPartDesc;
    const {
        assert!(size_of::<SiftPartDesc>() == size_of::<CSiftPartDesc>());
        assert!(align_of::<SiftPartDesc>() == align_of::<CSiftPartDesc>());
        assert!(
            core::mem::offset_of!(SiftPartDesc, member_bloom) == core::mem::offset_of!(CSiftPartDesc, member_bloom)
        );
    }
    // SAFETY: both repr(C) descriptors mirror the same manifest record.
    unsafe { sift_pg_part_open_desc(Some(rel), &*ptr::from_ref(desc).cast(), 0) }
}
#[inline]
pub(crate) unsafe fn sift_pg_part_open_desc(
    rel: Option<&HostRel>,
    desc: &sift_pg_base::abi::sift_types::CSiftPartDesc,
    part_id: u32,
) -> Result<core::ptr::NonNull<sift_pg_col::host::types::CSiftPart>, sift_host::SiftError> {
    let part = unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_part_open_desc(
                rel.map_or(ptr::null_mut(), HostRel::as_ptr),
                ptr::from_ref(desc).cast(),
                part_id,
            )
        })?
    };
    core::ptr::NonNull::new(part).ok_or_else(|| sift_host::SiftError::invariant("scope part open returned null"))
}
#[inline]
pub(crate) unsafe fn sift_pg_part_read_sec(
    rel: Option<&HostRel>,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    bytes_out: *mut u64,
    ptr_out: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ptr_out = ptr::null_mut();
        *bytes_out = 0;
        crate::scope::store::pg::pg_try_copy(|| {
            *ptr_out = crate::host::sift_part_read_section(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                part,
                tag,
                bytes_out,
            )
            .cast()
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_part_read_sec_bytes(
    rel: Option<&HostRel>,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSiftSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_part_read_section_bytes(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                part,
                sec.cast(),
                off,
                len,
                dst.cast(),
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_part_blocks(
    part: *const sift_pg_col::host::types::CSiftPart,
    n_out: &mut i32,
    ext_out: &mut *mut CSiftExtent,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *n_out = 0;
        *ext_out = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| *ext_out = crate::host::sift_part_blocks(part, n_out))
    }
}
pub(crate) unsafe fn sift_pg_part_move_tail<M>(
    rel: &HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const c_void,
    nto: i32,
    mv_out: *mut M,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let mv = crate::host::sift_part_move_tail(
                &*rel.as_ptr(),
                &*part,
                cut,
                sift_pg_base::guard::opt_slice(to.cast(), nto.max(0) as usize),
            );
            sift_pg_base::guard::copy_opt((&raw const mv).cast::<u8>(), mv_out.cast::<u8>(), core::mem::size_of::<M>());
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_part_move_tail_guarded(
    rel: &HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const CSiftExtent,
    nto: i32,
    guard: *mut sift_abi::HostBuildGuard,
    mv_out: *mut CSiftPartMove,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let mv = crate::host::sift_part_move_tail_guarded(
                &*rel.as_ptr(),
                &*part,
                cut,
                sift_pg_base::guard::opt_slice(to, nto.max(0) as usize),
                guard.as_mut(),
            );
            crate::scope::store::pg::pg_copy_val(&mv, mv_out.cast());
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_col_meta_tail_apply(
    page: *mut u8,
    compat_bit: u64,
    mask: u64,
    data: *mut u8,
    len: usize,
    crc_off: usize,
    crc_from: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_col_meta_tail_apply(page.cast(), compat_bit, mask, data.cast(), len, crc_off, crc_from);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_col_meta_read_tail(
    index: &HostRel,
    buf: *mut u8,
    cap: usize,
    tlen_out: &mut usize,
    meta_out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let m = crate::host::sift_col_meta_read_tail(index.as_ptr(), buf.cast(), cap, tlen_out);
            super::pg_copy_val(&m, meta_out.cast());
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_col_meta_upgrade_minor(rel: &HostRel, minor: u16, compat: u64, err: &mut SiftErrBuf) {
    unsafe {
        let _ = host_try_copy(err, || {
            crate::host::sift_col_meta_upgrade_minor(rel.as_ptr(), minor, compat);
        });
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5b_col_meta_manifest_ver(rel: *mut HostRel, ver_out: &mut u64) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *ver_out = crate::scope::store::pg::phase_stats::sift_pg_col_meta_manifest_version(rel) });
}
#[inline]
pub(crate) unsafe fn sift_pg_w6a_col_meta_ro_compat(index: &HostRel) -> Result<u32, sift_host::SiftError> {
    let mut flags = 0;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let m = sift_col_meta_read(index.as_ptr());
            flags = m.common.ro_compat_flags as u32;
        })
    }?;
    Ok(flags)
}
#[inline]
pub(crate) unsafe fn sift_pg_manifest_read_scopes(
    rel: &HostRel,
    out: &mut *mut CSiftManifestScopeRef,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        *n_out = 0;
        crate::scope::store::pg::pg_try_copy(|| {
            let m = sift_col_meta_read(rel.as_ptr());
            *out = crate::host::sift_manifest_read_scopes(rel.as_ptr(), &raw const m, n_out).cast();
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w6b_manifest_read_scopes(rel: *mut HostRel, meta: &SiftColMetaPageData, refs_out: &mut *mut CSiftManifestScopeRef, n_out: &mut i32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *refs_out = crate::host::sift_manifest_read_scopes(rel, meta, n_out).cast() });
}
pub(crate) unsafe fn sift_pg_manifest_commit_scopes(
    rel: &HostRel,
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
        let app_p = if applied_out.is_null() { ptr::null_mut() } else { &raw mut app };
        let com_p = if committed_out.is_null() { ptr::null_mut() } else { &raw mut com };
        let st = host_try_copy(err, || {
            let mut ed: crate::shared::CSiftManifestEdit = sift_pg_base::zero::FromZeros::new_zeroed();
            ed.update_scopes = upd.cast();
            ed.nupdate_scopes = nupd;
            ed.expect_scopes = exp.cast();
            ed.scope_applied = app_p;
            ed.committed = com_p;
            ed.release = release.cast_mut();
            ed.nrelease = nrelease;
            let _ = crate::host::sift_manifest_commit_directory(&*rel.as_ptr(), &mut ed);
        });
        sift_pg_base::guard::write_opt(applied_out, app);
        sift_pg_base::guard::write_opt(committed_out, com);
        st
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w6b_commit_scope_move(rel: *mut HostRel, upd: *const CSiftManifestScopeRef, cur: &CSiftManifestScopeRef, freed: *const c_void, nfreed: i32, applied_out: &mut bool) -> Result<(), sift_host::SiftError> => sift_pg_manifest_commit_scopes(sift_pg_base::pg::held(rel), upd.cast_mut(), 1, cur, freed.cast(), nfreed, applied_out, ptr::null_mut(),);
}
pub(crate) unsafe fn sift_pg_w6b_settled_manifest(
    rel: &HostRel,
    store: *const CF2Store,
    out: *mut CManifestRead,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let sp = &raw const (*(store)).spec;
            let r = crate::host::sift_f2_settled_manifest(&*rel.as_ptr(), &*sp.cast());
            sift_pg_base::guard::copy_opt(
                (&raw const r).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CManifestRead>(),
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_try_settled_manifest(
    rel: &HostRel,
    store: *const CF2Store,
    budget: u64,
    out: *mut CManifestRead,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let sp = &raw const (*(store)).spec;
            let result = crate::host::sift_f2_try_settled_manifest(&*rel.as_ptr(), &*sp.cast(), budget);
            *ok_out = result.is_some();
            if let Some(mr) = result {
                core::ptr::write(out.cast(), mr);
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_fsm_release(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    n: i32,
    horizon_u64: u64,
) -> Result<(), sift_host::SiftError> {
    let (rel, freed) = unsafe { (&*rel, sift_pg_base::guard::opt_slice(ext, n.max(0) as usize)) };
    sift_pg_f2_storage::manifest::fsm::rt_release::release(rel, freed, horizon_u64)
}
#[inline]
pub(crate) unsafe fn sift_pg_fsm_alloc_below(
    rel: *mut HostRel,
    want: u64,
    cut: u32,
    out: *mut CSiftExtent,
    max_pieces: i32,
) -> Result<i32, sift_host::SiftError> {
    let (rel, out) = unsafe { (&*rel, sift_pg_base::guard::opt_slice_mut(out, max_pieces.max(0) as usize)) };
    Ok(sift_pg_f2_storage::manifest::fsm::rt::alloc_below(rel, want, cut, false, out)? as i32)
}
#[inline]
pub(crate) unsafe fn sift_pg_fsm_move_meta_below(
    rel: &HostRel,
    cut: u32,
    nmeta: u32,
) -> Result<bool, sift_host::SiftError> {
    sift_pg_f2_storage::manifest::fsm::rehome_coalesce::move_meta_below(unsafe { &*rel.as_ptr() }, cut, nmeta)
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_fsm_reclaim(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    sift_pg_f2_storage::manifest::fsm::rt_release::reclaim_rel(unsafe { &*rel.as_ptr() }, false, false).map(|_| ())
}
#[inline]
pub(crate) unsafe fn sift_pg_tail_write_below_cut<T>(
    rel: &HostRel,
    need: u64,
    cut: u32,
    guard: *mut sift_abi::HostBuildGuard,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: &mut T,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let _ = crate::host::sift_tail_write_below_cut(&*rel.as_ptr(), need, cut, guard.as_ref(), cb, arg);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_uncommitted_track_extents(
    guard: *mut sift_abi::HostBuildGuard,
    ext: *const CSiftExtent,
    n: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe { (*guard.cast::<UncommittedGuard>()).track_extents(sift_pg_base::guard::opt_slice(ext, n.max(0) as usize)) }
}
fn host_try_bool(out: &mut bool, f: impl FnOnce() -> bool) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        *out = false;
        unsafe { host_try_copy(err, || *out = f()) }
    })
}
pub(crate) unsafe fn sift_pg_derived_move_idle_tail<L>(
    ix: &sift_abi::HostRel,
    prev: *const L,
    guard: *mut sift_abi::HostBuildGuard,
    sg: u64,
    moved_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    host_try_bool(moved_out, || unsafe {
        crate::f2::preagg::derived_maint_api::tail::sift_derived_move_idle_tail(
            ix.as_ptr(),
            &*prev.cast(),
            &mut *guard.cast(),
            sg,
        )
    })
}
pub(crate) unsafe fn sift_pg_derived_tail_cut(
    ix: &sift_abi::HostRel,
    hw: u32,
    cut_out: &mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    host_try_bool(ok_out, || unsafe {
        crate::f2::preagg::derived_maint_api::tail::sift_derived_tail_cut(ix, hw, cut_out)
    })
}
pub(crate) unsafe fn sift_pg_derived_get<L, R>(l: *const L, idx: i32, out: *mut R) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let _ = crate::f2::preagg::derived_ledger_api::sift_derived_get(l.cast(), idx, out.cast());
        })
    }
}
pub(crate) use crate::scope::store::pg::delta_keys::*;
pub(crate) use crate::scope::store::pg::derived_relations::*;
pub(crate) use crate::scope::store::pg::granule_reads::*;
