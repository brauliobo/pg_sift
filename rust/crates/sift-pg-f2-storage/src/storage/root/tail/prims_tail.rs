//! Tail relocation and scope moves.

use core::ffi::{c_int, c_void};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::compact::xform_root_cache::CSiftTransformRootView;

use super::prims::{CScopeChunkExtent, CTail, sift_f2s3_tail_fsm_action_try};

pub unsafe fn sift_f2s3_tail_xform_root_try(
    rel: *mut HostRel,
    part: *const CSiftPart,
    rv_out: *mut CSiftTransformRootView,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *ok_out = false;
            let hblk = (*part).header_blk;
            let pgen = (*part).hdr.part_gen;
            if crate::f2::storage::compact::exec_core::xform_rcache_api::rcache_lookup_part_try(
                rel, hblk, pgen, rv_out,
            )? {
                *ok_out = true;
                return Ok(());
            }
            let mut raw = core::ptr::null_mut();
            let mut len = 0u64;
            crate::guard::host_try(|eb| {
                crate::f2::storage::part::base::read::sift_r3_part_read_section(
                    rel,
                    part.cast(),
                    sift_f2_wire::tags::SiftSectionTag::SecTransformEvent as u16,
                    &mut len,
                    &mut raw,
                    eb,
                )
            })?;
            if !raw.is_null() {
                if crate::f2::storage::compact::exec_core::xform_rcache_api::parse_root_bytes_try(
                    raw, len, rv_out,
                )? {
                    *ok_out = true;
                } else {
                    crate::f2::storage::abi::base::pg_free(raw);
                }
            }
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_rehome_packed_try(
    rel: *mut HostRel,
    from: u32,
    t: *const CTail,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::storage::root::maint::pack::rehome_packed_try(rel, from, t, err) }
}

pub(super) unsafe fn tail_fsm_u64(
    rel: *mut HostRel,
    action: c_int,
    a: u64,
    b: u64,
) -> Result<u64, sift_host::SiftError> {
    let (mut out, mut eb) = (0u64, SiftErrBuf::zeroed());
    let st = unsafe {
        sift_f2s3_tail_fsm_action_try(rel, action, a, b, &mut out, core::ptr::null_mut(), &mut eb)
    };
    crate::f2::storage::common::check_eb(st, &eb)?;
    Ok(out)
}

unsafe extern "C" {
    pub fn sift_f2s3_tail_scope_extent_open_try(
        rel: *mut sift_abi::HostRel,
        ce: *const CScopeChunkExtent,
        out: *mut *mut CSiftPart,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2s3_tail_compact_pref_try(
        rel: *mut sift_abi::HostRel,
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
    ) -> SiftStatus;
    pub fn sift_f2s3_tail_compact_lock_try(
        rel: *mut sift_abi::HostRel,
        part_id: u64,
        got_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2s3_tail_write_pref_cb_try(
        rel: *mut sift_abi::HostRel,
        ext: *const CExtent,
        n: c_int,
        guard: *mut c_void,
        write_fn: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_tail_invalidate(rel: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_tail_request_derived(
        rel: *mut sift_abi::HostRel,
        compressed: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_tail_refresh(rel: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub fn sift_tail_gate(finishing: bool, err: *mut SiftErrBuf) -> SiftStatus;
}
