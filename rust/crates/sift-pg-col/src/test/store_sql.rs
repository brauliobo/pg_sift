use crate::guard::call_host;
use crate::host::f1::{
    sift_rs_test_col_damage_step, sift_rs_test_col_pagg_fold, sift_rs_test_col_tids,
    sift_rs_test_col_types, sift_rs_test_col_zone_flags, sift_rs_test_col_zones,
    sift_rs_test_part_bounds, sift_rs_test_seg_inspect, sift_rs_test_seg_span,
    sift_rs_test_unit_cube_damage, sift_rs_test_unit_run_damage, sift_rs_test_unit_set_damage,
};
use crate::host::types::{CBlobDamage, SiftTestDamageC};
use crate::leaves::testing;
use crate::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_oid, sift_cpg_arg_text,
    sift_cpg_f8_datum, sift_cpg_mcxt_current, sift_cpg_srf_init,
};
use crate::test::granule::{sift_rs_test_f2_framed_chunks, sift_rs_test_granule_point};
use crate::test::misc::dispatch_extra_test;
use crate::test::scope_sql::dispatch_scope;
use crate::test::shred::{
    sift_rs_test_shred, sift_rs_test_shred_kern_rate, sift_rs_test_shred_payloads,
    sift_rs_test_shred_recheck, sift_rs_test_shred_summary,
};
use crate::test::store;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
pub(super) const TEST_NOWBUF: i64 = 1;
pub(super) use crate::abi::consts::ACCESS_SHARE;
pub(super) const ROW_EXCL: i64 = 3;
unsafe extern "C" {
    fn sift_cpg_f1t_rows_within(
        seg: *mut crate::host::types::SiftColSegmentC,
        lo: *const sift_col_am::range::SiftBound,
        hi: *const sift_col_am::range::SiftBound,
        ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(super) fn f1t_open_col(oid: u32, lock: i64, am_check: i64) -> Result<*mut c_void, SiftError> {
    crate::test::scope::open_col(oid, lock as c_int, am_check)
}
pub(super) fn f1t_dir_read(
    index: *mut HostRel,
) -> Result<(*mut c_void, *const c_void, c_int, u32), SiftError> {
    let (snap, segs, count, version, _meta) = host_out(
        (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut()),
        |(snap, segs, count, version, meta), eb| unsafe {
            crate::pg_prim::sift_cpg_dir_read(index, snap, segs, count, version, meta, eb)
        },
    )?;
    Ok((snap.cast(), segs.cast(), count, version as u32))
}
pub(super) use crate::test::misc::cstr_arg as f1t_cstr;
pub(super) use crate::test::misc::res_row as f1t_result_row;
use crate::test::store::next_stored_unit;
pub(super) fn f1t_text_datum(s: &str) -> Result<usize, SiftError> {
    crate::test::misc::text_datum_bytes(s.as_bytes())
}
pub(super) fn run_seg_srf(
    fcinfo: *mut HostCallInfo,
    which: c_int,
    am_check: i64,
    leaf: c_int,
    arg_i64: i64,
    sp: *const c_char,
    slen: u32,
    op_code: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let oid = sift_cpg_arg_oid(fcinfo, 0);
        let index = f1t_open_col(oid, ACCESS_SHARE, am_check)?;
        let mut rsi = ptr::null_mut();
        let res = (|| -> Result<(), SiftError> {
            (host_result!(sift_cpg_srf_init(fcinfo, &mut rsi)))?;
            if which == 10 {
                let major = host_out(Default::default(), |major, eb| {
                    crate::leaves::access::sift_cm_major(index, major, eb)
                })?;
                if major != 1 {
                    return Ok(());
                }
            }
            let (_snap, segs, nsegs, _) = f1t_dir_read(index.cast())?;
            let mcxt = sift_cpg_mcxt_current();
            sift_rs_test_seg_inspect(
                which,
                rsi.cast(),
                index.cast(),
                mcxt,
                segs.cast(),
                nsegs,
                leaf,
                arg_i64,
                sp,
                slen,
                op_code,
            )
        })();
        crate::pg_prim::sift_cpg_index_close(index.cast(), ACCESS_SHARE as c_int);
        res
    }
}
struct Scan {
    ts: *mut c_void,
    schema: *mut c_void,
    pagg: *mut c_void,
    unit: *mut c_void,
    src: *mut u8,
    callbacks: *mut c_void,
    ncols: i64,
}
fn with_test_scan<F>(
    oid: u32,
    preds: *mut c_char,
    flags: i64,
    want_cx: bool,
    f: F,
) -> Result<(), SiftError>
where
    F: FnOnce(&Scan) -> Result<(), SiftError>,
{
    let (mut scan, schema, pagg, unit, callbacks, ncols) =
        crate::test::misc::open_test_scan(oid, preds, flags as c_int, want_cx)?;
    let sc = Scan {
        ts: (&raw mut *scan).cast(),
        schema,
        pagg,
        unit,
        src: scan.src.cast(),
        callbacks,
        ncols,
    };
    f(&sc).and(crate::test::misc::close_test_scan(scan))
}
fn run_blob_damage(fcinfo: *mut HostCallInfo, is_run: bool) -> Result<usize, SiftError> {
    let (oid, maxunits) = unsafe { (sift_cpg_arg_oid(fcinfo, 0), sift_cpg_arg_i32(fcinfo, 1)) };
    let mut d = CBlobDamage::default();
    with_test_scan(oid, ptr::null_mut(), TEST_NOWBUF, false, |sc| {
        while d.blobs < i64::from(maxunits) {
            let Some((seg, u)) = next_stored_unit(sc.ts.cast())? else {
                break;
            };
            call_host(|eb| unsafe {
                if is_run {
                    sift_rs_test_unit_run_damage(seg.cast(), u, i64::from(maxunits), &mut d, eb)
                } else {
                    sift_rs_test_unit_set_damage(seg.cast(), u, i64::from(maxunits), &mut d, eb)
                }
            })?;
        }
        Ok(())
    })?;
    let vals = [
        d.blobs as usize,
        d.kinds[0] as usize,
        d.kinds[1] as usize,
        d.intact as usize,
        d.matching as usize,
        d.cut as usize,
        d.cut_accepted as usize,
        d.named as usize,
        d.named_accepted as usize,
        d.damaged as usize,
        d.accepted as usize,
        d.missed as usize,
    ];
    f1t_result_row(fcinfo, &vals, &[false; 12])
}
fn run_section_damage(fcinfo: *mut HostCallInfo, which: c_int) -> Result<usize, SiftError> {
    unsafe {
        let oid = sift_cpg_arg_oid(fcinfo, 0);
        let stride = if which == 0 {
            1u64
        } else {
            sift_cpg_arg_i32(fcinfo, 1).max(1) as u64
        };
        let index = f1t_open_col(oid, ACCESS_SHARE, 0)?;
        let (mut items, mut damaged, mut refused, mut unnoticed) = (0i64, 0i64, 0i64, 0i64);
        let work = (|| -> Result<(), SiftError> {
            let (_snap, segs, nsegs, _) = f1t_dir_read(index.cast())?;
            let masks: [u8; 2] = [0x01, 0x80];
            for i in 0..nsegs {
                let entry = segs
                    .cast::<crate::host::types::agg::SiftSegEntry>()
                    .add(i as usize);
                if (*entry).kind != sift_abi::format::SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let mut seg = ptr::null_mut();
                host_result!(crate::host::f1::sift_rs_cseg_open(
                    index.cast(),
                    entry.cast_mut(),
                    sift_cpg_mcxt_current(),
                    &mut seg
                ))?;
                let entry = entry.cast_mut().cast();
                let (mut off, mut len, mut used, mut has) =
                    (0u64, 0u64, ptr::null_mut::<u8>(), false);
                let sr = sift_rs_test_seg_span(which, seg, &mut off, &mut len, &mut used, &mut has);
                let cr = host_result!(crate::host::f1::sift_rs_cseg_close(seg));
                sr.and(cr)?;
                if !has {
                    continue;
                }
                items += 1;
                for b in 0..len {
                    let ub = if used.is_null() {
                        0
                    } else {
                        *used.add(b as usize)
                    };
                    for &m in &masks {
                        if which != 0 && !(ub == 2 || (ub == 1 && b % stride == 0)) {
                            continue;
                        }
                        damaged += 1;
                        let fc_res = host_out(Default::default(), |fc_res, eb| {
                            testing::sift_cm_test_flip_refused(
                                index,
                                entry,
                                off + b,
                                u64::from(m),
                                which == 0,
                                fc_res,
                                eb,
                            )
                        })?;
                        if fc_res {
                            refused += 1;
                        } else if which == 0 || ub != 0 {
                            unnoticed += 1;
                        }
                    }
                }
            }
            Ok(())
        })();
        crate::pg_prim::sift_cpg_index_close(index.cast(), ACCESS_SHARE as c_int);
        work?;
        let vals = [
            items as usize,
            damaged as usize,
            refused as usize,
            unnoticed as usize,
        ];
        f1t_result_row(fcinfo, &vals, &[false; 4])
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_test_sql(
    id: i32,
    fcinfo: *mut HostCallInfo,
    out_d: *mut usize,
    out_isnull: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            *out_d = 0;
            *out_isnull = false;
            let d = if id >= 141 {
                dispatch_extra_test(id, fcinfo, &mut *out_isnull)?
            } else if id >= 80 {
                dispatch_scope(id, fcinfo, &mut *out_isnull)?
            } else {
                dispatch_store(id, fcinfo, &mut *out_isnull)?
            };
            *out_d = d;
            Ok(())
        };
        crate::guard::run_ffi(eb, _f)
    }
}
fn dispatch_store(
    id: i32,
    fcinfo: *mut HostCallInfo,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    unsafe {
        if (0..=18).contains(&id) {
            let reset = id <= 11 && sift_cpg_arg_bool(fcinfo, 0);
            return Ok(crate::test::misc::read_counter(id, reset) as usize);
        }
        match id {
            20..=30 => {
                let which = id - 20;
                let am = if which == 7 || which == 8 || which == 10 {
                    1
                } else {
                    0
                };
                let (mut leaf, mut arg64, mut sp, mut slen, mut opc) =
                    (0, 0i64, ptr::null(), 0u32, 0);
                if which == 3 {
                    leaf = sift_cpg_arg_i32(fcinfo, 1);
                    host_result!(sift_cpg_arg_text(fcinfo, 2, &mut sp, &mut slen))?;
                } else if which == 4 {
                    leaf = sift_cpg_arg_i32(fcinfo, 1);
                    let op_p = f1t_cstr(fcinfo, 2)?;
                    let op_s = core::ffi::CStr::from_ptr(op_p).to_str().unwrap_or("");
                    opc = match op_s {
                        "eq" => sift_abi::col::SIFT_COL_CMP_EQ,
                        "lt" => sift_abi::col::SIFT_COL_CMP_LT,
                        "le" => sift_abi::col::SIFT_COL_CMP_LE,
                        "gt" => sift_abi::col::SIFT_COL_CMP_GT,
                        "ge" => sift_abi::col::SIFT_COL_CMP_GE,
                        _ => sift_abi::col::SIFT_COL_CMP_PREFIX,
                    } as c_int;
                    host_result!(sift_cpg_arg_text(fcinfo, 3, &mut sp, &mut slen))?;
                } else if which == 5 {
                    arg64 = sift_cpg_arg_i64(fcinfo, 1);
                } else if which == 6 {
                    leaf = sift_cpg_arg_i32(fcinfo, 1);
                }
                run_seg_srf(fcinfo, which, am, leaf, arg64, sp, slen, opc)?;
                Ok(0)
            }
            31 => {
                let (oid, maxunits, rows) = (
                    sift_cpg_arg_oid(fcinfo, 0),
                    sift_cpg_arg_i32(fcinfo, 1),
                    sift_cpg_arg_bool(fcinfo, 2),
                );
                let mut r = SiftTestDamageC::default();
                with_test_scan(oid, ptr::null_mut(), TEST_NOWBUF, true, |sc| {
                    let (ts, pagg, cx) = (sc.ts, sc.pagg, sc.unit.cast::<HostMemCtx>());
                    while r.blobs < i64::from(maxunits) {
                        let Some((seg, u)) = next_stored_unit(ts.cast())? else {
                            break;
                        };
                        sift_rs_test_unit_cube_damage(
                            seg.cast(),
                            u,
                            rows,
                            pagg.cast(),
                            cx,
                            &mut r,
                        )?;
                    }
                    Ok(())
                })?;
                let vals = [
                    r.blobs as usize,
                    r.intact as usize,
                    r.minmax as usize,
                    r.cut as usize,
                    r.cut_accepted as usize,
                    r.damaged as usize,
                    r.accepted as usize,
                    r.unsound as usize,
                    r.census_cut_odd as usize,
                    r.census_odd as usize,
                ];
                f1t_result_row(fcinfo, &vals, &[false; 10])
            }
            32 => {
                let oid = sift_cpg_arg_oid(fcinfo, 0);
                let sp = f1t_cstr(fcinfo, 1)?;
                let ss = core::ffi::CStr::from_ptr(sp).to_str().unwrap_or("");
                let sec = match ss {
                    "unit" => 0,
                    "chunk" => 1,
                    "schema" => 2,
                    _ => {
                        return Err(SiftError::invalid(format!(
                            "sift test: unknown section \"{ss}\""
                        )));
                    }
                };
                let maxunits = sift_cpg_arg_i32(fcinfo, 2);
                let mut tally = [0i64; 7];
                let mut flags = 0u32;
                with_test_scan(oid, ptr::null_mut(), TEST_NOWBUF, false, |sc| {
                    let (ts, schema) = (sc.ts, sc.schema);
                    if sec == 2 {
                        sift_rs_test_col_damage_step(
                            sec,
                            schema.cast(),
                            ptr::null_mut(),
                            0,
                            tally.as_mut_ptr(),
                            &mut flags,
                        )?;
                    } else {
                        let mut units = 0i64;
                        while units < i64::from(maxunits) {
                            let Some((seg, u)) = next_stored_unit(ts.cast())? else {
                                break;
                            };
                            units += 1;
                            sift_rs_test_col_damage_step(
                                sec,
                                schema.cast(),
                                seg.cast(),
                                u,
                                tally.as_mut_ptr(),
                                &mut flags,
                            )?;
                        }
                    }
                    Ok(())
                })?;
                let mut vals = [0usize; 8];
                for i in 0..7 {
                    vals[i] = tally[i] as usize;
                }
                vals[7] = flags as usize;
                f1t_result_row(fcinfo, &vals, &[false; 8])
            }
            33 => run_blob_damage(fcinfo, false),
            34 => run_blob_damage(fcinfo, true),
            35..=39 => run_section_damage(fcinfo, id - 35),
            41..=45 => {
                let oid = sift_cpg_arg_oid(fcinfo, 0);
                let mut rsi = ptr::null_mut();
                if id <= 43 {
                    host_result!(sift_cpg_srf_init(fcinfo, &mut rsi))?;
                }
                let preds = match id {
                    41 => f1t_cstr(fcinfo, 1)?,
                    42 => f1t_cstr(fcinfo, 2)?,
                    _ => c"".as_ptr().cast_mut(),
                };
                let flags = if id == 41 {
                    i64::from(sift_cpg_arg_i32(fcinfo, 2))
                } else if id >= 44 {
                    TEST_NOWBUF
                } else {
                    0
                };
                let mut out_d = 0usize;
                with_test_scan(oid, preds, flags, id == 44, |sc| {
                    let (ts, schema, src, qtcbs, unitcx, ncols) = (
                        sc.ts,
                        sc.schema,
                        sc.src,
                        sc.callbacks,
                        sc.unit,
                        sc.ncols as c_int,
                    );
                    match id {
                        41 => {
                            let scan = &*ts.cast::<crate::test::misc::TestScanRs>();
                            sift_rs_test_col_tids(
                                rsi.cast(),
                                src.cast(),
                                scan.top,
                                scan.ntop,
                                scan.grp,
                                scan.ngrp,
                                flags as c_int,
                                scan.sb_shift as u32,
                                qtcbs.cast(),
                            )
                        }
                        42 => {
                            let leaf = sift_cpg_arg_i32(fcinfo, 1);
                            host_result!(sift_rs_test_col_zones(
                                rsi.cast(),
                                src.cast(),
                                leaf,
                                qtcbs.cast()
                            ))
                        }
                        43 => {
                            let leaf = sift_cpg_arg_i32(fcinfo, 1);
                            let mask = sift_cpg_arg_i32(fcinfo, 2) as u32;
                            let (deftag, mixed) =
                                (sift_cpg_arg_i32(fcinfo, 3), sift_cpg_arg_bool(fcinfo, 4));
                            sift_rs_test_col_types(
                                rsi.cast(),
                                src.cast(),
                                ncols,
                                leaf,
                                mask,
                                deftag,
                                mixed,
                                qtcbs.cast(),
                            )
                        }
                        44 => {
                            let (dim, meas) =
                                (sift_cpg_arg_i32(fcinfo, 1), sift_cpg_arg_i32(fcinfo, 2));
                            let (mut u, mut a, mut ng, mut r, mut tot) =
                                (0i64, 0i64, 0i32, 0i64, 0i64);
                            sift_rs_test_col_pagg_fold(
                                src.cast(),
                                schema.cast(),
                                dim,
                                meas,
                                unitcx.cast(),
                                &mut u,
                                &mut a,
                                &mut ng,
                                &mut r,
                                &mut tot,
                                qtcbs.cast(),
                            )?;
                            out_d = store::fold_result(fcinfo, tot, u, a, ng, r)?;
                            Ok(())
                        }
                        _ => {
                            let (mut u, mut jn) = (0i64, 0i64);
                            host_result!(sift_rs_test_col_zone_flags(
                                src.cast(),
                                ncols,
                                &mut u,
                                &mut jn,
                                qtcbs.cast()
                            ))?;
                            out_d =
                                f1t_result_row(fcinfo, &[u as usize, jn as usize], &[false; 2])?;
                            Ok(())
                        }
                    }
                })?;
                Ok(out_d)
            }
            46 | 47 => crate::test::misc::run_col_read_or_counters(fcinfo, id == 47),
            48..=50 => crate::test::store::leaf_stats(fcinfo, i64::from(id - 48)),
            51 => {
                let (ac_p1, ac_p2, ac_p3, ac_p4, ac_p5, ac_i1) = {
                    let mut ac_p1 = Default::default();
                    let mut ac_p2 = Default::default();
                    let mut ac_p3 = Default::default();
                    let mut ac_p4 = Default::default();
                    let mut ac_p5 = Default::default();
                    let mut ac_i1 = Default::default();
                    host_result!(testing::sift_cm_test_json_array(
                        fcinfo.cast(),
                        &mut ac_p1,
                        &mut ac_p2,
                        &mut ac_p3,
                        &mut ac_p4,
                        &mut ac_p5,
                        &mut ac_i1
                    ))
                    .map(|()| (ac_p1, ac_p2, ac_p3, ac_p4, ac_p5, ac_i1))
                }?;
                let mut pk = ptr::null();
                let mut pk_len = 0u32;
                let mut ps = ptr::null();
                let mut ps_len = 0u32;
                host_result!(sift_cpg_arg_text(fcinfo, 3, &mut pk, &mut pk_len))?;
                host_result!(sift_cpg_arg_text(fcinfo, 7, &mut ps, &mut ps_len))?;
                store::json_roundtrip(
                    fcinfo.cast(),
                    ac_p5,
                    ac_p4,
                    (pk, pk_len),
                    (ps, ps_len),
                    super::shred::DynJsonbBatch {
                        jbs: ac_p1.cast(),
                        jblens: ac_p2.cast(),
                        nulls: ac_p3.cast(),
                        nelems: ac_i1 as c_int,
                    },
                )?;
                Ok(0)
            }
            52..=57 => {
                if id == 53 {
                    return store::shred_count(fcinfo);
                }
                if id == 57 {
                    let name = f1t_cstr(fcinfo, 0)?;
                    let (n, iters) = (sift_cpg_arg_i32(fcinfo, 1), sift_cpg_arg_i32(fcinfo, 2));
                    let rate = sift_rs_test_shred_kern_rate(name, n, iters)?;
                    return Ok(sift_cpg_f8_datum(rate));
                }
                let jb = host_out(Default::default(), |ac_res, eb| {
                    testing::sift_cm_test_json_arg(fcinfo.cast(), ac_res, eb)
                })?;
                let spec = f1t_cstr(fcinfo, 1)?;
                match id {
                    52 => {
                        let me = sift_cpg_arg_i32(fcinfo, 2) as u32;
                        let mb = sift_cpg_arg_i32(fcinfo, 3) as u32;
                        sift_rs_test_shred(fcinfo, jb, spec, me, mb)?;
                    }
                    54 => {
                        let att = f1t_cstr(fcinfo, 2)?;
                        sift_rs_test_shred_payloads(fcinfo, jb, spec, att)?;
                    }
                    55 => {
                        let mode = f1t_cstr(fcinfo, 2)?;
                        sift_rs_test_shred_recheck(fcinfo, jb, spec, mode)?;
                    }
                    _ => sift_rs_test_shred_summary(fcinfo, jb, spec)?,
                }
                Ok(0)
            }
            58 => {
                let (is_str, n, seed) = (
                    sift_cpg_arg_bool(fcinfo, 0),
                    sift_cpg_arg_i32(fcinfo, 1),
                    sift_cpg_arg_i32(fcinfo, 2),
                );
                let (mut framed, mut ab, mut bb, mut fail) = (0, 0u32, 0u32, 0);
                sift_rs_test_f2_framed_chunks(
                    is_str,
                    n,
                    seed,
                    &mut framed,
                    &mut ab,
                    &mut bb,
                    &mut fail,
                )?;
                let s = format!("{framed} {ab} {bb} {fail}");
                f1t_text_datum(&s)
            }
            59 => {
                let (n, seed) = (sift_cpg_arg_i32(fcinfo, 0), sift_cpg_arg_i32(fcinfo, 1));
                let mut fail = 0;
                host_result!(sift_rs_test_granule_point(n, seed, &mut fail))?;
                Ok(fail as usize)
            }
            60..=70 => {
                crate::test::store::run_store_alloc_cache(i64::from(id - 60), fcinfo, isnull)
            }
            71 => {
                let oid = sift_cpg_arg_oid(fcinfo, 0);
                let index = f1t_open_col(oid, ACCESS_SHARE, 0)?;
                let work = (|| -> Result<(), SiftError> {
                    let (pc_i0, pc_p2, pc_p3, pc_p4) = {
                        let mut pc_i0 = Default::default();
                        let mut pc_p2 = Default::default();
                        let mut pc_p3 = Default::default();
                        let mut pc_p4 = Default::default();
                        host_result!(testing::sift_cm_test_dir_parts(
                            fcinfo.cast(),
                            index,
                            &mut pc_i0,
                            &mut pc_p2,
                            &mut pc_p3,
                            &mut pc_p4
                        ))
                        .map(|()| (pc_i0, pc_p2, pc_p3, pc_p4))
                    }?;
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_test_part_bounds(
                        pc_p2.cast(),
                        index.cast(),
                        mcxt,
                        pc_p3.cast(),
                        pc_p4.cast(),
                        pc_i0 as c_int,
                        sift_cpg_f1t_rows_within,
                    )
                })();
                crate::pg_prim::sift_cpg_index_close(index.cast(), ACCESS_SHARE as c_int);
                work?;
                Ok(0)
            }
            72..=78 => crate::test::store::run_part_op(i64::from(id - 72), fcinfo),
            79 => crate::test::store::visibility_counts(fcinfo),
            _ => Ok(0),
        }
    }
}
