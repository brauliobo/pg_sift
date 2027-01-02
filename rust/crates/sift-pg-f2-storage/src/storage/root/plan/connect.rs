use super::prims::{connect_build_journal, connect_each_parent, connect_resolve_prelude};
use crate::storage::root::root_call;
use sift_abi::HostRel;
use sift_host::SiftError;
fn connect_resolve_impl(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    if connect_resolve_prelude(heap, index)? {
        connect_each_parent(heap, index, 1)?;
    } else {
        for pass in [0, 2] {
            connect_each_parent(heap, index, pass)?;
        }
    }
    sift_pg_col::host::f1::conn_resolve(heap, index)
}
pub fn sift_f2_connect_resolve(heap: &HostRel, index: &HostRel) {
    root_call(index, || connect_resolve_impl(heap, index));
}
pub unsafe extern "C" fn sift_f2_connect_build(heap: *mut HostRel, index: *mut HostRel) {
    let (heap, index) = unsafe { (&*heap, &*index) };
    root_call(index, || {
        let is_ric = connect_build_journal(heap, index)?;
        connect_each_parent(heap, index, if is_ric { 1 } else { 3 })
    });
}
pub unsafe extern "C" fn sift_f2_connect_alter(heap: *mut HostRel, index: *mut HostRel) {
    let (heap, index) = unsafe { (&*heap, &*index) };
    root_call(index, || {
        connect_resolve_impl(heap, index)?;
        connect_each_parent(heap, index, 3)
    });
}
