//! Tail-relocation and scope-move `F2rCall` leaf wrappers (split from `prims.rs`).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::CExtent;
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftTransformRootView;

use super::prims::{CScopeChunkExtent, CTail, sift_f2s3_tail_fsm_action_try};

pub unsafe fn sift_f2s3_tail_scope_extent_open_try(
    rel: *mut c_void,
    ce: *const CScopeChunkExtent,
    out: *mut *mut CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = ce.cast_mut().cast();
    let st = unsafe { c.jt(109, err) };
    unsafe { *out = c.p[2].cast() };
    st
}

pub unsafe fn sift_f2s3_tail_xform_root_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    rv_out: *mut CSiftTransformRootView,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *ok_out = false;
            let hblk = (*part).header_blk;
            let pgen = (*part).hdr.part_gen;
            if crate::f2d_storage_ffi::compact_core_ffi::xform_rcache_api::rcache_lookup_part_try(
                rel, hblk, pgen, rv_out,
            )? {
                *ok_out = true;
                return Ok(());
            }
            let mut raw = core::ptr::null_mut();
            let mut len = 0u64;
            crate::guard::host_try(|eb| {
                crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section(
                    rel,
                    part.cast(),
                    sift_f2_wire::tags::SiftSectionTag::SecTransformEvent as u16,
                    &mut len,
                    &mut raw,
                    eb,
                )
            })?;
            if !raw.is_null() {
                if crate::f2d_storage_ffi::compact_core_ffi::xform_rcache_api::parse_root_bytes_try(
                    raw, len, rv_out,
                )? {
                    *ok_out = true;
                } else {
                    crate::f2d_storage_ffi::abi::pg_free(raw);
                }
            }
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2s3_tail_scope_move_try(
    rel: *mut c_void,
    mode: c_int,
    scope_ord: c_int,
    slot: u32,
    r#gen: u64,
    header_blk: u32,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    root_to: *const CExtent,
    nroot_to: c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.i[0] = i64::from(mode);
    c.i[1] = i64::from(scope_ord);
    c.u[0] = u64::from(slot);
    c.u[1] = r#gen;
    c.u[2] = u64::from(header_blk);
    c.u[3] = u64::from(cut);
    c.p[1] = to.cast_mut().cast();
    c.i[2] = i64::from(nto);
    c.p[2] = root_to.cast_mut().cast();
    c.i[3] = i64::from(nroot_to);
    let st = unsafe { c.jt(111, err) };
    unsafe { *ok_out = c.b[0] };
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2s3_tail_compact_pref_try(
    rel: *mut c_void,
    store: *const c_void,
    kind: u32,
    part_id: u64,
    key_lo: *const u8,
    r#gen: u64,
    scope_ord: c_int,
    horizon: u64,
    keep_dead: bool,
    ext: *const CExtent,
    next: c_int,
    rewritten_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = store.cast_mut();
    c.u[0] = u64::from(kind);
    c.u[1] = part_id;
    c.p[2] = key_lo.cast_mut().cast();
    c.u[2] = r#gen;
    c.i[0] = i64::from(scope_ord);
    c.u[3] = horizon;
    c.b[0] = keep_dead;
    c.p[3] = ext.cast_mut().cast();
    c.i[1] = i64::from(next);
    let st = unsafe { c.jt(112, err) };
    unsafe { *rewritten_out = c.b[1] };
    st
}

pub unsafe fn sift_f2s3_tail_rehome_packed_try(
    rel: *mut c_void,
    from: u32,
    t: *const CTail,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2d_storage_ffi::f2_root_maint_ffi::pack::rehome_packed_try(rel, from, t, err) }
}

pub unsafe fn sift_f2s3_tail_misc_try(
    rel: *mut c_void,
    op: c_int,
    a: u64,
    b: u64,
    ptr_arg: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 3 {
        unsafe {
            crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
                rel,
                crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::SIFT_MK_COMPACT_PART,
                a,
                ptr_arg.cast(),
            );
        }
        return SiftStatus::Ok;
    }
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.i[0] = i64::from(op);
    c.u[0] = a;
    c.u[1] = b;
    c.p[1] = ptr_arg.cast_mut();
    unsafe { c.jt(114, err) }
}

pub unsafe fn sift_f2s3_tail_compact_lock_try(
    rel: *mut c_void,
    part_id: u64,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.u[0] = part_id;
    let st = unsafe { c.jt(115, err) };
    unsafe { *got_out = c.b[0] };
    st
}

pub unsafe fn sift_f2s3_tail_write_pref_cb_try(
    rel: *mut c_void,
    ext: *const CExtent,
    n: c_int,
    guard: *mut c_void,
    write_fn: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = ext.cast_mut().cast();
    c.i[0] = i64::from(n);
    c.p[2] = guard;
    c.p[3] = write_fn as *mut c_void;
    c.p[4] = arg;
    unsafe { c.jt(116, err) }
}

pub(super) unsafe fn tail_fsm_u64(
    rel: *mut c_void,
    action: c_int,
    a: u64,
    b: u64,
) -> Result<u64, sift_host::SiftError> {
    let (mut out, mut eb) = (0u64, SiftErrBuf::zeroed());
    let st = unsafe {
        sift_f2s3_tail_fsm_action_try(rel, action, a, b, &mut out, core::ptr::null_mut(), &mut eb)
    };
    crate::f2d_storage_ffi::check_eb(st, &eb)?;
    Ok(out)
}
