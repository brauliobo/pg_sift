//! Format 2 `connect` orchestration (replaces `src/host_pg/f2_root_pg_connect.c`).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::err_from_buf;
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::prims::{
    sift_f2s3_connect_build_journal_try, sift_f2s3_connect_each_parent_try,
    sift_f2s3_connect_resolve_finish_try, sift_f2s3_connect_resolve_prelude_try,
};

unsafe fn connect_resolve_impl(heap: *mut c_void, index: *mut c_void) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut is_ric = false;
    let st = unsafe { sift_f2s3_connect_resolve_prelude_try(heap, index, &mut is_ric, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if is_ric {
        let st = unsafe { sift_f2s3_connect_each_parent_try(heap, index, 1, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    } else {
        for pass in [0, 2] {
            let st = unsafe { sift_f2s3_connect_each_parent_try(heap, index, pass, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
    }
    let st = unsafe { sift_f2s3_connect_resolve_finish_try(heap, index, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

/// # Safety
/// `heap` and `index` must be valid open PostgreSQL `Relation`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_connect_resolve(heap: *mut c_void, index: *mut c_void) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || connect_resolve_impl(heap, index))
        })
    };
}

/// # Safety
/// `heap` and `index` must be valid open PostgreSQL `Relation`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_connect_build(heap: *mut c_void, index: *mut c_void) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut is_ric = false;
                let st = sift_f2s3_connect_build_journal_try(heap, index, &mut is_ric, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let pass = if is_ric { 1 } else { 3 };
                let st = sift_f2s3_connect_each_parent_try(heap, index, pass, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                Ok(())
            })
        });
    }
}

/// # Safety
/// `heap` and `index` must be valid open PostgreSQL `Relation`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_connect_alter(heap: *mut c_void, index: *mut c_void) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                connect_resolve_impl(heap, index)?;
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_connect_each_parent_try(heap, index, 3, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                Ok(())
            })
        });
    }
}
