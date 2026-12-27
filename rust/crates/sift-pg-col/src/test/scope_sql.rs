//! Unified Rust dispatcher for `SIFT_TESTING` Format 1 SQL functions (scope,
//! tomblog, connection, and write-buffer test SQL harnesses).

use crate::leaves::pg_leaf;
use crate::leaves::testing;

use core::ffi::c_int;
use core::ptr;

use sift_host::SiftError;

use crate::guard::host_try;
use crate::host::f1::{
    sift_cwbuf_key_reads_reset, sift_rs_test_scope_price_sql, sift_rs_test_wbuf_append,
    sift_rs_test_wbuf_batches, sift_rs_test_wbuf_delete, sift_rs_test_wbuf_inspect,
    sift_rs_test_wbuf_keyed, sift_rs_test_wbuf_rows, sift_rs_test_wbuf_set_small,
    sift_rs_test_wbuf_special,
};
use crate::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_isnull, sift_cpg_arg_oid,
    sift_cpg_mcxt_current, sift_cpg_palloc,
};
use crate::test::scope_sql_exec::{
    dispatch_scope_test, dispatch_tomb_conn_test, dispatch_wbuf_misc_test, dispatch_wbuf_prepare,
    lock_maint_for_wbuf_del, unlock_maint_after_wbuf_del,
};
use crate::test::store_sql::{ACCESS_SHARE, ROW_EXCL, f1t_dir_read, f1t_open_col};

pub(super) fn dispatch_scope(
    id: i32,
    fcinfo: *mut sift_abi::HostCallInfo,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    match id {
        80..=99 => {
            if id == 91 || id == 96 {
                let mut out = 0usize;
                unsafe { pg_leaf!(sift_rs_test_scope_price_sql, fcinfo, id == 96, &mut out) }?;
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
            let cbs = unsafe { super::misc_pg::sift_cm_wbuf_callbacks() };
            let schema = super::misc_pg::wbuf_test_schema_ptr()?;
            let key_leaf = unsafe { crate::host::f1::sift_cwbuf_key_leaf(index.cast()) };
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
                                index.cast(),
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
                                index.cast(),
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
                        let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
                        if id == 127 && unsafe { sift_cpg_arg_bool(fcinfo, 4) } {
                            sift_cwbuf_key_reads_reset();
                        }
                        let (_snap, segs, nsegs, ver) = f1t_dir_read(index.cast())?;
                        let mcxt = unsafe { sift_cpg_mcxt_current() };
                        match id {
                            125 => host_try(|eb| unsafe {
                                sift_rs_test_wbuf_rows(
                                    rsi,
                                    index.cast(),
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
                                    index.cast(),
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
                                        index.cast(),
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
                                    index.cast(),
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
                        lock_maint_for_wbuf_del(index.cast())?;
                        let mut stats = ptr::null_mut();
                        unsafe {
                            pg_leaf!(sift_cpg_palloc, ptr::null_mut(), 128, true, &mut stats)
                        }?;
                        let (_snap, segs, nsegs, _) = f1t_dir_read(index.cast())?;
                        let mut removed = 0i64;
                        let dr = host_try(|eb| unsafe {
                            sift_rs_test_wbuf_delete(
                                index.cast(),
                                segs.cast(),
                                nsegs,
                                sift_cpg_arg_i32(fcinfo, 1),
                                stats,
                                &mut removed,
                                eb,
                            )
                        });
                        let ur = unlock_maint_after_wbuf_del(index.cast(), removed);
                        dr.and(ur)?;
                        out = removed as usize;
                        Ok(())
                    }
                }
            })();
            let work = match work {
                Err(SiftError::CorruptIndex { msg, .. }) => {
                    let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
                    unsafe {
                        pg_leaf!(
                            testing::sift_cm_test_corrupt,
                            index,
                            cmsg.as_ptr().cast_mut().cast()
                        )
                    }
                }
                other => other,
            };
            unsafe { crate::pg_prim::sift_cpg_index_close(index.cast(), lock as c_int) };
            work?;
            Ok(out)
        }
        129..=140 => dispatch_wbuf_misc_test(id - 129, fcinfo),
        _ => Ok(0),
    }
}
