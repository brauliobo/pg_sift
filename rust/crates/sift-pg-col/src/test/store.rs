use crate::guard::call_host;
use crate::host::f1::{
    col_leaf_fold_check_impl, col_pre_stats_impl, sift_col_unit_stored, sift_colk_cut_near,
    sift_rs_col_adopt_partitions, sift_rs_cseg_close, sift_rs_cseg_open,
};
use crate::host::types::agg::SiftSegEntry;
use crate::host::types::{SIFT_CFSTAT_COUNT, SiftColUnitC, SiftDirPartC};
use crate::leaves::{granules, testing};
use crate::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_isnull, sift_cpg_arg_oid,
    sift_cpg_f8_datum, sift_cpg_fn_extra, sift_cpg_fn_mcxt, sift_cpg_index_close,
    sift_cpg_int8_array_datum, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_rel_close, sift_cpg_rel_nblocks, sift_cpg_set_fn_extra, sift_cpg_srf_put,
    sift_host_pg_mcxt_delete,
};
use crate::shred::exports::{sift_rs_shred_create, sift_shred_free};
use crate::shred::pg::sift_rs_shred_jsonb;
use crate::test::misc::TEST_ROW_EXCL as ROW_EXCL;
use crate::test::misc::{
    ACCESS_SHARE, CdictCacheStatsC, CountCacheRs, ParticipantC, SIFT_SB_PAGES, StreamDictStatsC,
    TestScanRs, cstr_arg, next_unit, res_row, sift_cdict_cache_stats, sift_col_pre_folds,
    sift_shred_spec_parse, sift_stream_dict_stats, sift_test_cut_sort_cut,
    sift_test_cut_sort_disk_kb, sift_test_cut_sort_rows, sift_test_seg_flip_at,
    sift_test_seg_flip_mask, text_datum_cstr,
};
use crate::test::shred::{
    DynJsonbBatch, DynJsonbProbe, sift_rs_test_dyn_jsonb_roundtrip, sift_rs_test_shred_count_vals,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_core::sys::runtime::cpu_api::{sift_cpu, sift_simd_level_name};
pub(super) fn run_store_alloc_cache(
    sub: i64,
    fcinfo: *mut sift_abi::HostCallInfo,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    match sub {
        0 => {
            let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
            let (g, rel, outfn, batches, naggs) = unsafe {
                {
                    let mut c_p1 = Default::default();
                    let mut c_p2 = Default::default();
                    let mut c_u1 = Default::default();
                    let mut c_i4 = Default::default();
                    let mut c_i5 = Default::default();
                    host_result!(testing::sift_cm_test_group_begin(
                        u64::from(sift_cpg_arg_oid(fcinfo, 0)),
                        sift_cpg_arg_bool(fcinfo, 1),
                        i64::from(sift_cpg_arg_i32(fcinfo, 2)),
                        crate::common::arg_i32_or_zero(fcinfo, 3),
                        crate::common::arg_i32_or_zero(fcinfo, 4),
                        if sift_cpg_arg_isnull(fcinfo, 5) {
                            0
                        } else {
                            sift_cpg_arg_i64(fcinfo, 5)
                        },
                        &mut c_p1,
                        &mut c_p2,
                        &mut c_u1,
                        &mut c_i4,
                        &mut c_i5
                    ))
                    .map(|()| (c_p1, c_p2, c_u1, c_i4, c_i5))
                }
            }?;
            let r = (|| -> Result<(), SiftError> {
                loop {
                    let (nc_b0, nc_u0, nc_u2, nc_u3, nc_b1) = unsafe {
                        {
                            let mut nc_b0 = Default::default();
                            let mut nc_u0 = Default::default();
                            let mut nc_u2 = Default::default();
                            let mut nc_u3 = Default::default();
                            let mut nc_b1 = Default::default();
                            host_result!(testing::sift_cm_test_group_next(
                                g, outfn, &mut nc_b0, &mut nc_u0, &mut nc_u2, &mut nc_u3,
                                &mut nc_b1
                            ))
                            .map(|()| (nc_b0, nc_u0, nc_u2, nc_u3, nc_b1))
                        }
                    }?;
                    if !nc_b0 {
                        break;
                    }
                    let out = [
                        nc_u0 as usize,
                        nc_u2 as usize,
                        if naggs > 1 { nc_u3 as usize } else { 0 },
                        batches as usize,
                    ];
                    let on = [nc_b1, false, naggs < 2, false];
                    unsafe {
                        host_result!(sift_cpg_srf_put(rsi.cast(), out.as_ptr(), on.as_ptr()))
                    }?;
                }
                Ok(())
            })();
            unsafe { sift_cpg_rel_close(rel.cast(), ACCESS_SHARE) };
            r?;
            *isnull = true;
            Ok(0)
        }
        1 => {
            let c_res = unsafe {
                host_out(Default::default(), |c_res, eb| {
                    testing::sift_cm_test_has_dict(
                        u64::from(sift_cpg_arg_oid(fcinfo, 0)),
                        sift_cpg_arg_bool(fcinfo, 1),
                        i64::from(sift_cpg_arg_i32(fcinfo, 2)),
                        c_res,
                        eb,
                    )
                })
            }?;
            Ok(usize::from(c_res))
        }
        2 => text_datum_cstr(sift_simd_level_name(
            sift_cpu
                .detected
                .load(core::sync::atomic::Ordering::Relaxed),
        )),
        3 | 4 => {
            let mut cx = ptr::null_mut();
            let cur = unsafe { sift_cpg_mcxt_current() };
            unsafe {
                host_result!(sift_cpg_mcxt_create(
                    cur,
                    c"sift test alloc".as_ptr(),
                    false,
                    &mut cx
                ))
            }?;
            let old = unsafe { sift_cpg_mcxt_switch(cx) };
            let r = (|| -> Result<i64, SiftError> {
                if sub == 3 {
                    let idx = crate::test::misc::open_arg_relation(fcinfo, ACCESS_SHARE)?;
                    let n = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                    for _ in 0..n {
                        let _ = unsafe { crate::host::f1::sift_col_track_on(idx) };
                    }
                    unsafe { sift_cpg_rel_close(idx, ACCESS_SHARE) };
                } else {
                    let opt_p = cstr_arg(fcinfo, 0)?;
                    let val_p = cstr_arg(fcinfo, 1)?;
                    let n = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
                    let opt = unsafe { CStr::from_ptr(opt_p) }.to_str().unwrap_or("");
                    let f: unsafe extern "C" fn(*const c_char) -> *const c_char = match opt {
                        "preagg" => crate::host::get().f1.sift_cpagg_syntax,
                        "rollup_leaves" => crate::host::get().f1.sift_cpagg_rollup_syntax,
                        "calendar_columns" => crate::host::get().f1.sift_cpagg_calendar_syntax,
                        _ => {
                            crate::common::raise_col_err(1, &format!("unknown option \"{opt}\""))?;
                            return Ok(0);
                        }
                    };
                    for _ in 0..n {
                        let _ = unsafe { f(val_p) };
                    }
                }
                let mc_res = unsafe {
                    host_out(Default::default(), |mc_res, eb| {
                        testing::sift_cm_test_memory_used(cx.cast(), mc_res, eb)
                    })
                }?;
                Ok(mc_res)
            })();
            unsafe { sift_cpg_mcxt_switch(old) };
            let dr = unsafe { host_result!(sift_host_pg_mcxt_delete(cx)) };
            let bytes = r?;
            dr?;
            Ok(bytes as usize)
        }
        5 => {
            let c_res = unsafe {
                host_out(Default::default(), |c_res, eb| {
                    testing::sift_cm_test_unit_room(c_res, eb)
                })
            }?;
            Ok(usize::from(c_res))
        }
        6 => {
            let db = crate::host::sys::sift_cdict_cache_bytes();
            let mut tb: usize = 0;
            unsafe { host_result!(crate::host::sys::sift_rs_r3_cache_total_bytes(&mut tb)) }?;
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
            let oc_res = crate::test::scope::open_col(
                unsafe { sift_cpg_arg_oid(fcinfo, 0) },
                ACCESS_SHARE,
                1,
            )?;
            let mut c_b1: bool = false;
            let mut c_d0: f64 = 0.0;
            let mut c_i1: i64 = 0;
            let mut c_p2 = ptr::null_mut();
            let r = unsafe {
                host_result!(testing::sift_cm_test_source_stats(
                    oc_res, true, &mut c_b1, &mut c_d0, &mut c_i1, &mut c_p2
                ))
            };
            unsafe { sift_cpg_index_close(oc_res.cast(), ACCESS_SHARE) };
            r?;
            *isnull = !c_b1;
            Ok(if c_b1 {
                unsafe { sift_cpg_f8_datum(c_d0) }
            } else {
                0
            })
        }
        _ => {
            let rel = crate::test::misc::open_arg_relation(fcinfo, ACCESS_SHARE)?;
            let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
            let c_b0: bool = false;
            let mut c_b1: bool = false;
            let mut c_d0: f64 = 0.0;
            let mut c_i1: i64 = 0;
            let mut c_p2 = ptr::null_mut();
            let r = (|| -> Result<(), SiftError> {
                unsafe {
                    host_result!(testing::sift_cm_test_source_stats(
                        rel.cast(),
                        c_b0,
                        &mut c_b1,
                        &mut c_d0,
                        &mut c_i1,
                        &mut c_p2
                    ))
                }?;
                let (nl, stp) = (c_i1 as c_int, c_p2);
                for col in 0..nl {
                    let mut vals_f = [0.0f64; 5];
                    unsafe { testing::sift_cm_test_stats_column(stp, col, vals_f.as_mut_ptr()) };
                    let v = [
                        col as u32 as usize,
                        unsafe { sift_cpg_f8_datum(vals_f[0]) },
                        unsafe { sift_cpg_f8_datum(vals_f[1]) },
                        unsafe { sift_cpg_f8_datum(vals_f[2]) },
                        unsafe { sift_cpg_f8_datum(vals_f[3]) },
                        unsafe { sift_cpg_f8_datum(vals_f[4]) },
                    ];
                    unsafe {
                        host_result!(sift_cpg_srf_put(
                            rsi.cast(),
                            v.as_ptr(),
                            [false; 6].as_ptr()
                        ))
                    }?;
                }
                Ok(())
            })();
            unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE) };
            r?;
            Ok(0)
        }
    }
}
pub(super) fn run_part_op(
    sub: i64,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<usize, SiftError> {
    match sub {
        0 => {
            let idx =
                crate::test::scope::open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
            let k = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let r = (|| -> Result<(), SiftError> {
                let pc_b0: bool = false;
                let (pc_i1, _, pc_p3) = unsafe {
                    {
                        let mut pc_i1 = Default::default();
                        let mut pc_p2 = Default::default();
                        let mut pc_p3 = Default::default();
                        host_result!(testing::sift_cm_test_read_parts(
                            idx, pc_b0, &mut pc_i1, &mut pc_p2, &mut pc_p3
                        ))
                        .map(|()| (pc_i1, pc_p2, pc_p3))
                    }
                }?;
                let np = pc_i1 as c_int;
                if k < 0 || k + 1 >= np {
                    return Err(SiftError::invalid(format!(
                        "sift test: partition {k} has no partition after it ({np})"
                    )));
                }
                let parts = pc_p3.cast::<SiftDirPartC>();
                let (pk, pn) = unsafe { (*parts.add(k as usize), *parts.add((k + 1) as usize)) };
                unsafe {
                    host_result!(testing::sift_cm_test_shift_partition(
                        u64::from(pk.first),
                        u64::from(pk.n),
                        pn.lo.as_ptr().cast_mut().cast(),
                        idx
                    ))
                }
            })();
            unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCL) };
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
            let idx =
                crate::test::scope::open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
            let k = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let how_p = cstr_arg(fcinfo, 2)?;
            let how = unsafe { CStr::from_ptr(how_p) }.to_str().unwrap_or("");
            let r = (|| -> Result<(), SiftError> {
                let (pc_i1, pc_p2, pc_p3) = unsafe {
                    {
                        let mut pc_i1 = Default::default();
                        let mut pc_p2 = Default::default();
                        let mut pc_p3 = Default::default();
                        host_result!(testing::sift_cm_test_read_parts(
                            idx, true, &mut pc_i1, &mut pc_p2, &mut pc_p3
                        ))
                        .map(|()| (pc_i1, pc_p2, pc_p3))
                    }
                }?;
                let np = pc_i1 as c_int;
                let parts = pc_p3.cast::<SiftDirPartC>();
                let segs = pc_p2.cast::<SiftSegEntry>();
                let (same, high) = (how == "equal", how == "high");
                let from = if high { k } else { k - 1 };
                if k < 0
                    || k >= np
                    || unsafe { (*parts.add(k as usize)).n } != 1
                    || from < 0
                    || (!same && !high && how != "low")
                {
                    return Err(SiftError::invalid(format!(
                        "sift test: no partition {k} of one segment to damage as \"{how}\""
                    )));
                }
                let (pk, pf) = unsafe { (*parts.add(k as usize), *parts.add(from as usize)) };
                let entry = unsafe { *segs.add(pk.first as usize) };
                let mut lo = [0u8; 40];
                if same {
                    lo = pf.lo;
                } else {
                    let mut seg = ptr::null_mut();
                    let mcxt = unsafe { sift_cpg_mcxt_current() };
                    let fentry = unsafe { segs.add(pf.first as usize) };
                    unsafe { host_result!(sift_rs_cseg_open(idx.cast(), fentry, mcxt, &mut seg)) }?;
                    let mut bc_res: bool = false;
                    let br = unsafe {
                        host_result!(testing::sift_cm_test_segment_bound(
                            seg.cast(),
                            lo.as_mut_ptr().cast(),
                            &mut bc_res
                        ))
                    };
                    let cr = unsafe { host_result!(sift_rs_cseg_close(seg)) };
                    br?;
                    cr?;
                    if !bc_res {
                        return Err(SiftError::invalid(format!(
                            "sift test: the segment of partition {from} holds no row"
                        )));
                    }
                }
                unsafe {
                    host_result!(testing::sift_cm_test_damage_switch(
                        entry.seg_gen,
                        (&raw const entry).cast_mut().cast(),
                        lo.as_ptr().cast_mut().cast(),
                        idx
                    ))
                }
            })();
            unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCL) };
            r?;
            Ok(0)
        }
        3 => {
            let idx =
                crate::test::scope::open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
            let mut rec = false;
            let r = (|| -> Result<(), SiftError> {
                unsafe {
                    host_result!(crate::pg_prim::sift_cpg_maint_lock(
                        idx.cast(),
                        true,
                        ptr::null_mut()
                    ))
                }?;
                let ar = unsafe { sift_rs_col_adopt_partitions(idx.cast(), &mut rec) };
                let ur = unsafe { host_result!(crate::pg_prim::sift_cpg_maint_unlock(idx.cast())) };
                ar.and(ur)
            })();
            unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCL) };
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
                sift_test_seg_flip_mask = sift_cpg_arg_i32(fcinfo, 1) as u8;
            }
            Ok(0)
        }
        _ => {
            let c_res = unsafe {
                host_out(Default::default(), |c_res, eb| {
                    testing::sift_cm_test_eq_selectivity(fcinfo.cast(), c_res, eb)
                })
            }?;
            Ok(c_res as usize)
        }
    }
}
pub fn dispatch_extra_test(
    id: i32,
    fcinfo: *mut sift_abi::HostCallInfo,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    match id {
        141 => {
            let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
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
            let c_res = unsafe {
                host_out(Default::default(), |c_res, eb| {
                    testing::sift_cm_test_parallel_run(
                        u64::from(sift_cpg_arg_oid(fcinfo, 0)),
                        i64::from(sift_cpg_arg_i32(fcinfo, 1)),
                        i64::from(sum_att),
                        if sift_cpg_arg_isnull(fcinfo, 3) {
                            0
                        } else {
                            i64::from(sift_cpg_arg_i32(fcinfo, 3))
                        },
                        if sift_cpg_arg_isnull(fcinfo, 4) {
                            0
                        } else {
                            sift_cpg_arg_i64(fcinfo, 4)
                        },
                        i64::from(workers),
                        parts.as_mut_ptr().cast(),
                        c_res,
                        eb,
                    )
                })
            }?;
            let launched = c_res as i32;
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
                    unsafe { host_result!(sift_cpg_srf_put(rsi.cast(), v.as_ptr(), nl.as_ptr())) }?;
                }
            }
            *isnull = true;
            Ok(0)
        }
        142 => {
            let mut loc = [0u64; SIFT_CFSTAT_COUNT];
            unsafe {
                granules::sift_cm_filter_counts(
                    loc.as_mut_ptr().cast(),
                    sift_cpg_arg_bool(fcinfo, 0),
                )
            };
            let mut vals = [0usize; SIFT_CFSTAT_COUNT];
            for i in 0..SIFT_CFSTAT_COUNT {
                vals[i] = loc[i] as usize;
            }
            let mut out = 0usize;
            unsafe {
                host_result!(crate::pg_prim::sift_cpg_tuple_form_datum(
                    fcinfo,
                    vals.as_ptr(),
                    [false; SIFT_CFSTAT_COUNT].as_ptr(),
                    &mut out
                ))
            }?;
            Ok(out)
        }
        143 => Ok(sift_pg_core::sys::shm::col_track::sift_rs_ioss_pending_len() as u32 as usize),
        _ => Ok(0),
    }
}
pub(super) fn visibility_counts(fcinfo: *mut sift_abi::HostCallInfo) -> Result<usize, SiftError> {
    let result;
    let rel = crate::test::misc::open_arg_relation(fcinfo, ACCESS_SHARE)?;
    let arg = unsafe { sift_cpg_arg_i64(fcinfo, 1) };
    let r = (|| -> Result<[i64; 4], SiftError> {
        let nblocks = if arg < 0 {
            let mut nb = 0u32;
            unsafe { host_result!(sift_cpg_rel_nblocks(rel, &mut nb)) }?;
            nb
        } else {
            arg as u32
        };
        let (vc_u1, vc_u2) = unsafe {
            {
                let mut vc_u1 = Default::default();
                let mut vc_u2 = Default::default();
                host_result!(testing::sift_cm_test_visibility_count(
                    rel.cast(),
                    u64::from(nblocks),
                    &mut vc_u1,
                    &mut vc_u2
                ))
                .map(|()| (vc_u1, vc_u2))
            }
        }?;
        let (vis, cln) = (vc_u1 as i64, vc_u2 as i64);
        let (mut ov, mut oc, mut all, mut vmbuf) = (0i64, 0i64, true, 0i32);
        for b in 0..nblocks {
            let vis_bit = unsafe {
                sift_pg_base::pg::pg_try_call(|| {
                    (testing::visibilitymap_get_status(rel, b, &mut vmbuf) & 1) != 0
                })
            }?;
            ov += i64::from(vis_bit);
            all &= vis_bit;
            if (b + 1) % (SIFT_SB_PAGES as u32) == 0 || b + 1 == nblocks {
                oc += i64::from(all);
                all = true;
            }
        }
        if vmbuf != 0 {
            unsafe {
                sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::ReleaseBuffer(vmbuf))
            }?;
        }
        Ok([vis, cln, ov, oc])
    })();
    unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE) };
    let arr = r?;
    let mut out = 0usize;
    unsafe { host_result!(sift_cpg_int8_array_datum(arr.as_ptr(), 4, &mut out)) }?;
    result = out as u64;
    Ok(result as usize)
}
pub(super) fn leaf_stats(
    fcinfo: *mut sift_abi::HostCallInfo,
    sub: i64,
) -> Result<usize, SiftError> {
    let mut result = 0;
    if sub == 0 {
        let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
        let idx =
            crate::test::scope::open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
        let r = (|| -> Result<(), SiftError> {
            let pre_p = unsafe { col_pre_stats_impl(idx.cast(), false) }?;
            let pre = unsafe { &*pre_p.cast::<crate::host::types::SiftColPreStatsC>() };
            let nc_res = unsafe {
                sift_pg_base::pg::pg_try_call(|| {
                    (*crate::am::index_api::sift_col_index_defs(idx.cast())).ncols as usize
                })
            }?;
            for col in 0..nc_res {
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
                    unsafe {
                        host_result!(sift_cpg_srf_put(
                            rsi.cast(),
                            v.as_ptr(),
                            [false; 7].as_ptr()
                        ))
                    }?;
                }
            }
            Ok(())
        })();
        unsafe { sift_cpg_index_close(idx.cast(), ACCESS_SHARE) };
        r
    } else if sub == 1 {
        let oc_res =
            crate::test::scope::open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
        let r = unsafe { col_leaf_fold_check_impl(oc_res.cast()) };
        unsafe { sift_cpg_index_close(oc_res.cast(), ACCESS_SHARE) };
        let (inc, full, same) = r?;
        result = res_row(
            fcinfo,
            &[inc as u32 as usize, full as u32 as usize, usize::from(same)],
            &[false; 3],
        )? as u64;
        Ok(())
    } else {
        let pf = unsafe { sift_col_pre_folds };
        result = res_row(fcinfo, &[pf[0] as usize, pf[1] as usize], &[false; 2])? as u64;
        Ok(())
    }?;
    Ok(result as usize)
}
pub(super) fn next_stored_unit(
    scan: *mut TestScanRs,
) -> Result<Option<(*mut c_void, u32)>, SiftError> {
    let ts = unsafe { &*scan };
    loop {
        let mut unit = MaybeUninit::<SiftColUnitC>::zeroed();
        if !next_unit(ts, unsafe { unit.assume_init_mut() })? {
            return Ok(None);
        }
        let mut segment = ptr::null_mut();
        let mut number = 0;
        if unsafe { sift_col_unit_stored(unit.as_ptr(), &mut segment, &mut number) } {
            return Ok(Some((segment.cast(), number)));
        }
    }
}
pub(super) fn json_roundtrip(
    fcinfo: *mut c_void,
    rsi: *mut c_void,
    ac: *mut c_void,
    probe_key: (*const c_char, u32),
    probe_str: (*const c_char, u32),
    batch: DynJsonbBatch,
) -> Result<(), SiftError> {
    let eq_cb: unsafe extern "C" fn(*const u8, *const u8, usize) -> bool =
        unsafe { *(&raw const ac).cast() };
    call_host(|eb| unsafe {
        sift_rs_test_dyn_jsonb_roundtrip(
            rsi.cast(),
            (
                sift_cpg_arg_i32(fcinfo.cast(), 1),
                sift_cpg_arg_i32(fcinfo.cast(), 2),
            ),
            DynJsonbProbe {
                key: probe_key.0,
                key_len: probe_key.1,
                lo: sift_cpg_arg_i64(fcinfo.cast(), 4),
                hi: sift_cpg_arg_i64(fcinfo.cast(), 5),
                val: sift_cpg_arg_i64(fcinfo.cast(), 6),
                str_ptr: probe_str.0,
                str_len: probe_str.1,
            },
            batch,
            eq_cb,
            eb,
        )
    })
}
pub(super) fn shred_count(fcinfo: *mut sift_abi::HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let jb = host_out(Default::default(), |jc_res, eb| {
            testing::sift_cm_test_json_arg(fcinfo.cast(), jc_res, eb)
        })?;
        let stxt_p = cstr_arg(fcinfo, 1)?;
        let stxt = CStr::from_ptr(stxt_p).to_str().unwrap_or("");
        let extra = sift_cpg_fn_extra(fcinfo).cast::<CountCacheRs>();
        let cc = if extra.is_null() || { (*extra).spec != stxt } {
            let fn_mcxt = sift_cpg_fn_mcxt(fcinfo);
            let old = sift_cpg_mcxt_switch(fn_mcxt);
            let r = (|| -> Result<*mut crate::shred::abi::CSiftShred, SiftError> {
                let spec = sift_shred_spec_parse(stxt_p);
                let mut sh = ptr::null_mut();
                (sift_rs_shred_create(spec, ptr::null(), false, &mut sh))?;
                Ok(sh)
            })();
            sift_cpg_mcxt_switch(old);
            let sh = r?;
            if extra.is_null() {
                let b = Box::into_raw(Box::new(CountCacheRs {
                    spec: stxt.to_owned(),
                    sh,
                }));
                sift_cpg_set_fn_extra(fcinfo, b.cast());
                b
            } else {
                sift_shred_free((*extra).sh);
                (*extra).spec = stxt.to_owned();
                (*extra).sh = sh;
                extra
            }
        } else {
            extra
        };
        (sift_rs_shred_jsonb((*cc).sh, jb))?;
        Ok((sift_rs_test_shred_count_vals(&*(*cc).sh)) as usize)
    }
}
pub(super) fn fold_result(
    fcinfo: *mut sift_abi::HostCallInfo,
    tot: i64,
    units: i64,
    accepted: i64,
    groups: i32,
    rows: i64,
) -> Result<usize, SiftError> {
    let s = format!("{}\0", tot);
    let nc_res = unsafe {
        host_out(Default::default(), |nc_res, eb| {
            testing::sift_cm_test_numeric_input(s.as_ptr().cast_mut().cast(), nc_res, eb)
        })
    }?;
    let vals = [
        units as usize,
        accepted as usize,
        groups as u32 as usize,
        rows as usize,
        nc_res as usize,
    ];
    res_row(fcinfo, &vals, &[false; 5])
}
