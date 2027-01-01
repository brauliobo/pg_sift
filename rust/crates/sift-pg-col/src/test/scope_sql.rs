use crate::host::f1::{
    sift_cwbuf_key_reads_reset, sift_rs_test_scope_price_sql, sift_rs_test_wbuf_append, sift_rs_test_wbuf_batches,
    sift_rs_test_wbuf_delete, sift_rs_test_wbuf_inspect, sift_rs_test_wbuf_keyed, sift_rs_test_wbuf_rows,
    sift_rs_test_wbuf_set_small, sift_rs_test_wbuf_special,
};
use crate::pg_prim::{sift_cpg_mcxt_current, sift_cpg_palloc};
use crate::test::scope_sql_exec::{
    dispatch_scope_test, dispatch_tomb_conn_test, dispatch_wbuf_misc_test, dispatch_wbuf_prepare,
    lock_maint_for_wbuf_del, unlock_maint_after_wbuf_del,
};
use crate::test::store_sql::{ACCESS_SHARE, ROW_EXCL, f1t_dir_read, f1t_open_col};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::{CallArgs, OnRelation};
pub(super) fn dispatch_scope(id: i32, fcinfo: &sift_abi::HostCallInfo, isnull: &mut bool) -> Result<usize, SiftError> {
    unsafe {
        match id {
            80..=99 => {
                if id == 91 || id == 96 {
                    let mut out = 0usize;
                    sift_rs_test_scope_price_sql(&mut *fcinfo.as_ptr(), id == 96, &mut out)?;
                    return Ok(out);
                }
                dispatch_scope_test(id - 80, fcinfo, isnull)
            }
            100..=119 => dispatch_tomb_conn_test(id - 100, fcinfo),
            121 => {
                sift_rs_test_wbuf_set_small(fcinfo.args().value::<bool>(3));
                dispatch_wbuf_prepare(fcinfo)
            }
            122..=128 | 133 | 136 => {
                let oid = fcinfo.args().value::<u32>(0);
                let lock = if id <= 124 || id == 133 { ROW_EXCL } else { ACCESS_SHARE };
                let index = f1t_open_col(oid, lock, 0)?;
                let cbs = crate::test::misc::sift_cm_wbuf_callbacks();
                let schema = crate::test::misc::wbuf_test_schema()?;
                let key_leaf = crate::host::f1::sift_cwbuf_key_leaf(&*index.cast());
                let mut out = 0usize;
                let work = (|| -> Result<(), SiftError> {
                    match id {
                        122 => {
                            let seed = fcinfo.args().value::<i64>(1) as u64;
                            let first = i64::from(fcinfo.args().value::<i32>(2));
                            let n = i64::from(fcinfo.args().value::<i32>(3));
                            let busy = fcinfo.args().value::<bool>(4);
                            let mut crossed = 0i64;
                            sift_rs_test_wbuf_append(
                                index.cast(),
                                schema,
                                seed,
                                first,
                                n,
                                busy,
                                cbs.cast(),
                                &mut crossed,
                            )?;
                            out = crossed as usize;
                            Ok(())
                        }
                        123 | 124 => {
                            let is_long = id == 124;
                            let seed = if is_long { 1u64 } else { (fcinfo.args().value::<i64>(1)) as u64 };
                            let rid = if is_long { 1i64 } else { i64::from(fcinfo.args().value::<i32>(2)) };
                            let fa = if is_long { 0 } else { fcinfo.args().value::<i32>(3) };
                            sift_rs_test_wbuf_special(&*index.cast(), &*schema, is_long, seed, rid, fa, &*cbs.cast())
                        }
                        125..=128 | 136 => {
                            let rsi = crate::pg_prim::init_srf(fcinfo)?;
                            if id == 127 && fcinfo.args().value::<bool>(4) {
                                sift_cwbuf_key_reads_reset();
                            }
                            let (_snap, segs, nsegs, ver) = f1t_dir_read(&*index.cast::<sift_abi::HostRel>())?;
                            let mcxt = sift_cpg_mcxt_current();
                            match id {
                                125 => sift_rs_test_wbuf_rows(
                                    rsi.as_ptr().cast(),
                                    index.cast(),
                                    schema,
                                    mcxt,
                                    segs.cast(),
                                    nsegs,
                                    fcinfo.args().value::<i64>(1) as u64,
                                    cbs.cast(),
                                ),
                                126 => sift_rs_test_wbuf_batches(
                                    rsi.as_ptr().cast(),
                                    index.cast(),
                                    schema,
                                    mcxt,
                                    segs.cast(),
                                    nsegs,
                                    ver,
                                    fcinfo.args().value::<i64>(1) as u64,
                                    fcinfo.args().value::<bool>(2),
                                    fcinfo.args().value::<i64>(3),
                                    cbs.cast(),
                                ),
                                127 => {
                                    let any = !fcinfo.args().is_null(2) && !fcinfo.args().is_null(3);
                                    let lo = if any { fcinfo.args().value::<i64>(2) } else { 0 };
                                    let hi = if any { fcinfo.args().value::<i64>(3) } else { 0 };
                                    sift_rs_test_wbuf_keyed(
                                        rsi.as_ptr().cast(),
                                        index.cast(),
                                        schema,
                                        mcxt,
                                        segs.cast(),
                                        nsegs,
                                        ver,
                                        fcinfo.args().value::<i64>(1) as u64,
                                        key_leaf,
                                        any,
                                        lo,
                                        hi,
                                        cbs.cast(),
                                    )
                                }
                                _ => sift_rs_test_wbuf_inspect(
                                    rsi.as_ptr().cast(),
                                    index.cast(),
                                    schema,
                                    segs.cast(),
                                    nsegs,
                                    id == 128,
                                    cbs.cast(),
                                ),
                            }
                        }
                        _ => {
                            lock_maint_for_wbuf_del(&*index.cast::<sift_abi::HostRel>())?;
                            let mut stats = ptr::null_mut();
                            host_result!(sift_cpg_palloc(ptr::null_mut(), 128, true, &mut stats))?;
                            let (_snap, segs, nsegs, _) = f1t_dir_read(&*index.cast::<sift_abi::HostRel>())?;
                            let segs = sift_pg_base::guard::opt_slice(segs.cast(), nsegs.max(0) as usize);
                            let (modulus, stats) = (
                                fcinfo.args().value::<i32>(1),
                                stats.cast::<sift_abi::handles::SiftAggScanStats>().as_ref(),
                            );
                            let dr = sift_rs_test_wbuf_delete(&*index.cast(), segs, modulus, stats);
                            let removed = *dr.as_ref().unwrap_or(&0);
                            let ur = unlock_maint_after_wbuf_del(&*index.cast::<sift_abi::HostRel>(), removed);
                            dr.and(ur)?;
                            out = removed as usize;
                            Ok(())
                        }
                    }
                })();
                let work = work.on_relation(&*index.cast::<sift_abi::HostRel>());
                crate::pg_prim::sift_cpg_index_close(index.cast(), lock as i32);
                work?;
                Ok(out)
            }
            129..=140 => dispatch_wbuf_misc_test(id - 129, fcinfo),
            _ => Ok(0),
        }
    }
}
