//! Thin C-ABI exports for `src/col/shred/pg_host.c` backed by `sift-shred::host_ops`.

use core::ffi::{c_char, c_int};

use sift_shred::host::array_elem_is_int;
use sift_shred::host::array_elem_meta;
use sift_shred::host::recheck_input_fn_oid;
use sift_shred::host::recheck_save_sqlstate;

/// Fills PostgreSQL `ArrayMetaState` element fields `(typlen, typbyval, typalign)`.
///
/// # Safety
/// Out pointers must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_arr_elem_meta(
    elem_oid: u32,
    float8_byval: bool,
    typlen_out: *mut i16,
    typbyval_out: *mut bool,
    typalign_out: *mut c_char,
) {
    let m = array_elem_meta(elem_oid, float8_byval);
    // SAFETY: caller provides valid stack out pointers.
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_shred_arr_is_int(elem_oid: u32) -> bool {
    array_elem_is_int(elem_oid)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_shred_recheck_input_fn(shred_ty: c_int) -> u32 {
    recheck_input_fn_oid(shred_ty)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_shred_save_sqlstate(code_tag: c_int) -> c_int {
    recheck_save_sqlstate(code_tag)
}
