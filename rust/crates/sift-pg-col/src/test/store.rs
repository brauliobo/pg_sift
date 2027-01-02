use crate::host::f1::{
    col_leaf_fold_check_impl, col_pre_stats_impl, sift_col_unit_stored, sift_colk_cut_near,
    sift_rs_col_adopt_partitions, with_test_segment,
};
use crate::host::types::agg::SiftSegEntry;
use crate::host::types::{SIFT_CFSTAT_COUNT, SiftColUnitC, SiftDirPartC};
use crate::leaves::{granules, testing};
use crate::pg_prim::{sift_cpg_f8_datum, sift_cpg_int8_array_datum, sift_cpg_mcxt_create, sift_cpg_mcxt_current};
use crate::shred::abi::CSiftShred;
use crate::shred::abi::OwnedShred;
use crate::shred::host::JbContainer;
use crate::shred::pg::sift_rs_shred_jsonb;
use crate::test::gucs::{SIFT_TEST_CUT_SORT_CUT, SIFT_TEST_CUT_SORT_DISK_KB, SIFT_TEST_CUT_SORT_ROWS};
use crate::test::misc::TEST_ROW_EXCL as ROW_EXCL;
use crate::test::misc::{
    ACCESS_SHARE, CdictCacheStatsC, ParticipantC, SIFT_SB_PAGES, StreamDictStatsC, TestScan, cstr_arg, next_unit,
    res_row, sift_cdict_cache_stats, sift_col_pre_folds, sift_shred_spec_parse, sift_stream_dict_stats,
    sift_test_seg_flip_at, sift_test_seg_flip_mask, simd_text,
};
use crate::test::shred::sift_rs_test_shred_count_vals;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::CallArgs;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::externs::relation_close;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork;
use sift_pg_base::sys::pg_fcinfo_flinfo;
use sift_pg_base::sys::pg_fmgr_extra;
use sift_pg_base::sys::pg_fmgr_mcxt;
use sift_pg_base::sys::pg_set_fmgr_extra;
use sift_pg_core::sys::runtime::cpu_api::sift_cpu;
pub(super) fn run_store_alloc_cache(
    sub: i64,
    fcinfo: &sift_abi::HostCallInfo,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    unsafe {
        match sub {
            0 => {
                let rsi = crate::pg_prim::init_srf(fcinfo)?;
                let (g, rel, outfn, batches, naggs) = {
                    let mut c_p1 = Default::default();
                    let mut c_p2 = Default::default();
                    let mut c_u1 = Default::default();
                    let mut c_i4 = Default::default();
                    let mut c_i5 = Default::default();
                    host_result!(testing::sift_cm_test_group_begin(
                        u64::from(fcinfo.args().value::<u32>(0)),
                        fcinfo.args().value::<bool>(1),
                        i64::from(fcinfo.args().value::<i32>(2)),
                        crate::common::arg_i32_or_zero(fcinfo, 3),
                        crate::common::arg_i32_or_zero(fcinfo, 4),
                        if fcinfo.args().is_null(5) { 0 } else { fcinfo.args().value::<i64>(5) },
                        &mut c_p1,
                        &mut c_p2,
                        &mut c_u1,
                        &mut c_i4,
                        &mut c_i5
                    ))
                    .map(|()| (c_p1, c_p2, c_u1, c_i4, c_i5))
                }?;
                let r = (|| -> Result<(), SiftError> {
                    loop {
                        let (nc_b0, nc_u0, nc_u2, nc_u3, nc_b1) = {
                            let mut nc_b0 = Default::default();
                            let mut nc_u0 = Default::default();
                            let mut nc_u2 = Default::default();
                            let mut nc_u3 = Default::default();
                            let mut nc_b1 = Default::default();
                            host_result!(testing::sift_cm_test_group_next(
                                g, outfn, &mut nc_b0, &mut nc_u0, &mut nc_u2, &mut nc_u3, &mut nc_b1
                            ))
                            .map(|()| (nc_b0, nc_u0, nc_u2, nc_u3, nc_b1))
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
                        crate::pg_prim::srf_put(rsi, &out, &on)?;
                    }
                    Ok(())
                })();
                relation_close(rel.cast(), ACCESS_SHARE);
                r?;
                *isnull = true;
                Ok(0)
            }
            1 => {
                let c_res = {
                    host_out(Default::default(), |c_res, eb| {
                        testing::sift_cm_test_has_dict(
                            u64::from(fcinfo.args().value::<u32>(0)),
                            fcinfo.args().value::<bool>(1),
                            i64::from(fcinfo.args().value::<i32>(2)),
                            c_res,
                            eb,
                        )
                    })
                }?;
                Ok(usize::from(c_res))
            }
            2 => simd_text(sift_cpu.detected.load(core::sync::atomic::Ordering::Relaxed)),
            3 | 4 => {
                let mut cx = ptr::null_mut();
                let cur = sift_cpg_mcxt_current();
                host_result!(sift_cpg_mcxt_create(cur.as_ref(), c"sift test alloc".as_ptr(), false, &mut cx))?;
                let r = (|| -> Result<i64, SiftError> {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                    if sub == 3 {
                        let idx = crate::test::misc::open_arg_relation(fcinfo, ACCESS_SHARE)?;
                        let n = fcinfo.args().value::<i32>(1);
                        for _ in 0..n {
                            let _ = crate::host::f1::sift_col_track_on(idx);
                        }
                        relation_close(idx, ACCESS_SHARE);
                    } else {
                        let opt_p = cstr_arg(fcinfo, 0)?;
                        let val_p = cstr_arg(fcinfo, 1)?;
                        let n = fcinfo.args().value::<i32>(2);
                        let opt = opt_p.to_str().unwrap_or("");
                        let f: unsafe fn(Option<&str>) -> Result<(), String> = match opt {
                            "preagg" => crate::host::get().f1.sift_cpagg_syntax,
                            "rollup_leaves" => crate::host::get().f1.sift_cpagg_rollup_syntax,
                            "calendar_columns" => crate::host::get().f1.sift_cpagg_calendar_syntax,
                            _ => {
                                crate::common::raise_col_err(1, &format!("unknown option \"{opt}\""))?;
                                return Ok(0);
                            }
                        };
                        for _ in 0..n {
                            let _ = f(val_p.to_str().ok());
                        }
                    }
                    let mc_res = host_out(Default::default(), |mc_res, eb| {
                        testing::sift_cm_test_memory_used(cx.cast(), mc_res, eb)
                    })?;
                    Ok(mc_res)
                })();
                let dr = host_mcxt_delete(cx);
                let bytes = r?;
                dr?;
                Ok(bytes as usize)
            }
            5 => crate::host::f1::unit_room_after_failure().map(usize::from),
            6 => {
                let db = crate::host::sys::sift_cdict_cache_bytes();
                let mut tb: usize = 0;
                host_result!(crate::host::sys::sift_rs_r3_cache_total_bytes(&mut tb))?;
                let st = sift_cdict_cache_stats;
                if fcinfo.args().value::<bool>(0) {
                    {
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
                let st = sift_stream_dict_stats;
                if fcinfo.args().value::<bool>(0) {
                    {
                        sift_stream_dict_stats = StreamDictStatsC { parsed: 0, live: st.live, peak: st.live }
                    };
                }
                res_row(fcinfo, &[st.parsed as usize, st.live as usize, st.peak as usize], &[false; 3])
            }
            9 => {
                let oc_res = crate::test::scope::open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 1)?;
                let mut c_b1: bool = false;
                let mut c_d0: f64 = 0.0;
                let mut c_i1: i64 = 0;
                let mut c_p2 = ptr::null_mut();
                let r = host_result!(testing::sift_cm_test_source_stats(
                    oc_res, true, &mut c_b1, &mut c_d0, &mut c_i1, &mut c_p2
                ));
                index_close(oc_res.cast(), ACCESS_SHARE);
                r?;
                *isnull = !c_b1;
                Ok(if c_b1 { sift_cpg_f8_datum(c_d0) } else { 0 })
            }
            _ => {
                let rel = crate::test::misc::open_arg_relation(fcinfo, ACCESS_SHARE)?;
                let rsi = crate::pg_prim::init_srf(fcinfo)?;
                let c_b0: bool = false;
                let mut c_b1: bool = false;
                let mut c_d0: f64 = 0.0;
                let mut c_i1: i64 = 0;
                let mut c_p2 = ptr::null_mut();
                let r = (|| -> Result<(), SiftError> {
                    host_result!(testing::sift_cm_test_source_stats(
                        rel.cast(),
                        c_b0,
                        &mut c_b1,
                        &mut c_d0,
                        &mut c_i1,
                        &mut c_p2
                    ))?;
                    let (nl, stp) = (c_i1 as c_int, c_p2);
                    for col in 0..nl {
                        let mut vals_f = [0.0f64; 5];
                        testing::sift_cm_test_stats_column(stp, col, vals_f.as_mut_ptr());
                        let v = [
                            col as u32 as usize,
                            sift_cpg_f8_datum(vals_f[0]),
                            sift_cpg_f8_datum(vals_f[1]),
                            sift_cpg_f8_datum(vals_f[2]),
                            sift_cpg_f8_datum(vals_f[3]),
                            sift_cpg_f8_datum(vals_f[4]),
                        ];
                        crate::pg_prim::srf_put(rsi, &v, &[false; 6])?;
                    }
                    Ok(())
                })();
                relation_close(rel, ACCESS_SHARE);
                r?;
                Ok(0)
            }
        }
    }
}
pub(super) fn run_part_op(sub: i64, fcinfo: &sift_abi::HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        match sub {
            0 => {
                let idx = crate::test::scope::open_col(fcinfo.args().value::<u32>(0), ROW_EXCL, 0)?;
                let k = fcinfo.args().value::<i32>(1);
                let r = (|| -> Result<(), SiftError> {
                    let pc_b0: bool = false;
                    let (pc_i1, _, pc_p3) = {
                        let mut pc_i1 = Default::default();
                        let mut pc_p2 = Default::default();
                        let mut pc_p3 = Default::default();
                        host_result!(testing::sift_cm_test_read_parts(idx, pc_b0, &mut pc_i1, &mut pc_p2, &mut pc_p3))
                            .map(|()| (pc_i1, pc_p2, pc_p3))
                    }?;
                    let np = pc_i1 as c_int;
                    if k < 0 || k + 1 >= np {
                        return Err(SiftError::invalid(format!(
                            "sift test: partition {k} has no partition after it ({np})"
                        )));
                    }
                    let parts = sift_pg_base::view::slice_i32(pc_p3.cast::<SiftDirPartC>(), np);
                    let (pk, pn) = (parts[k as usize], parts[(k + 1) as usize]);
                    host_result!(testing::sift_cm_test_shift_partition(
                        u64::from(pk.first),
                        u64::from(pk.n),
                        pn.lo.as_ptr() as *mut _,
                        idx
                    ))
                })();
                index_close(idx.cast(), ROW_EXCL);
                r?;
                Ok(0)
            }
            1 => Ok(usize::from(sift_colk_cut_near(
                fcinfo.args().value::<i64>(0) as u64,
                fcinfo.args().value::<i64>(1) as u64,
                fcinfo.args().value::<i32>(2) as u32,
                fcinfo.args().value::<bool>(3),
            ))),
            2 => {
                let idx = crate::test::scope::open_col(fcinfo.args().value::<u32>(0), ROW_EXCL, 0)?;
                let k = fcinfo.args().value::<i32>(1);
                let how_p = cstr_arg(fcinfo, 2)?;
                let how = how_p.to_str().unwrap_or("");
                let r = (|| -> Result<(), SiftError> {
                    let (pc_i1, pc_p2, pc_p3) = {
                        let mut pc_i1 = Default::default();
                        let mut pc_p2 = Default::default();
                        let mut pc_p3 = Default::default();
                        host_result!(testing::sift_cm_test_read_parts(idx, true, &mut pc_i1, &mut pc_p2, &mut pc_p3))
                            .map(|()| (pc_i1, pc_p2, pc_p3))
                    }?;
                    let np = pc_i1 as c_int;
                    let parts = sift_pg_base::view::slice_i32(pc_p3.cast::<SiftDirPartC>(), np);
                    let (same, high) = (how == "equal", how == "high");
                    let from = if high { k } else { k - 1 };
                    if k < 0 || k >= np || parts[k as usize].n != 1 || from < 0 || (!same && !high && how != "low") {
                        return Err(SiftError::invalid(format!(
                            "sift test: no partition {k} of one segment to damage as \"{how}\""
                        )));
                    }
                    let (pk, pf) = (parts[k as usize], parts[from as usize]);
                    let segs = sift_pg_base::view::slice_i32(
                        pc_p2.cast::<SiftSegEntry>(),
                        (pk.first.max(pf.first) + 1) as i32,
                    );
                    let entry = segs[pk.first as usize];
                    let mut lo = [0u8; 40];
                    if same {
                        lo = pf.lo;
                    } else {
                        let mut bc_res = false;
                        {
                            let entry = &segs[pf.first as usize];
                            with_test_segment(&*idx.cast(), entry, &*sift_cpg_mcxt_current(), &mut |seg| {
                                host_result!(testing::sift_cm_test_segment_bound(
                                    ptr::from_ref(seg).cast_mut().cast(),
                                    lo.as_mut_ptr().cast(),
                                    &mut bc_res
                                ))
                            })
                        }?;
                        if !bc_res {
                            return Err(SiftError::invalid(format!(
                                "sift test: the segment of partition {from} holds no row"
                            )));
                        }
                    }
                    host_result!(testing::sift_cm_test_damage_switch(
                        entry.seg_gen,
                        (&raw const entry) as *mut _,
                        lo.as_ptr() as *mut _,
                        idx
                    ))
                })();
                index_close(idx.cast(), ROW_EXCL);
                r?;
                Ok(0)
            }
            3 => {
                let idx = crate::test::scope::open_col(fcinfo.args().value::<u32>(0), ROW_EXCL, 0)?;
                let mut rec = false;
                let r = (|| -> Result<(), SiftError> {
                    host_result!(crate::pg_prim::sift_cpg_maint_lock(&*idx.cast(), true, &mut false))?;
                    let ar = sift_rs_col_adopt_partitions(&*idx.cast()).map(|adopted| rec = adopted);
                    let ur = host_result!(crate::pg_prim::sift_cpg_maint_unlock(&*idx.cast()));
                    ar.and(ur)
                })();
                index_close(idx.cast(), ROW_EXCL);
                r?;
                Ok(usize::from(rec))
            }
            4 => {
                for count in [&SIFT_TEST_CUT_SORT_ROWS, &SIFT_TEST_CUT_SORT_DISK_KB, &SIFT_TEST_CUT_SORT_CUT] {
                    count.store(0, Ordering::Relaxed);
                }
                Ok(0)
            }
            5 => {
                let off = fcinfo.args().value::<i64>(0);
                {
                    sift_test_seg_flip_at = if off < 0 { u64::MAX } else { off as u64 };
                    sift_test_seg_flip_mask = fcinfo.args().value::<i32>(1) as u8;
                }
                Ok(0)
            }
            _ => {
                let c_res = {
                    host_out(Default::default(), |c_res, eb| {
                        testing::sift_cm_test_eq_selectivity(fcinfo.as_ptr().cast(), c_res, eb)
                    })
                }?;
                Ok(c_res as usize)
            }
        }
    }
}
pub fn dispatch_extra_test(id: i32, fcinfo: &sift_abi::HostCallInfo, isnull: &mut bool) -> Result<usize, SiftError> {
    unsafe {
        match id {
            141 => {
                let rsi = crate::pg_prim::init_srf(fcinfo)?;
                let workers = fcinfo.args().value::<i32>(5);
                let sum_att = if fcinfo.args().is_null(2) { 0 } else { fcinfo.args().value::<i32>(2) };
                let mut parts =
                    vec![ParticipantC { n: [0; 64], sum: [0; 64], batches: 0, runs: 0 }; (workers + 1).max(1) as usize];
                let c_res = host_out(Default::default(), |c_res, eb| {
                    testing::sift_cm_test_parallel_run(
                        u64::from(fcinfo.args().value::<u32>(0)),
                        i64::from(fcinfo.args().value::<i32>(1)),
                        i64::from(sum_att),
                        if fcinfo.args().is_null(3) { 0 } else { i64::from(fcinfo.args().value::<i32>(3)) },
                        if fcinfo.args().is_null(4) { 0 } else { fcinfo.args().value::<i64>(4) },
                        i64::from(workers),
                        parts.as_mut_ptr().cast(),
                        c_res,
                        eb,
                    )
                })?;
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
                        crate::pg_prim::srf_put(rsi, &v, &nl)?;
                    }
                }
                *isnull = true;
                Ok(0)
            }
            142 => {
                let mut loc = [0u64; SIFT_CFSTAT_COUNT];
                let mut vals = [0usize; SIFT_CFSTAT_COUNT];
                let mut out = 0usize;
                granules::sift_cm_filter_counts(loc.as_mut_ptr().cast(), fcinfo.args().value::<bool>(0));
                for i in 0..SIFT_CFSTAT_COUNT {
                    vals[i] = loc[i] as usize;
                }
                host_result!(crate::pg_prim::sift_cpg_tuple_form_datum(
                    fcinfo,
                    vals.as_ptr(),
                    [false; SIFT_CFSTAT_COUNT].as_ptr(),
                    &mut out
                ))?;

                Ok(out)
            }
            143 => Ok(sift_pg_core::sys::shm::col_track::sift_rs_ioss_pending_len() as u32 as usize),
            144 => crate::host::f1::unit_room_at_exit().map(usize::from),
            _ => Ok(0),
        }
    }
}
pub(super) fn visibility_counts(fcinfo: &sift_abi::HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let result;
        let rel = crate::test::misc::open_arg_relation(fcinfo, ACCESS_SHARE)?;
        let arg = fcinfo.args().value::<i64>(1);
        let r = (|| -> Result<[i64; 4], SiftError> {
            let nblocks = if arg < 0 { guard(|| RelationGetNumberOfBlocksInFork(rel, 0))? } else { arg as u32 };
            let (vc_u1, vc_u2) = {
                let mut vc_u1 = Default::default();
                let mut vc_u2 = Default::default();
                host_result!(testing::sift_cm_test_visibility_count(
                    rel.cast(),
                    u64::from(nblocks),
                    &mut vc_u1,
                    &mut vc_u2
                ))
                .map(|()| (vc_u1, vc_u2))
            }?;
            let (vis, cln) = (vc_u1 as i64, vc_u2 as i64);
            let (mut ov, mut oc, mut all, mut vmbuf) = (0i64, 0i64, true, 0i32);
            for b in 0..nblocks {
                let vis_bit =
                    sift_pg_base::pg::pg_try_call(|| (testing::visibilitymap_get_status(rel, b, &mut vmbuf) & 1) != 0)?;
                ov += i64::from(vis_bit);
                all &= vis_bit;
                if (b + 1) % (SIFT_SB_PAGES as u32) == 0 || b + 1 == nblocks {
                    oc += i64::from(all);
                    all = true;
                }
            }
            if vmbuf != 0 {
                sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::ReleaseBuffer(vmbuf))?;
            }
            Ok([vis, cln, ov, oc])
        })();
        relation_close(rel, ACCESS_SHARE);
        let arr = r?;
        result = sift_cpg_int8_array_datum(&arr)? as u64;
        Ok(result as usize)
    }
}
pub(super) fn leaf_stats(fcinfo: &sift_abi::HostCallInfo, sub: i64) -> Result<usize, SiftError> {
    unsafe {
        let mut result = 0;
        if sub == 0 {
            let rsi = crate::pg_prim::init_srf(fcinfo)?;
            let idx = crate::test::scope::open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 0)?;
            let r = (|| -> Result<(), SiftError> {
                let pre = col_pre_stats_impl(&*idx.cast(), false)?;
                let nc_res = {
                    sift_pg_base::pg::pg_try_call(|| {
                        (*crate::am::index_api::sift_col_index_defs(idx.cast())).ncols as usize
                    })
                }?;
                for col in 0..nc_res {
                    if pre.dim[col] > 0.0 || pre.roll[col] > 0.0 {
                        let v = [
                            col,
                            sift_cpg_f8_datum(pre.units),
                            sift_cpg_f8_datum(pre.dim[col]),
                            sift_cpg_f8_datum(pre.mm[col]),
                            sift_cpg_f8_datum(pre.roll[col]),
                            0,
                            0,
                        ];
                        crate::pg_prim::srf_put(rsi, &v, &[false; 7])?;
                    }
                }
                Ok(())
            })();
            index_close(idx.cast(), ACCESS_SHARE);
            r
        } else if sub == 1 {
            let oc_res = crate::test::scope::open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 0)?;
            let r = col_leaf_fold_check_impl(&*oc_res.cast());
            index_close(oc_res.cast(), ACCESS_SHARE);
            let (inc, full, same) = r?;
            result =
                res_row(fcinfo, &[inc as u32 as usize, full as u32 as usize, usize::from(same)], &[false; 3])? as u64;
            Ok(())
        } else {
            let pf = sift_col_pre_folds;
            result = res_row(fcinfo, &[pf[0] as usize, pf[1] as usize], &[false; 2])? as u64;
            Ok(())
        }?;
        Ok(result as usize)
    }
}
pub(super) fn next_stored_unit<'a>(
    ts: &'a TestScan<'_>,
) -> Result<Option<(PgRef<'a, crate::host::types::SiftColSegmentC>, u32)>, SiftError> {
    loop {
        let mut unit = <SiftColUnitC as sift_pg_base::zero::FromZeros>::new_zeroed();
        if !next_unit(ts, &mut unit)? {
            return Ok(None);
        }
        unsafe {
            if let Some((segment, number)) = sift_col_unit_stored(&unit) {
                let segment = ptr::from_ref(segment).cast_mut().cast();
                return Ok(PgRef::from_raw(segment).map(|seg| (seg, number)));
            }
        }
    }
}
pub(super) fn shred_count(fcinfo: &sift_abi::HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let jb = host_out(Default::default(), |jc_res, eb| {
            testing::sift_cm_test_json_arg(fcinfo.as_ptr().cast(), jc_res, eb)
        })?;
        use sift_pg_base::pg::{McxtOps, McxtRef};
        struct CountCache<'a> {
            spec: &'a [u8],
            shred: OwnedShred<'a>,
        }
        let text = cstr_arg(fcinfo, 1)?;
        let extra = pg_fmgr_extra(pg_fcinfo_flinfo(fcinfo.as_ptr().cast())).cast::<CountCache<'_>>();
        let cache = if !extra.is_null() && (*extra).spec == text.to_bytes() {
            &mut *extra
        } else {
            let cx = McxtRef::from_raw(pg_fmgr_mcxt(pg_fcinfo_flinfo(fcinfo.as_ptr().cast())));
            let next = cx.switch(|| -> Result<_, SiftError> {
                let spec = sift_shred_spec_parse(text.as_ptr());
                let shred = CSiftShred::create(spec.as_ref(), None, false)?;
                Ok(CountCache { spec: cx.alloc_slice(text.to_bytes())?, shred })
            })?;
            if let Some(slot) = extra.as_mut() {
                *slot = next;
                slot
            } else {
                let slot = cx.boxed(next)?.into_raw();
                pg_set_fmgr_extra(pg_fcinfo_flinfo(fcinfo.as_ptr().cast()), slot.cast());
                &mut *slot
            }
        };
        let sh = cache.shred.in_place();
        sift_rs_shred_jsonb(sh, JbContainer::from_pg_jsonb(PgRef::from_raw(jb.cast()))?)?;
        Ok(sift_rs_test_shred_count_vals(sh) as usize)
    }
}
pub(super) fn fold_result(
    fcinfo: &sift_abi::HostCallInfo,
    tot: i64,
    units: i64,
    accepted: i64,
    groups: i32,
    rows: i64,
) -> Result<usize, SiftError> {
    let s = sift_pg_base::cstr::cstring_lossy(format!("{tot}"));
    let nc_res = crate::leaves::safe::test_numeric_input(&s)?;
    let vals = [units as usize, accepted as usize, groups as u32 as usize, rows as usize, nc_res as usize];
    res_row(fcinfo, &vals, &[false; 5])
}
