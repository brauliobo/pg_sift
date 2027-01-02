use super::common::*;
pub use crate::f2::storage::abi::consts::{F2_NCOLS, F2T_PART_COMPACT, F2T_SPLIT_LOCK_BLKNO};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::test_sql::host::{RelGuard, arg_array_copy, arg_raw, err_msg, err_null};
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::alloc_typed;
/* ---- C-ABI exports declared in src/col/f2/journal.h ---- */
pub extern "C" fn f2t_spec(preagg: bool) -> CSiftPartSpec {
    make_test_spec(preagg)
}
pub extern "C" fn f2t_key(v: i64, out: Option<&mut [u8; SIFT_BOUND_BYTES]>) {
    if let Some(dst) = out {
        *dst = encode_key(v);
    }
}
pub extern "C" fn f2t_tid(base: i64, i: c_int) -> u64 {
    make_tid(base, i)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_open_index(
    fcinfo: *mut sift_abi::HostCallInfo,
    lockmode: c_int,
) -> *mut sift_abi::HostRel {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = RelGuard::open_index(&*fcinfo, lockmode.into(), 0)?.into_host().as_ptr();
            Ok(())
        })
    }
}
pub fn f2t_open_col_index(fcinfo: &sift_abi::HostCallInfo, lockmode: c_int) -> Result<RelGuard, sift_host::SiftError> {
    RelGuard::open_col_index(fcinfo, lockmode.into(), 0)
}
#[unsafe(no_mangle)]
pub extern "C" fn f2t_arg_bound(
    fcinfo: Option<&mut sift_abi::HostCallInfo>,
    n: c_int,
    buf: Option<&mut [u8; SIFT_BOUND_BYTES]>,
) -> *const u8 {
    let (Some(fcinfo), Some(buf)) = (fcinfo, buf) else { return ptr::null() };
    let buf_ptr = buf.as_ptr();
    unsafe {
        pg_global::call_out(buf_ptr, |out, eb| {
            crate::guard::run_ffi(eb, || {
                *buf = arg_bound_rs(fcinfo, n)?;
                *out = buf_ptr;
                Ok(())
            })
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn f2t_arg_gens(
    fcinfo: Option<&mut sift_abi::HostCallInfo>,
    argno: c_int,
    ng: Option<&mut c_int>,
) -> *mut u64 {
    let (Some(fcinfo), Some(ng)) = (fcinfo, ng) else { return ptr::null_mut() };
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let (_, isnull, _) = arg_raw(fcinfo, argno)?;
                if isnull {
                    return Err(err_null("sift: generations array must not be null"));
                }
                let (vals, has_nulls) = arg_array_copy::<u64>(fcinfo, argno)?;
                if has_nulls {
                    return Err(err_null("sift: generations array must not contain nulls"));
                }
                let n = vals.len();
                let mem = callback_result(alloc_typed::<u64>(n.max(1), false));
                if n > 0 {
                    sift_pg_base::guard::copy_opt(vals.as_ptr(), mem, n);
                }
                *ng = n as i32;
                *out = mem;
                Ok(())
            })
        })
    }
}
pub extern "C" fn f2t_find_parts(
    rel: Option<&mut sift_abi::HostRel>,
    fcinfo: Option<&mut sift_abi::HostCallInfo>,
    idarg: c_int,
    loarg: c_int,
    n: Option<&mut c_int>,
    entry: Option<&mut CSiftPartitionEntry>,
) -> *mut CSiftPartDesc {
    let (Some(rel), Some(fcinfo), Some(n), Some(entry)) = (rel, fcinfo, n, entry) else { return ptr::null_mut() };
    unsafe {
        pg_rs_call_out(rel.as_ptr(), ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let (e, parts) = find_parts_rs(rel, fcinfo, idarg, loarg)?;
                (*entry, *n) = (e, parts.len() as i32);
                *out = if parts.is_empty() {
                    ptr::null_mut()
                } else {
                    let mem = callback_result(alloc_typed::<CSiftPartDesc>(parts.len(), false));
                    sift_pg_base::guard::copy_opt(parts.as_ptr(), mem, parts.len());
                    mem
                };
                Ok(())
            })
        })
    }
}
pub extern "C" fn f2t_find_gen(
    parts: Option<sift_pg_base::pg::borrow::PgRef<'_, CSiftPartDesc>>,
    n: c_int,
    pgen: u64,
) -> *mut CSiftPartDesc {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                if n > 0
                    && let Some(parts) = parts
                {
                    let ptr = parts.as_ptr();
                    let s = sift_pg_base::guard::opt_slice(ptr, n.max(0) as usize);
                    for (idx, p) in s.iter().enumerate() {
                        if p.part_gen == pgen {
                            *out = ptr.add(idx);
                            return Ok(());
                        }
                    }
                }
                Err(err_msg(format!("no part of generation {pgen}")))
            })
        })
    }
}
pub fn f2t_dir_rows(rel: &sift_abi::HostRel, part: &CSiftPart) -> Vec<u16> {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), Vec::new(), |rows| {
            *rows = dir_rows_vec(rel, &part)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn f2t_check_compact_locks(rel: *mut sift_abi::HostRel, part_id: u64) {
    unsafe {
        pg_rs_call(rel, |eb| crate::guard::run_ffi(eb, || check_compact_locks_rs(&*rel, part_id)));
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_13_common_capi: sift_pg_base::FnTable<6> = sift_pg_base::FnTable([
    f2t_spec as *const (),
    f2t_key as *const (),
    f2t_tid as *const (),
    f2t_find_parts as *const (),
    f2t_find_gen as *const (),
    f2t_check_compact_locks as *const (),
]);
