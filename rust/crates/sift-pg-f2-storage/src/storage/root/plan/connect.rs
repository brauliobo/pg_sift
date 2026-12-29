use super::prims::{connect_build_journal, connect_each_parent, connect_resolve_prelude};
use crate::f2::storage::common::pg_rs_call;
use crate::guard::run_ffi;
use sift_abi::HostRel;
use sift_host::SiftError;
unsafe fn connect_resolve_impl(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        if connect_resolve_prelude(heap, index)? {
            connect_each_parent(heap, index, 1)?;
        } else {
            for pass in [0, 2] {
                connect_each_parent(heap, index, pass)?;
            }
        }
        sift_pg_base::host_result!(crate::f2::storage::root::leaf::f2r_resolve(
            heap,
            index.cast()
        ))
    }
}
pub unsafe extern "C" fn sift_f2_connect_resolve(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || connect_resolve_impl(heap, index))
        })
    };
}
pub unsafe extern "C" fn sift_f2_connect_build(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                let is_ric = connect_build_journal(heap, index)?;
                connect_each_parent(heap, index, if is_ric { 1 } else { 3 })
            })
        });
    }
}
pub unsafe extern "C" fn sift_f2_connect_alter(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                connect_resolve_impl(heap, index)?;
                connect_each_parent(heap, index, 3)
            })
        });
    }
}
