use core::ffi::{c_char, c_int};
use sift_shred::host::{
    array_elem_is_int, array_elem_meta, recheck_input_fn_oid, recheck_save_sqlstate,
};
pub unsafe extern "C" fn sift_rs_shred_arr_elem_meta(
    elem_oid: u32,
    float8_byval: bool,
    typlen_out: *mut i16,
    typbyval_out: *mut bool,
    typalign_out: *mut c_char,
) {
    let m = array_elem_meta(elem_oid, float8_byval);
    unsafe {
        if let Some(o) = typlen_out.as_mut() {
            *o = m.typlen;
        }
        if let Some(o) = typbyval_out.as_mut() {
            *o = m.typbyval;
        }
        if let Some(o) = typalign_out.as_mut() {
            *o = m.typalign as c_char;
        }
    }
}
pub extern "C" fn sift_rs_shred_arr_is_int(elem_oid: u32) -> bool {
    array_elem_is_int(elem_oid)
}
pub extern "C" fn sift_rs_shred_recheck_input_fn(shred_ty: c_int) -> u32 {
    recheck_input_fn_oid(shred_ty)
}
pub extern "C" fn sift_rs_shred_save_sqlstate(code_tag: c_int) -> c_int {
    recheck_save_sqlstate(code_tag)
}
#[unsafe(no_mangle)]
pub static sift_vtbl_core_sys_crt_shred_host_ops: sift_pg_base::FnTable<4> =
    sift_pg_base::FnTable([
        sift_rs_shred_arr_elem_meta as *const ::core::ffi::c_void,
        sift_rs_shred_arr_is_int as *const ::core::ffi::c_void,
        sift_rs_shred_recheck_input_fn as *const ::core::ffi::c_void,
        sift_rs_shred_save_sqlstate as *const ::core::ffi::c_void,
    ]);
