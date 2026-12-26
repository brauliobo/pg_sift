//! Split submodule of `test_misc_pg`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_TEXT,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::test_misc_pg::{
    ACCESS_SHARE, CdictCacheStatsC, ColPreStatsC, CountCacheRs, DirPartC, ParticipantC,
    SIFT_SB_PAGES, StreamDictStatsC, TEST_ROW_EXCL as ROW_EXCL, TestScanRs, close_test_scan,
    cstr_arg, next_unit, open_test_scan, read_counter, res_row, run_col_read_or_counters,
    sift_cdict_cache_stats, sift_cm_test_op, sift_col_pre_folds, sift_cpu, sift_shred_spec_parse,
    sift_stream_dict_stats, sift_test_cut_sort_cut, sift_test_cut_sort_disk_kb,
    sift_test_cut_sort_rows, sift_test_seg_flip_at, sift_test_seg_flip_mask, text_datum_cstr,
    wbuf_test_schema_ptr,
};
use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColDictC;
use crate::core_runtime::cpu_api::sift_simd_level_name;
use crate::f2_part_l0_ffi::cfilt_types::SIFT_CFSTAT_COUNT;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::order_bound::sift_colk_cut_near;
use crate::guard::host_try;
use crate::r3_col_ffi::gran_host::gran_q;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_active_snap, sift_cpg_arg_bool, sift_cpg_arg_cstr,
    sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_arg_text,
    sift_cpg_col_open_index, sift_cpg_cstr_to_text, sift_cpg_dir_read, sift_cpg_f8_datum,
    sift_cpg_fn_extra, sift_cpg_fn_mcxt, sift_cpg_index_close, sift_cpg_int8_array_datum,
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid, sift_cpg_rel_must_exist,
    sift_cpg_rel_name, sift_cpg_rel_nblocks, sift_cpg_rel_open, sift_cpg_result_row,
    sift_cpg_set_fn_extra, sift_cpg_srf_init, sift_cpg_srf_put, sift_cpg_table_close,
    sift_cpg_table_open, sift_cpg_tid_datum, sift_host_pg_mcxt_delete,
};
use crate::r3_col_ffi::shred_exports::{sift_rs_shred_create, sift_shred_free};
use crate::r3_col_ffi::shred_pg::sift_rs_shred_jsonb;
use crate::r3_col_ffi::test_shred::{
    sift_rs_test_dyn_jsonb_roundtrip, sift_rs_test_shred_count_vals,
};
use crate::r3_f1_bm_ffi::maint::ops::sift_rs_col_adopt_partitions;
use crate::r3_f1_bm_ffi::root::rel_cache_ffi::{col_leaf_fold_check_impl, col_pre_stats_impl};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_ws_ffi::abi::{SiftColSelC, SiftColUnitC};
use crate::r3_f1_ws_ffi::scan::SiftColGroupPredC;
use crate::r3_f1_ws_ffi::scan::filter::{
    sift_rs_col_filter_group, sift_rs_col_filter_points, sift_rs_col_vet,
};
use crate::r3_f1_ws_ffi::scan::read::ops::{sift_rs_col_read, sift_rs_col_tids};
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_col_counters, sift_col_def, sift_col_ncols, sift_rs_col_begin_zones, sift_rs_col_close,
    sift_rs_col_next, sift_rs_col_open, sift_rs_col_sel_all,
};
use crate::r3_f1_ws_ffi::scan::unit::seg::sift_col_unit_stored;
use crate::r3_f1_ws_ffi::test_query::sift_rs_test_parse_query;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::sift_cwbuf_key_leaf;
use crate::r3_f1_ws_ffi::widescan::sift_rs_col_read_lanes;

pub(super) fn run_store_alloc_cache(
    sub: i64,
    fcinfo: *mut c_void,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    match sub {
        0 => {
            let mut rsi = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
            let mut c = CpgCall::default()
                .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                .b(0, unsafe { sift_cpg_arg_bool(fcinfo, 1) })
                .i(0, i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 2) }));
            c.i[1] = if unsafe { sift_cpg_arg_isnull(fcinfo, 3) } {
                0
            } else {
                i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 3) })
            };
            c.i[2] = if unsafe { sift_cpg_arg_isnull(fcinfo, 4) } {
                0
            } else {
                i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 4) })
            };
            c.i[3] = if unsafe { sift_cpg_arg_isnull(fcinfo, 5) } {
                0
            } else {
                unsafe { sift_cpg_arg_i64(fcinfo, 5) }
            };
            cpg_call(sift_cm_test_op, 30, &mut c)?;
            let (g, rel, outfn, batches, naggs) = (c.p[1], c.p[2], c.u[1], c.i[4], c.i[5]);
            let r = (|| -> Result<(), SiftError> {
                loop {
                    let mut nc = CpgCall::default().p(0, g).u(1, outfn);
                    cpg_call(sift_cm_test_op, 31, &mut nc)?;
                    if !nc.b[0] {
                        break;
                    }
                    let out = [
                        nc.u[0] as usize,
                        nc.u[2] as usize,
                        if naggs > 1 { nc.u[3] as usize } else { 0 },
                        batches as usize,
                    ];
                    let on = [nc.b[1], false, naggs < 2, false];
                    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, out.as_ptr(), on.as_ptr(), eb) })?;
                }
                Ok(())
            })();
            unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE) };
            r?;
            *isnull = true;
            Ok(0)
        }
        1 => {
            let mut c = CpgCall::default()
                .i(0, 1)
                .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                .b(0, unsafe { sift_cpg_arg_bool(fcinfo, 1) })
                .i(1, i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 2) }));
            cpg_call(sift_cm_test_op, 32, &mut c)?;
            Ok(usize::from(c.b[1]))
        }
        2 => text_datum_cstr(unsafe { sift_simd_level_name(sift_cpu.detected) }),
        3 | 4 => {
            let mut cx = ptr::null_mut();
            let cur = unsafe { sift_cpg_mcxt_current() };
            host_try(|eb| unsafe {
                sift_cpg_mcxt_create(cur, c"sift test alloc".as_ptr(), false, &mut cx, eb)
            })?;
            let old = unsafe { sift_cpg_mcxt_switch(cx) };
            let r = (|| -> Result<i64, SiftError> {
                if sub == 3 {
                    let mut oid = 0u32;
                    host_try(|eb| unsafe {
                        sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut oid, eb)
                    })?;
                    let mut idx = ptr::null_mut();
                    host_try(|eb| unsafe { sift_cpg_rel_open(oid, ACCESS_SHARE, &mut idx, eb) })?;
                    let n = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                    for _ in 0..n {
                        let _ =
                            unsafe { crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on(idx) };
                    }
                    unsafe { sift_cpg_rel_close(idx, ACCESS_SHARE) };
                } else {
                    let opt_p = cstr_arg(fcinfo, 0)?;
                    let val_p = cstr_arg(fcinfo, 1)?;
                    let n = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
                    let opt = unsafe { CStr::from_ptr(opt_p) }.to_str().unwrap_or("");
                    let f: unsafe extern "C" fn(*const c_char) -> *const c_char = match opt {
                        "preagg" => crate::flip2_f1::pagg_opt_parse::sift_cpagg_syntax,
                        "rollup_leaves" => {
                            crate::flip2_f1::pagg_opt_parse::sift_cpagg_rollup_syntax
                        }
                        "calendar_columns" => {
                            crate::flip2_f1::pagg_opt_parse::sift_cpagg_calendar_syntax
                        }
                        _ => {
                            let msg = std::ffi::CString::new(format!("unknown option \"{opt}\""))
                                .unwrap();
                            host_try(|eb| unsafe {
                                crate::r3_col_ffi::am_host_a::sift_r3_raise_err_try(
                                    1,
                                    msg.as_ptr(),
                                    ptr::null(),
                                    ptr::null(),
                                    eb,
                                )
                            })?;
                            return Ok(0);
                        }
                    };
                    for _ in 0..n {
                        let _ = unsafe { f(val_p) };
                    }
                }
                let mut mc = CpgCall::default().i(0, 2).p(1, cx.cast());
                cpg_call(sift_cm_test_op, 32, &mut mc)?;
                Ok(mc.i[2])
            })();
            unsafe { sift_cpg_mcxt_switch(old) };
            let dr = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
            let bytes = r?;
            dr?;
            Ok(bytes as usize)
        }
        5 => {
            let mut c = CpgCall::default();
            c.i[0] = 4;
            cpg_call(sift_cm_test_op, 32, &mut c)?;
            Ok(usize::from(c.b[0]))
        }
        6 => {
            let db = crate::flip7_core_root::col_dictcache_api::sift_cdict_cache_bytes();
            let mut tb: usize = 0;
            host_try(|eb| unsafe {
                crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_total_bytes(&mut tb, eb)
            })?;
            let st = unsafe { sift_cdict_cache_stats };
            if unsafe { sift_cpg_arg_bool(fcinfo, 0) } {
                unsafe {
                    sift_cdict_cache_stats = CdictCacheStatsC {
                        loads: 0,
                        hits: 0,
                        head_loads: 0,
                        head_hits: 0,
                        zone_loads: 0,
                        zone_hits: 0,
                    }
                };
            }
            let vals = [
                st.loads as usize,
                st.hits as usize,
                db,
                st.head_loads as usize,
                st.head_hits as usize,
                st.zone_loads as usize,
                st.zone_hits as usize,
                tb,
            ];
            res_row(fcinfo, &vals, &[false; 8])
        }
        7 => res_row(fcinfo, &[0, 0], &[false; 2]),
        8 => {
            let st = unsafe { sift_stream_dict_stats };
            if unsafe { sift_cpg_arg_bool(fcinfo, 0) } {
                unsafe {
                    sift_stream_dict_stats = StreamDictStatsC {
                        parsed: 0,
                        live: st.live,
                        peak: st.live,
                    }
                };
            }
            res_row(
                fcinfo,
                &[st.parsed as usize, st.live as usize, st.peak as usize],
                &[false; 3],
            )
        }
        9 => {
            let mut oc = CpgCall::default()
                .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                .i(0, i64::from(ACCESS_SHARE))
                .i(1, 1);
            cpg_call(sift_cm_test_op, 2, &mut oc)?;
            let mut c = CpgCall::default().i(0, 6).b(0, true).p(1, oc.p[0]);
            let r = cpg_call(sift_cm_test_op, 32, &mut c);
            unsafe { sift_cpg_index_close(oc.p[0], ACCESS_SHARE) };
            r?;
            *isnull = !c.b[1];
            Ok(if c.b[1] {
                unsafe { sift_cpg_f8_datum(c.d[0]) }
            } else {
                0
            })
        }
        _ => {
            let mut oid = 0u32;
            host_try(|eb| unsafe {
                sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut oid, eb)
            })?;
            let mut rel = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_rel_open(oid, ACCESS_SHARE, &mut rel, eb) })?;
            let mut rsi = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
            let mut c = CpgCall::default().i(0, 6).p(1, rel);
            let r = (|| -> Result<(), SiftError> {
                cpg_call(sift_cm_test_op, 32, &mut c)?;
                let (nl, stp) = (c.i[1] as c_int, c.p[2]);
                for col in 0..nl {
                    let mut vals_f = [0.0f64; 5];
                    let mut vc = CpgCall::default()
                        .i(0, 7)
                        .i(1, i64::from(col))
                        .p(1, stp)
                        .p(2, vals_f.as_mut_ptr().cast());
                    cpg_call(sift_cm_test_op, 32, &mut vc)?;
                    let v = [
                        col as u32 as usize,
                        unsafe { sift_cpg_f8_datum(vals_f[0]) },
                        unsafe { sift_cpg_f8_datum(vals_f[1]) },
                        unsafe { sift_cpg_f8_datum(vals_f[2]) },
                        unsafe { sift_cpg_f8_datum(vals_f[3]) },
                        unsafe { sift_cpg_f8_datum(vals_f[4]) },
                    ];
                    host_try(|eb| unsafe {
                        sift_cpg_srf_put(rsi, v.as_ptr(), [false; 6].as_ptr(), eb)
                    })?;
                }
                Ok(())
            })();
            unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE) };
            r?;
            Ok(0)
        }
    }
}

pub(super) fn run_part_op(sub: i64, fcinfo: *mut c_void) -> Result<usize, SiftError> {
    match sub {
        0 => {
            let mut oc = CpgCall::default()
                .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                .i(0, i64::from(ROW_EXCL));
            cpg_call(sift_cm_test_op, 2, &mut oc)?;
            let idx = oc.p[0];
            let k = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let r = (|| -> Result<(), SiftError> {
                let mut pc = CpgCall::default().i(0, 5).p(1, idx);
                cpg_call(sift_cm_test_op, 33, &mut pc)?;
                let np = pc.i[1] as c_int;
                if k < 0 || k + 1 >= np {
                    return Err(SiftError::InvalidParam {
                        msg: format!("sift test: partition {k} has no partition after it ({np})"),
                    });
                }
                let parts = pc.p[3].cast::<DirPartC>();
                let (pk, pn) = unsafe { (*parts.add(k as usize), *parts.add((k + 1) as usize)) };
                let mut sc = CpgCall::default()
                    .i(0, 0)
                    .p(1, idx)
                    .p(2, pn.lo.as_ptr().cast_mut().cast())
                    .u(0, u64::from(pk.first))
                    .u(1, u64::from(pk.n));
                cpg_call(sift_cm_test_op, 33, &mut sc)
            })();
            unsafe { sift_cpg_index_close(idx, ROW_EXCL) };
            r?;
            Ok(0)
        }
        1 => Ok(usize::from(sift_colk_cut_near(
            unsafe { sift_cpg_arg_i64(fcinfo, 0) } as u64,
            unsafe { sift_cpg_arg_i64(fcinfo, 1) } as u64,
            unsafe { sift_cpg_arg_i32(fcinfo, 2) } as u32,
            unsafe { sift_cpg_arg_bool(fcinfo, 3) },
        ))),
        2 => {
            let mut oc = CpgCall::default()
                .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                .i(0, i64::from(ROW_EXCL));
            cpg_call(sift_cm_test_op, 2, &mut oc)?;
            let idx = oc.p[0];
            let k = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let how_p = cstr_arg(fcinfo, 2)?;
            let how = unsafe { CStr::from_ptr(how_p) }.to_str().unwrap_or("");
            let r = (|| -> Result<(), SiftError> {
                let mut pc = CpgCall::default().i(0, 5).b(0, true).p(1, idx);
                cpg_call(sift_cm_test_op, 33, &mut pc)?;
                let np = pc.i[1] as c_int;
                let parts = pc.p[3].cast::<DirPartC>();
                let segs = pc.p[2].cast::<SiftSegEntry>();
                let (same, high) = (how == "equal", how == "high");
                let from = if high { k } else { k - 1 };
                if k < 0
                    || k >= np
                    || unsafe { (*parts.add(k as usize)).n } != 1
                    || from < 0
                    || (!same && !high && how != "low")
                {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "sift test: no partition {k} of one segment to damage as \"{how}\""
                        ),
                    });
                }
                let pk = unsafe { *parts.add(k as usize) };
                let pf = unsafe { *parts.add(from as usize) };
                let entry = unsafe { *segs.add(pk.first as usize) };
                let mut lo = [0u8; 40];
                if same {
                    lo = pf.lo;
                } else {
                    let mut seg = ptr::null_mut();
                    let mcxt = unsafe { sift_cpg_mcxt_current() };
                    let fentry = unsafe { segs.add(pf.first as usize) };
                    host_try(|eb| unsafe {
                        sift_rs_cseg_open(idx, fentry.cast(), mcxt, &mut seg, eb)
                    })?;
                    let mut bc = CpgCall::default()
                        .i(0, 6)
                        .p(1, seg.cast())
                        .p(2, lo.as_mut_ptr().cast());
                    let br = cpg_call(sift_cm_test_op, 33, &mut bc);
                    let cr = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
                    br?;
                    cr?;
                    if !bc.b[0] {
                        return Err(SiftError::InvalidParam {
                            msg: format!("sift test: the segment of partition {from} holds no row"),
                        });
                    }
                }
                let mut dc = CpgCall::default()
                    .i(0, 1)
                    .p(1, idx)
                    .p(2, (&raw const entry).cast_mut().cast())
                    .p(3, lo.as_ptr().cast_mut().cast())
                    .u(0, entry.seg_gen);
                cpg_call(sift_cm_test_op, 33, &mut dc)
            })();
            unsafe { sift_cpg_index_close(idx, ROW_EXCL) };
            r?;
            Ok(0)
        }
        3 => {
            let mut oc = CpgCall::default()
                .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                .i(0, i64::from(ROW_EXCL));
            cpg_call(sift_cm_test_op, 2, &mut oc)?;
            let idx = oc.p[0];
            let mut rec = false;
            let r = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe {
                    crate::r3_col_ffi::pg_prim::sift_cpg_maint_lock(idx, true, eb)
                })?;
                let ar = host_try(|eb| unsafe { sift_rs_col_adopt_partitions(idx, &mut rec, eb) });
                let ur = host_try(|eb| unsafe {
                    crate::r3_col_ffi::pg_prim::sift_cpg_maint_unlock(idx, eb)
                });
                ar.and(ur)
            })();
            unsafe { sift_cpg_index_close(idx, ROW_EXCL) };
            r?;
            Ok(usize::from(rec))
        }
        4 => {
            unsafe {
                sift_test_cut_sort_rows = 0;
                sift_test_cut_sort_disk_kb = 0;
                sift_test_cut_sort_cut = 0;
            }
            Ok(0)
        }
        5 => {
            let off = unsafe { sift_cpg_arg_i64(fcinfo, 0) };
            unsafe {
                sift_test_seg_flip_at = if off < 0 { u64::MAX } else { off as u64 };
                sift_test_seg_flip_mask = unsafe { sift_cpg_arg_i32(fcinfo, 1) } as u8;
            }
            Ok(0)
        }
        _ => {
            let mut c = CpgCall::default().p(0, fcinfo).i(0, 8);
            cpg_call(sift_cm_test_op, 32, &mut c)?;
            Ok(c.u[0] as usize)
        }
    }
}

/// Rust-side dispatcher replacing `sift_cpg_f1t_op` for `test_f1_sql_a.rs` and `test_f1_sql_b.rs`.
pub(crate) fn f1t_op_rs(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    match op {
        1 => {
            c.i[1] = read_counter(c.i[0] as i32, c.b[0]);
            Ok(())
        }
        3 => {
            unsafe { sift_cpg_index_close(c.p[0], c.i[0] as c_int) };
            Ok(())
        }
        4 => {
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
            host_try(|eb| unsafe {
                sift_cpg_dir_read(
                    c.p[0], &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                )
            })?;
            c.p[1] = snap;
            c.p[2] = segs.cast();
            c.i[0] = i64::from(nsegs);
            c.u[0] = ver;
            Ok(())
        }
        6 => {
            let (ts, schema, pagg, unitcx, qtcbs, ncols) =
                open_test_scan(c.u[0] as u32, c.p[0].cast(), c.i[0] as c_int, c.b[0])?;
            c.p[4] = ts.src;
            c.p[0] = Box::into_raw(ts).cast();
            c.p[1] = schema;
            c.p[2] = pagg;
            c.p[3] = unitcx;
            c.p[5] = qtcbs;
            c.i[1] = ncols;
            Ok(())
        }
        7 => {
            let ts = unsafe { &*c.p[0].cast::<TestScanRs>() };
            let mut unit = MaybeUninit::<SiftColUnitC>::zeroed();
            let more = next_unit(ts, unsafe { unit.assume_init_mut() })?;
            let mut seg = ptr::null_mut();
            let mut u = 0u32;
            let stored = more && unsafe { sift_col_unit_stored(unit.as_ptr(), &mut seg, &mut u) };
            c.b[0] = more;
            c.b[1] = stored;
            c.p[1] = seg.cast();
            c.u[0] = u64::from(u);
            Ok(())
        }
        8 => {
            let ts = unsafe { Box::from_raw(c.p[0].cast::<TestScanRs>()) };
            close_test_scan(ts)
        }
        10 => {
            if c.b[0] {
                let e = unsafe { c.p[1].cast::<SiftSegEntry>().add(c.i[0] as usize) };
                c.b[1] = unsafe { (*e).kind } == sift_abi::format::SIFT_SEG_IMMUTABLE;
                if c.b[1] {
                    let mut seg = ptr::null_mut();
                    let mcxt = unsafe { sift_cpg_mcxt_current() };
                    host_try(|eb| unsafe {
                        sift_rs_cseg_open(c.p[0], e.cast(), mcxt, &mut seg, eb)
                    })?;
                    c.p[2] = seg.cast();
                    c.p[3] = e.cast();
                }
                Ok(())
            } else {
                host_try(|eb| unsafe { sift_rs_cseg_close(c.p[2].cast(), eb) })
            }
        }
        11 => {
            let mut out = 0usize;
            host_try(|eb| unsafe {
                sift_cpg_result_row(c.p[0], c.p[1].cast(), c.p[2].cast(), &mut out, eb)
            })?;
            c.u[0] = out as u64;
            Ok(())
        }
        12 if c.i[0] == 1 => {
            let fcinfo = c.p[0];
            let eq_cb: unsafe extern "C" fn(*const u8, *const u8, usize) -> bool =
                unsafe { *(&raw const c.p[4]).cast() };
            host_try(|eb| unsafe {
                sift_rs_test_dyn_jsonb_roundtrip(
                    c.p[5],
                    sift_cpg_arg_i32(fcinfo, 1),
                    sift_cpg_arg_i32(fcinfo, 2),
                    (c.u[0] as usize) as *const c_char,
                    c.u[1] as u32,
                    sift_cpg_arg_i64(fcinfo, 4),
                    sift_cpg_arg_i64(fcinfo, 5),
                    sift_cpg_arg_i64(fcinfo, 6),
                    (c.u[2] as usize) as *const c_char,
                    c.u[3] as u32,
                    c.p[1].cast(),
                    c.p[2].cast(),
                    c.p[3].cast(),
                    c.i[1] as c_int,
                    eq_cb,
                    eb,
                )
            })
        }
        12 if c.i[0] == 2 => {
            let fcinfo = c.p[0];
            let mut jc = CpgCall::default().p(0, fcinfo).i(0, 3);
            cpg_call(sift_cm_test_op, 12, &mut jc)?;
            let jb = jc.p[1];
            let stxt_p = cstr_arg(fcinfo, 1)?;
            let stxt = unsafe { CStr::from_ptr(stxt_p) }.to_str().unwrap_or("");
            let extra = unsafe { sift_cpg_fn_extra(fcinfo) }.cast::<CountCacheRs>();
            let cc = if extra.is_null() || unsafe { (*extra).spec != stxt } {
                let fn_mcxt = unsafe { sift_cpg_fn_mcxt(fcinfo) };
                let old = unsafe { sift_cpg_mcxt_switch(fn_mcxt) };
                let r = (|| -> Result<*mut crate::r3_col_ffi::shred_abi::CSiftShred, SiftError> {
                    let spec = unsafe { sift_shred_spec_parse(stxt_p) };
                    let mut sh = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_rs_shred_create(spec.cast(), ptr::null(), false, &mut sh, eb)
                    })?;
                    Ok(sh)
                })();
                unsafe { sift_cpg_mcxt_switch(old) };
                let sh = r?;
                if extra.is_null() {
                    let b = Box::into_raw(Box::new(CountCacheRs {
                        spec: stxt.to_owned(),
                        sh,
                    }));
                    unsafe { sift_cpg_set_fn_extra(fcinfo, b.cast()) };
                    b
                } else {
                    unsafe {
                        sift_shred_free((*extra).sh);
                        (*extra).spec = stxt.to_owned();
                        (*extra).sh = sh;
                    }
                    extra
                }
            } else {
                extra
            };
            host_try(|eb| unsafe { sift_rs_shred_jsonb((*cc).sh, jb, eb) })?;
            c.i[1] = unsafe { sift_rs_test_shred_count_vals((*cc).sh) };
            Ok(())
        }
        13 if c.i[0] == 3 => {
            let ts = unsafe { &*c.p[0].cast::<TestScanRs>() };
            c.p[1] = ts.top.cast();
            c.i[1] = i64::from(ts.ntop);
            c.p[2] = ts.grp.cast();
            c.i[2] = i64::from(ts.ngrp);
            c.u[0] = ts.sb_shift;
            Ok(())
        }
        14 => {
            let d = run_part_op(c.i[0], c.p[0])?;
            c.u[0] = d as u64;
            Ok(())
        }
        15 => {
            let fcinfo = c.p[0];
            let mut oid = 0u32;
            host_try(|eb| unsafe {
                sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut oid, eb)
            })?;
            let mut rel = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_rel_open(oid, ACCESS_SHARE, &mut rel, eb) })?;
            let arg = unsafe { sift_cpg_arg_i64(fcinfo, 1) };
            let r = (|| -> Result<[i64; 4], SiftError> {
                let nblocks = if arg < 0 {
                    let mut nb = 0u32;
                    host_try(|eb| unsafe { sift_cpg_rel_nblocks(rel, &mut nb, eb) })?;
                    nb
                } else {
                    arg as u32
                };
                let mut vc = CpgCall::default()
                    .b(0, true)
                    .p(1, rel)
                    .u(0, u64::from(nblocks));
                cpg_call(sift_cm_test_op, 34, &mut vc)?;
                let (vis, cln) = (vc.u[1] as i64, vc.u[2] as i64);
                let (mut ov, mut oc, mut all, mut vmbuf) = (0i64, 0i64, true, 0i64);
                for b in 0..nblocks {
                    let mut gc = CpgCall::default()
                        .b(1, true)
                        .p(1, rel)
                        .u(0, u64::from(b))
                        .i(1, vmbuf);
                    cpg_call(sift_cm_test_op, 34, &mut gc)?;
                    vmbuf = gc.i[1];
                    ov += i64::from(gc.b[2]);
                    all &= gc.b[2];
                    if (b + 1) % (SIFT_SB_PAGES as u32) == 0 || b + 1 == nblocks {
                        oc += i64::from(all);
                        all = true;
                    }
                }
                let mut rc = CpgCall::default();
                rc.i[1] = vmbuf;
                cpg_call(sift_cm_test_op, 34, &mut rc)?;
                Ok([vis, cln, ov, oc])
            })();
            unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE) };
            let arr = r?;
            let mut out = 0usize;
            host_try(|eb| unsafe { sift_cpg_int8_array_datum(arr.as_ptr(), 4, &mut out, eb) })?;
            c.u[0] = out as u64;
            Ok(())
        }
        16 => {
            c.u[0] = run_col_read_or_counters(c.p[0], c.i[0] != 0)? as u64;
            Ok(())
        }
        17 => {
            let fcinfo = c.p[0];
            if c.i[0] == 0 {
                let mut rsi = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                let mut oc = CpgCall::default()
                    .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                    .i(0, i64::from(ACCESS_SHARE));
                cpg_call(sift_cm_test_op, 2, &mut oc)?;
                let idx = oc.p[0];
                let r = (|| -> Result<(), SiftError> {
                    let pre_p = unsafe { col_pre_stats_impl(idx, false) }?;
                    let pre = unsafe { &*pre_p.cast::<ColPreStatsC>() };
                    let mut nc = CpgCall::default().i(0, 12).p(1, idx);
                    cpg_call(sift_cm_test_op, 32, &mut nc)?;
                    for col in 0..(nc.i[1] as usize) {
                        if pre.dim[col] > 0.0 || pre.roll[col] > 0.0 {
                            let v = [
                                col,
                                unsafe { sift_cpg_f8_datum(pre.units) },
                                unsafe { sift_cpg_f8_datum(pre.dim[col]) },
                                unsafe { sift_cpg_f8_datum(pre.mm[col]) },
                                unsafe { sift_cpg_f8_datum(pre.roll[col]) },
                                0,
                                0,
                            ];
                            host_try(|eb| unsafe {
                                sift_cpg_srf_put(rsi, v.as_ptr(), [false; 7].as_ptr(), eb)
                            })?;
                        }
                    }
                    Ok(())
                })();
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE) };
                r
            } else if c.i[0] == 1 {
                let mut oc = CpgCall::default()
                    .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                    .i(0, i64::from(ACCESS_SHARE));
                cpg_call(sift_cm_test_op, 2, &mut oc)?;
                let r = unsafe { col_leaf_fold_check_impl(oc.p[0]) };
                unsafe { sift_cpg_index_close(oc.p[0], ACCESS_SHARE) };
                let (inc, full, same) = r?;
                c.u[0] = res_row(
                    fcinfo,
                    &[inc as u32 as usize, full as u32 as usize, usize::from(same)],
                    &[false; 3],
                )? as u64;
                Ok(())
            } else {
                let pf = unsafe { sift_col_pre_folds };
                c.u[0] = res_row(fcinfo, &[pf[0] as usize, pf[1] as usize], &[false; 2])? as u64;
                Ok(())
            }
        }
        18 => {
            let mut nul = false;
            c.u[0] = run_store_alloc_cache(c.i[0], c.p[0], &mut nul)? as u64;
            c.b[0] = nul;
            Ok(())
        }
        19 => {
            let s = format!("{}\0", c.i[4]);
            let mut nc = CpgCall::default();
            nc.p[0] = s.as_ptr().cast_mut().cast();
            cpg_call(sift_cm_test_op, 19, &mut nc)?;
            let vals = [
                c.i[0] as usize,
                c.i[1] as usize,
                c.i[2] as u32 as usize,
                c.i[3] as usize,
                nc.u[0] as usize,
            ];
            c.u[0] = res_row(c.p[0], &vals, &[false; 5])? as u64;
            Ok(())
        }
        22 => {
            let idx = c.p[0];
            cpg_call(sift_cm_test_op, 22, c)?;
            c.p[2] = c.p[1];
            c.p[1] = wbuf_test_schema_ptr()?;
            c.i[0] = i64::from(unsafe { sift_cwbuf_key_leaf(idx) });
            Ok(())
        }
        _ => cpg_call(sift_cm_test_op, op, c),
    }
}

/// Dispatches `sift_test_store_par` (141), `sift_test_cfilt_stats` (142), `sift_test_col_ioss_pending` (143).
pub(crate) fn dispatch_extra_test(
    id: i32,
    fcinfo: *mut c_void,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    match id {
        141 => {
            let mut rsi = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
            let workers = unsafe { sift_cpg_arg_i32(fcinfo, 5) };
            let sum_att = if unsafe { sift_cpg_arg_isnull(fcinfo, 2) } {
                0
            } else {
                unsafe { sift_cpg_arg_i32(fcinfo, 2) }
            };
            let mut parts = vec![
                ParticipantC {
                    n: [0; 64],
                    sum: [0; 64],
                    batches: 0,
                    runs: 0
                };
                (workers + 1).max(1) as usize
            ];
            let mut c = CpgCall::default()
                .u(0, u64::from(unsafe { sift_cpg_arg_oid(fcinfo, 0) }))
                .i(0, i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 1) }))
                .i(1, i64::from(sum_att));
            c.i[2] = if unsafe { sift_cpg_arg_isnull(fcinfo, 3) } {
                0
            } else {
                i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 3) })
            };
            c.i[3] = if unsafe { sift_cpg_arg_isnull(fcinfo, 4) } {
                0
            } else {
                unsafe { sift_cpg_arg_i64(fcinfo, 4) }
            };
            c.i[4] = i64::from(workers);
            c.p[1] = parts.as_mut_ptr().cast();
            cpg_call(sift_cm_test_op, 36, &mut c)?;
            let launched = c.i[5] as i32;
            let (mut runs, mut n, mut sum) = (0i64, [0i64; 64], [0i64; 64]);
            for p in &parts {
                runs += p.runs;
                for k in 0..64 {
                    n[k] += p.n[k];
                    sum[k] += p.sum[k];
                }
            }
            for k in 0..64 {
                if n[k] > 0 {
                    let v = [
                        launched as u32 as usize,
                        if k == 63 { 0 } else { k },
                        n[k] as usize,
                        sum[k] as usize,
                        runs as usize,
                    ];
                    let nl = [false, k == 63, false, sum_att == 0, false];
                    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr(), eb) })?;
                }
            }
            *isnull = true;
            Ok(0)
        }
        142 => {
            let mut loc = [0u64; SIFT_CFSTAT_COUNT];
            let mut q = CpgCall::default()
                .i(0, 12)
                .p(0, loc.as_mut_ptr().cast())
                .b(0, unsafe { sift_cpg_arg_bool(fcinfo, 0) });
            unsafe { gran_q(10, &mut q) };
            let mut vals = [0usize; SIFT_CFSTAT_COUNT];
            for i in 0..SIFT_CFSTAT_COUNT {
                vals[i] = loc[i] as usize;
            }
            let mut out = 0usize;
            host_try(|eb| unsafe {
                crate::r3_col_ffi::pg_prim::sift_cpg_tuple_form_datum(
                    fcinfo,
                    vals.as_ptr(),
                    [false; SIFT_CFSTAT_COUNT].as_ptr(),
                    &mut out,
                    eb,
                )
            })?;
            Ok(out)
        }
        143 => Ok(crate::tbc_rest_ffi::col_am_rest::sift_rs_ioss_pending_len() as u32 as usize),
        _ => Ok(0),
    }
}
