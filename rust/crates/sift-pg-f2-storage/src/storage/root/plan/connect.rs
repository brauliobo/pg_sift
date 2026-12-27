use super::prims::{
    sift_f2s3_connect_build_journal_try, sift_f2s3_connect_each_parent_try,
    sift_f2s3_connect_resolve_finish_try, sift_f2s3_connect_resolve_prelude_try,
};
use crate::f2::storage::common::{err_from_buf, pg_rs_call};
use crate::guard::run_ffi;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe fn connect_resolve_impl(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut is_ric = false;
        let st = sift_f2s3_connect_resolve_prelude_try(heap, index, &mut is_ric, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if is_ric {
            sift_f2s3_connect_each_parent_try(heap, index, 1)?;
        } else {
            for pass in [0, 2] {
                sift_f2s3_connect_each_parent_try(heap, index, pass)?;
            }
        }
        let st = sift_f2s3_connect_resolve_finish_try(heap, index, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_connect_resolve(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || connect_resolve_impl(heap, index))
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_connect_build(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                let mut is_ric = false;
                sift_f2s3_connect_build_journal_try(heap, index, &mut is_ric)?;
                let pass = if is_ric { 1 } else { 3 };
                sift_f2s3_connect_each_parent_try(heap, index, pass)?;
                Ok(())
            })
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_connect_alter(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                connect_resolve_impl(heap, index)?;
                sift_f2s3_connect_each_parent_try(heap, index, 3)?;
                Ok(())
            })
        });
    }
}
