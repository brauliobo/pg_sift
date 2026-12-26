//! Unified Rust dispatcher for `SIFT_TESTING` Format 1 SQL functions (scope,
//! tomblog, connection, and write-buffer test SQL harnesses).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::guard::host_try;
use crate::host::f1::sift_cwbuf_key_reads_reset;
use crate::host::f1::sift_rs_test_scope_price_sql;
use crate::{
    host::f1::sift_rs_test_wbuf_append, host::f1::sift_rs_test_wbuf_batches,
    host::f1::sift_rs_test_wbuf_delete, host::f1::sift_rs_test_wbuf_inspect,
    host::f1::sift_rs_test_wbuf_keyed, host::f1::sift_rs_test_wbuf_rows,
    host::f1::sift_rs_test_wbuf_set_small, host::f1::sift_rs_test_wbuf_special,
};
use crate::{
    pg_prim::CpgCall, pg_prim::sift_cpg_arg_bool, pg_prim::sift_cpg_arg_i32,
    pg_prim::sift_cpg_arg_i64, pg_prim::sift_cpg_arg_isnull, pg_prim::sift_cpg_arg_oid,
    pg_prim::sift_cpg_mcxt_current, pg_prim::sift_cpg_palloc, pg_prim::sift_cpg_srf_init,
};
use crate::{
    test::scope_sql_exec::dispatch_scope_test, test::scope_sql_exec::dispatch_tomb_conn_test,
    test::scope_sql_exec::dispatch_wbuf_misc_test, test::scope_sql_exec::dispatch_wbuf_prepare,
    test::scope_sql_exec::lock_maint_for_wbuf_del,
    test::scope_sql_exec::unlock_maint_after_wbuf_del,
};
use crate::{
    test::store_sql::ACCESS_SHARE, test::store_sql::ROW_EXCL, test::store_sql::f1t_close_idx,
    test::store_sql::f1t_dir_read, test::store_sql::f1t_op, test::store_sql::f1t_open_col,
};

pub(super) const OP_WBUF_TEST_ENV: i32 = 22;

pub(super) fn dispatch_scope(
    id: i32,
    fcinfo: *mut c_void,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    match id {
        80..=99 => {
            if id == 91 || id == 96 {
                let mut out = 0usize;
                host_try(|eb| unsafe {
                    sift_rs_test_scope_price_sql(fcinfo, id == 96, &mut out, eb)
                })?;
                return Ok(out);
            }
            dispatch_scope_test(id - 80, fcinfo, isnull)
        }
        100..=119 => dispatch_tomb_conn_test(id - 100, fcinfo),
        121 => {
            sift_rs_test_wbuf_set_small(unsafe { sift_cpg_arg_bool(fcinfo, 3) });
            dispatch_wbuf_prepare(fcinfo)
        }
        122..=128 | 133 | 136 => {
            let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
            let lock = if id <= 124 || id == 133 {
                ROW_EXCL
            } else {
                ACCESS_SHARE
            };
            let index = f1t_open_col(oid, lock, 0)?;
            let mut ec = CpgCall::default();
            ec.p[0] = index;
            f1t_op(OP_WBUF_TEST_ENV, &mut ec)?;
            let (schema, cbs, key_leaf) = (ec.p[1], ec.p[2], ec.i[0] as c_int);
            let mut out = 0usize;
            let work = (|| -> Result<(), SiftError> {
                match id {
                    122 => {
                        let seed = unsafe { sift_cpg_arg_i64(fcinfo, 1) } as u64;
                        let first = i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 2) });
                        let n = i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 3) });
                        let busy = unsafe { sift_cpg_arg_bool(fcinfo, 4) };
                        let mut crossed = 0i64;
                        host_try(|eb| unsafe {
                            sift_rs_test_wbuf_append(
                                index,
                                schema.cast(),
                                seed,
                                first,
                                n,
                                busy,
                                cbs.cast(),
                                &mut crossed,
                                eb,
                            )
                        })?;
                        out = crossed as usize;
                        Ok(())
                    }
                    123 | 124 => {
                        let is_long = id == 124;
                        let seed = if is_long {
                            1u64
                        } else {
                            (unsafe { sift_cpg_arg_i64(fcinfo, 1) }) as u64
                        };
                        let rid = if is_long {
                            1i64
                        } else {
                            i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 2) })
                        };
                        let fa = if is_long {
                            0
                        } else {
                            unsafe { sift_cpg_arg_i32(fcinfo, 3) }
                        };
                        host_try(|eb| unsafe {
                            sift_rs_test_wbuf_special(
                                index,
                                schema.cast(),
                                is_long,
                                seed,
                                rid,
                                fa,
                                cbs.cast(),
                                eb,
                            )
                        })
                    }
                    125..=128 | 136 => {
                        let mut rsi = ptr::null_mut();
                        host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                        if id == 127 && unsafe { sift_cpg_arg_bool(fcinfo, 4) } {
                            sift_cwbuf_key_reads_reset();
                        }
                        let (_snap, segs, nsegs, ver) = f1t_dir_read(index)?;
                        let mcxt = unsafe { sift_cpg_mcxt_current() };
                        match id {
                            125 => host_try(|eb| unsafe {
                                sift_rs_test_wbuf_rows(
                                    rsi,
                                    index,
                                    schema.cast(),
                                    mcxt,
                                    segs.cast(),
                                    nsegs,
                                    sift_cpg_arg_i64(fcinfo, 1) as u64,
                                    cbs.cast(),
                                    eb,
                                )
                            }),
                            126 => host_try(|eb| unsafe {
                                sift_rs_test_wbuf_batches(
                                    rsi,
                                    index,
                                    schema.cast(),
                                    mcxt,
                                    segs.cast(),
                                    nsegs,
                                    ver,
                                    sift_cpg_arg_i64(fcinfo, 1) as u64,
                                    sift_cpg_arg_bool(fcinfo, 2),
                                    sift_cpg_arg_i64(fcinfo, 3),
                                    cbs.cast(),
                                    eb,
                                )
                            }),
                            127 => {
                                let any = !unsafe { sift_cpg_arg_isnull(fcinfo, 2) }
                                    && !unsafe { sift_cpg_arg_isnull(fcinfo, 3) };
                                let lo = if any {
                                    unsafe { sift_cpg_arg_i64(fcinfo, 2) }
                                } else {
                                    0
                                };
                                let hi = if any {
                                    unsafe { sift_cpg_arg_i64(fcinfo, 3) }
                                } else {
                                    0
                                };
                                host_try(|eb| unsafe {
                                    sift_rs_test_wbuf_keyed(
                                        rsi,
                                        index,
                                        schema.cast(),
                                        mcxt,
                                        segs.cast(),
                                        nsegs,
                                        ver,
                                        sift_cpg_arg_i64(fcinfo, 1) as u64,
                                        key_leaf,
                                        any,
                                        lo,
                                        hi,
                                        cbs.cast(),
                                        eb,
                                    )
                                })
                            }
                            _ => host_try(|eb| unsafe {
                                sift_rs_test_wbuf_inspect(
                                    rsi,
                                    index,
                                    schema.cast(),
                                    segs.cast(),
                                    nsegs,
                                    id == 128,
                                    cbs.cast(),
                                    eb,
                                )
                            }),
                        }
                    }
                    _ => {
                        lock_maint_for_wbuf_del(index)?;
                        let mut stats = ptr::null_mut();
                        host_try(|eb| unsafe {
                            sift_cpg_palloc(ptr::null_mut(), 128, true, &mut stats, eb)
                        })?;
                        let (_snap, segs, nsegs, _) = f1t_dir_read(index)?;
                        let mut removed = 0i64;
                        let dr = host_try(|eb| unsafe {
                            sift_rs_test_wbuf_delete(
                                index,
                                segs.cast(),
                                nsegs,
                                sift_cpg_arg_i32(fcinfo, 1),
                                stats,
                                &mut removed,
                                eb,
                            )
                        });
                        let ur = unlock_maint_after_wbuf_del(index, removed);
                        dr.and(ur)?;
                        out = removed as usize;
                        Ok(())
                    }
                }
            })();
            let work = match work {
                Err(SiftError::CorruptIndex { msg, .. }) => {
                    let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
                    let mut ec = CpgCall::default();
                    ec.p[0] = index;
                    ec.p[1] = cmsg.as_ptr().cast_mut().cast();
                    f1t_op(23, &mut ec)
                }
                other => other,
            };
            let cr = f1t_close_idx(index, lock);
            work.and(cr)?;
            Ok(out)
        }
        129..=140 => dispatch_wbuf_misc_test(id - 129, fcinfo),
        _ => Ok(0),
    }
}
