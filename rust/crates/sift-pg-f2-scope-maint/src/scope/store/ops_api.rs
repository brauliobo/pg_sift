use super::absorb::sift_rs_f2b_absorbed_verify;
use super::mem_replace::{CSiftF2Mem, sift_rs_f2b_mem_open};
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::refresh::rt::sift_f2b_hook_request_refresh_run;
use core::ffi::c_void;
use core::ptr;
pub unsafe extern "C" fn sift_f2_scope_request_refresh(rel: *mut sift_abi::HostRel) -> bool {
    let mut asked = false;
    unsafe {
        crate::pg_result(rel, || {
            asked = sift_f2b_hook_request_refresh_run(&*rel)?;
            Ok(())
        });
    }
    asked
}
pub(crate) unsafe fn sift_f2s_mem_open(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: &CScopeCfgFull,
    write: bool,
) -> *mut CSiftF2Mem {
    let mut ret_val = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_result(index.as_ptr(), || {
            sift_rs_f2b_mem_open(heap, index, store, sc, write, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_absorbed_verify(index: &sift_abi::HostRel, base: *mut u8, m: *const c_void) {
    unsafe {
        crate::pg_try_fn(index.as_ptr(), || {
            sift_rs_f2b_absorbed_verify(index, &*base.cast::<sift_abi::HostRel>(), &*m.cast())
        });
    }
}
