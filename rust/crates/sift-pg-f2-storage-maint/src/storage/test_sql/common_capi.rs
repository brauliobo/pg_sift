use super::common::*;
use crate::f2::storage::abi::base::pg_alloc;
pub use crate::f2::storage::abi::consts::{F2_NCOLS, F2T_PART_COMPACT, F2T_SPLIT_LOCK_BLKNO};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::test_sql::host::{RelGuard, arg_array_copy, arg_raw, err_msg, err_null};
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_pg_base::pg::frame::global as pg_global;
/* ---- C-ABI exports declared in src/col/f2/journal.h ---- */
pub unsafe extern "C" fn f2t_spec(preagg: bool) -> CSiftPartSpec {
    make_test_spec(preagg)
}
pub unsafe extern "C" fn f2t_key(v: i64, out: *mut u8) {
    let k = encode_key(v);
    unsafe { sift_pg_base::guard::copy_opt(k.as_ptr(), out, SIFT_BOUND_BYTES) };
}
pub unsafe extern "C" fn f2t_tid(base: i64, i: c_int) -> u64 {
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
pub unsafe extern "C" fn f2t_arg_bound(fcinfo: *mut sift_abi::HostCallInfo, n: c_int, buf: *mut u8) -> *const u8 {
    unsafe {
        pg_global::call_out(buf.cast_const(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let k = arg_bound_rs(&*fcinfo, n)?;
                sift_pg_base::guard::copy_opt(k.as_ptr(), buf, SIFT_BOUND_BYTES);
                *out = buf.cast_const();
                Ok(())
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_arg_gens(fcinfo: *mut sift_abi::HostCallInfo, argno: c_int, ng: *mut c_int) -> *mut u64 {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let (_, isnull, _) = arg_raw(&*fcinfo, argno)?;
                if isnull {
                    return Err(err_null("sift: generations array must not be null"));
                }
                let (vals, has_nulls) = arg_array_copy::<u64>(&*fcinfo, argno)?;
                if has_nulls {
                    return Err(err_null("sift: generations array must not contain nulls"));
                }
                let n = vals.len();
                let mem = pg_alloc(None, n.max(1) * core::mem::size_of::<u64>(), false).cast::<u64>();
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
pub unsafe extern "C" fn f2t_find_parts(
    rel: *mut sift_abi::HostRel,
    fcinfo: *mut sift_abi::HostCallInfo,
    idarg: c_int,
    loarg: c_int,
    n: *mut c_int,
    entry: *mut CSiftPartitionEntry,
) -> *mut CSiftPartDesc {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let (e, parts) = find_parts_rs(&*rel, &*fcinfo, idarg, loarg)?;
                *entry = e;
                let cnt = parts.len();
                *n = cnt as i32;
                if cnt == 0 {
                    *out = ptr::null_mut();
                } else {
                    let mem =
                        pg_alloc(None, cnt * core::mem::size_of::<CSiftPartDesc>(), false).cast::<CSiftPartDesc>();
                    sift_pg_base::guard::copy_opt(parts.as_ptr(), mem, cnt);
                    *out = mem;
                }
                Ok(())
            })
        })
    }
}
pub unsafe extern "C" fn f2t_find_gen(parts: *mut CSiftPartDesc, n: c_int, pgen: u64) -> *mut CSiftPartDesc {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                if n > 0 && !parts.is_null() {
                    let s = sift_pg_base::guard::opt_slice(parts, n.max(0) as usize);
                    for (idx, p) in s.iter().enumerate() {
                        if p.part_gen == pgen {
                            *out = parts.add(idx);
                            return Ok(());
                        }
                    }
                }
                Err(err_msg(format!("no part of generation {pgen}")))
            })
        })
    }
}
pub unsafe fn f2t_dir_rows(rel: &sift_abi::HostRel, part: &CSiftPart) -> Vec<u16> {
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
