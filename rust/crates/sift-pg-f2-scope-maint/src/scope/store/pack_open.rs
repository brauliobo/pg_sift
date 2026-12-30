use super::pg_leaf::sift_pg_plan_scopes as sift_f2b_hook_plan_scopes;
use crate::c::sift_host_buffile_seek;
use crate::f2::scope::common::SIFT_SCOPEREF_ACTIVE;
use crate::scope::store::cow::rt::{
    sift_f2b_hook_ctree_open_run, sift_f2b_hook_scope_open_part_run,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
pub use sift_abi::ffi::CSiftManifestScopeRef;
pub(crate) unsafe fn sift_f2_scope_ref(
    plan: *const sift_abi::handles::Plan,
    ord: i32,
) -> *const CSiftManifestScopeRef {
    unsafe {
        if plan.is_null() {
            return ptr::null();
        }
        let (mut scopes_ptr, mut nscopes) = (ptr::null(), 0i32);
        sift_f2b_hook_plan_scopes(plan, &mut scopes_ptr, &mut nscopes);
        if scopes_ptr.is_null() || nscopes <= 0 {
            return ptr::null();
        }
        let scopes = sift_pg_base::guard::opt_slice(scopes_ptr, nscopes.max(0) as usize);
        for (i, s) in scopes.iter().enumerate() {
            if i32::from(s.scope_ord) == ord && (s.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                return scopes_ptr.add(i);
            }
        }
        ptr::null()
    }
}
pub(crate) unsafe fn sift_rs_f2b_scope_file_seek(
    file: *mut sift_abi::HostBufFile,
    off: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let fileno = (off / (1u64 << 30)) as i32;
        let offset = (off % (1u64 << 30)) as i64;
        unsafe { sift_host_buffile_seek(file, fileno, offset, 0, err) }
    })
}
pub(crate) unsafe fn sift_rs_f2b_scope_file_read(
    file: *mut sift_abi::HostBufFile,
    off: u64,
    len: u64,
    out: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2b_scope_file_seek(file, off) }?;
    if len > 0 {
        unsafe { sift_pg_base::c::buffile_read_exact(file, out, len as usize) }?;
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_f2b_scope_open_part(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut c_void,
    flags: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = {
        let mut __ho_val = false;
        let output = &mut __ho_val;
        (unsafe { sift_f2b_hook_scope_open_part_run(rel, part, m.cast(), flags, output) })
            .map(|()| __ho_val)
    }?;
    *ok_out = ok;
    Ok(())
}
pub(crate) use crate::scope::store::cow::rt::sift_f2b_hook_scope_open_ref_run as sift_rs_f2b_scope_open_ref;
pub(crate) unsafe fn sift_rs_f2b_ctree_open(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut c_void,
    flags: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let _f = || {
            let ok = {
                let mut __ho_val = false;
                let output = &mut __ho_val;
                (unsafe { sift_f2b_hook_ctree_open_run(rel, part, m.cast(), flags, output) })
                    .map(|()| __ho_val)
            }?;
            *ok_out = ok;
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    })
}
