//! Unified Rust dispatcher for `SIFT_TESTING` Format 1 SQL functions (part A: counters,
//! segment inspection, damage tests, query/preagg tests, shred/granule tests, and misc core tests).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_arg_bool, sift_cpg_arg_cstr, sift_cpg_arg_i32, sift_cpg_arg_i64,
    sift_cpg_arg_oid, sift_cpg_arg_text, sift_cpg_cstr_to_text, sift_cpg_f8_datum,
    sift_cpg_mcxt_current, sift_cpg_srf_init,
};
use crate::r3_col_ffi::test_f1_sql_b::dispatch_part_b;
use crate::r3_col_ffi::test_granule::{sift_rs_test_f2_framed_chunks, sift_rs_test_granule_point};
use crate::r3_col_ffi::test_shred::{
    sift_rs_test_shred, sift_rs_test_shred_kern_rate, sift_rs_test_shred_payloads,
    sift_rs_test_shred_recheck, sift_rs_test_shred_summary,
};
use crate::r3_f1_bm_ffi::root::test_sql::{sift_rs_test_part_bounds, sift_rs_test_seg_inspect};
use crate::r3_f1_bm_ffi::seg::test_set_damage::{
    CBlobDamage, sift_rs_test_seg_span, sift_rs_test_unit_run_damage, sift_rs_test_unit_set_damage,
};
use crate::r3_f1_bm_ffi::seg::test_unit_cube_damage::{
    SiftTestDamageC, sift_rs_test_col_damage_step, sift_rs_test_unit_cube_damage,
};
use crate::r3_f1_ws_ffi::test_query::{
    sift_rs_test_col_pagg_fold, sift_rs_test_col_tids, sift_rs_test_col_types,
    sift_rs_test_col_zone_flags, sift_rs_test_col_zones,
};

pub(super) const TEST_NOWBUF: i64 = 1;
pub(super) const ACCESS_SHARE: i64 = 1;
pub(super) const ROW_EXCL: i64 = 3;

unsafe extern "C" {
    pub(super) fn sift_cpg_f1t_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_cpg_f1t_rows_within(
        seg: *mut crate::r3_f1_bm_ffi::seg::SiftColSegmentC,
        lo: *const sift_col_am::range::SiftBound,
        hi: *const sift_col_am::range::SiftBound,
        ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(super) const OP_COUNTER: i32 = 1;
pub(super) const OP_OPEN_COL_F1: i32 = 2;
pub(super) const OP_CLOSE_IDX: i32 = 3;
pub(super) const OP_DIR_READ: i32 = 4;
pub(super) const OP_DIR_PARTS_SRF: i32 = 5;
pub(super) const OP_TEST_SCAN_OPEN: i32 = 6;
pub(super) const OP_TEST_SCAN_NEXT: i32 = 7;
pub(super) const OP_TEST_SCAN_CLOSE: i32 = 8;
pub(super) const OP_FLIP_REFUSED: i32 = 9;
pub(super) const OP_CSEG_OPEN_CLOSE: i32 = 10;
pub(super) const OP_RESULT_ROW: i32 = 11;
pub(super) const OP_SHRED_ARGS: i32 = 12;
pub(super) const OP_MISC_CALL: i32 = 13;
pub(super) const OP_PART_OP: i32 = 14;
pub(super) const OP_VIS_COUNTS: i32 = 15;
pub(super) const OP_COL_READ_COUNTERS: i32 = 16;
pub(super) const OP_LEAF_PRE_STATS: i32 = 17;
pub(super) const OP_STORE_ALLOC_CACHE: i32 = 18;
pub(super) const OP_PAGG_FOLD_FINISH: i32 = 19;

pub(super) fn f1t_open_col(oid: u32, lock: i64, am_check: i64) -> Result<*mut c_void, SiftError> {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(oid);
    c.i[0] = lock;
    c.i[1] = am_check;
    cpg_call(sift_cpg_f1t_op, OP_OPEN_COL_F1, &mut c)?;
    Ok(c.p[0])
}

pub(super) fn f1t_close_idx(index: *mut c_void, lock: i64) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.i[0] = lock;
    cpg_call(sift_cpg_f1t_op, OP_CLOSE_IDX, &mut c)
}

pub(super) fn f1t_dir_read(
    index: *mut c_void,
) -> Result<(*mut c_void, *const c_void, c_int, u32), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    cpg_call(sift_cpg_f1t_op, OP_DIR_READ, &mut c)?;
    Ok((c.p[1], c.p[2], c.i[0] as c_int, c.u[0] as u32))
}

pub(super) fn f1t_result_row(
    fcinfo: *mut c_void,
    vals: &[usize],
    nulls: &[bool],
) -> Result<usize, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = fcinfo;
    c.p[1] = vals.as_ptr().cast_mut().cast();
    c.p[2] = nulls.as_ptr().cast_mut().cast();
    cpg_call(sift_cpg_f1t_op, OP_RESULT_ROW, &mut c)?;
    Ok(c.u[0] as usize)
}

pub(super) fn f1t_cstr(fcinfo: *mut c_void, i: c_int) -> Result<*mut c_char, SiftError> {
    let mut p = ptr::null_mut();
    host_try(|eb| unsafe { sift_cpg_arg_cstr(fcinfo, i, &mut p, eb) })?;
    Ok(p)
}

pub(super) fn f1t_text_datum(s: &str) -> Result<usize, SiftError> {
    let mut d = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast(), s.len() as c_int, &mut d, eb)
    })?;
    Ok(d)
}

pub(super) fn run_seg_srf(
    fcinfo: *mut c_void,
    which: c_int,
    am_check: i64,
    leaf: c_int,
    arg_i64: i64,
    sp: *const c_char,
    slen: u32,
    op_code: c_int,
) -> Result<(), SiftError> {
    let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let index = f1t_open_col(oid, ACCESS_SHARE, am_check)?;
    let mut rsi = ptr::null_mut();
    let res = (|| -> Result<(), SiftError> {
        host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
        if which == 10 {
            let mut mc = CpgCall::default();
            mc.p[0] = index;
            mc.i[0] = 1;
            cpg_call(sift_cpg_f1t_op, OP_MISC_CALL, &mut mc)?;
            if !mc.b[0] {
                return Ok(());
            }
        }
        let (_snap, segs, nsegs, _) = f1t_dir_read(index)?;
        let mcxt = unsafe { sift_cpg_mcxt_current() };
        host_try(|eb| unsafe {
            sift_rs_test_seg_inspect(
                which,
                rsi,
                index,
                mcxt,
                segs.cast(),
                nsegs,
                leaf,
                arg_i64,
                sp,
                slen,
                op_code,
                eb,
            )
        })
    })();
    let cr = f1t_close_idx(index, ACCESS_SHARE);
    res.and(cr)
}

pub(super) fn f1t_fc_op(
    op: i32,
    sub: i64,
    fcinfo: *mut c_void,
    isnull: Option<&mut bool>,
) -> Result<usize, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = fcinfo;
    c.i[0] = sub;
    cpg_call(sift_cpg_f1t_op, op, &mut c)?;
    if let Some(nul) = isnull {
        *nul = c.b[0];
    }
    Ok(c.u[0] as usize)
}

fn with_test_scan<F>(
    oid: u32,
    preds: *mut c_char,
    flags: i64,
    want_cx: bool,
    f: F,
) -> Result<(), SiftError>
where
    F: FnOnce(&CpgCall) -> Result<(), SiftError>,
{
    let mut sc = CpgCall::default();
    sc.u[0] = u64::from(oid);
    sc.p[0] = preds.cast();
    sc.i[0] = flags;
    sc.b[0] = want_cx;
    cpg_call(sift_cpg_f1t_op, OP_TEST_SCAN_OPEN, &mut sc)?;
    let ts = sc.p[0];
    let work = f(&sc);
    let mut cc = CpgCall::default();
    cc.p[0] = ts;
    let cr = cpg_call(sift_cpg_f1t_op, OP_TEST_SCAN_CLOSE, &mut cc);
    work.and(cr)
}

fn next_stored_unit(ts: *mut c_void) -> Result<Option<(*mut c_void, u32)>, SiftError> {
    loop {
        let mut nc = CpgCall::default();
        nc.p[0] = ts;
        cpg_call(sift_cpg_f1t_op, OP_TEST_SCAN_NEXT, &mut nc)?;
        if !nc.b[0] {
            return Ok(None);
        }
        if nc.b[1] {
            return Ok(Some((nc.p[1], nc.u[0] as u32)));
        }
    }
}

fn run_blob_damage(fcinfo: *mut c_void, is_run: bool) -> Result<usize, SiftError> {
    let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let maxunits = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
    let mut d = CBlobDamage::default();
    with_test_scan(oid, ptr::null_mut(), TEST_NOWBUF, false, |sc| {
        while d.blobs < i64::from(maxunits) {
            let Some((seg, u)) = next_stored_unit(sc.p[0])? else {
                break;
            };
            host_try(|eb| unsafe {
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

fn run_section_damage(fcinfo: *mut c_void, which: c_int) -> Result<usize, SiftError> {
    let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let stride = if which == 0 {
        1u64
    } else {
        unsafe { sift_cpg_arg_i32(fcinfo, 1) }.max(1) as u64
    };
    let index = f1t_open_col(oid, ACCESS_SHARE, 0)?;
    let (mut items, mut damaged, mut refused, mut unnoticed) = (0i64, 0i64, 0i64, 0i64);
    let work = (|| -> Result<(), SiftError> {
        let (_snap, segs, nsegs, _) = f1t_dir_read(index)?;
        let masks: [u8; 2] = [0x01, 0x80];
        for i in 0..nsegs {
            let mut oc = CpgCall::default();
            oc.p[0] = index;
            oc.p[1] = segs.cast_mut();
            oc.i[0] = i64::from(i);
            oc.b[0] = true;
            cpg_call(sift_cpg_f1t_op, OP_CSEG_OPEN_CLOSE, &mut oc)?;
            if !oc.b[1] {
                continue;
            }
            let seg = oc.p[2];
            let entry = oc.p[3];
            let (mut off, mut len, mut used, mut has) = (0u64, 0u64, ptr::null_mut::<u8>(), false);
            let sr = host_try(|eb| unsafe {
                sift_rs_test_seg_span(
                    which,
                    seg.cast(),
                    &mut off,
                    &mut len,
                    &mut used,
                    &mut has,
                    eb,
                )
            });
            let mut cl = CpgCall::default();
            cl.p[2] = seg;
            cl.b[0] = false;
            let cr = cpg_call(sift_cpg_f1t_op, OP_CSEG_OPEN_CLOSE, &mut cl);
            sr.and(cr)?;
            if !has {
                continue;
            }
            items += 1;
            for b in 0..len {
                let ub = if used.is_null() {
                    0
                } else {
                    unsafe { *used.add(b as usize) }
                };
                for &m in &masks {
                    if which != 0 && !(ub == 2 || (ub == 1 && b % stride == 0)) {
                        continue;
                    }
                    damaged += 1;
                    let mut fc = CpgCall::default();
                    fc.p[0] = index;
                    fc.p[1] = entry;
                    fc.u[0] = off + b;
                    fc.u[1] = u64::from(m);
                    fc.b[0] = which == 0;
                    cpg_call(sift_cpg_f1t_op, OP_FLIP_REFUSED, &mut fc)?;
                    if fc.b[1] {
                        refused += 1;
                    } else if which == 0 || ub != 0 {
                        unnoticed += 1;
                    }
                }
            }
        }
        Ok(())
    })();
    let cr = f1t_close_idx(index, ACCESS_SHARE);
    work.and(cr)?;
    let vals = [
        items as usize,
        damaged as usize,
        refused as usize,
        unnoticed as usize,
    ];
    f1t_result_row(fcinfo, &vals, &[false; 4])
}

/// Unified Rust entrypoint for all 138 `F1T_D` test SQL functions.
///
/// # Safety
/// `fcinfo`, `out_d`, `out_isnull`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_test_sql(
    id: i32,
    fcinfo: *mut c_void,
    out_d: *mut usize,
    out_isnull: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe {
            *out_d = 0;
            *out_isnull = false;
        }
        let d = if id >= 80 {
            dispatch_part_b(id, fcinfo, unsafe { &mut *out_isnull })?
        } else {
            dispatch_part_a(id, fcinfo, unsafe { &mut *out_isnull })?
        };
        unsafe { *out_d = d };
        Ok(())
    })
}

fn dispatch_part_a(id: i32, fcinfo: *mut c_void, isnull: &mut bool) -> Result<usize, SiftError> {
    if (0..=18).contains(&id) {
        let mut c = CpgCall::default();
        c.i[0] = i64::from(id);
        c.b[0] = id <= 11 && unsafe { sift_cpg_arg_bool(fcinfo, 0) };
        cpg_call(sift_cpg_f1t_op, OP_COUNTER, &mut c)?;
        return Ok(c.i[1] as usize);
    }
    match id {
        20..=30 => {
            let which = id - 20;
            let am = if which == 7 || which == 8 || which == 10 {
                1
            } else {
                0
            };
            let (mut leaf, mut arg64, mut sp, mut slen, mut opc) = (0, 0i64, ptr::null(), 0u32, 0);
            if which == 3 {
                leaf = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                host_try(|eb| unsafe { sift_cpg_arg_text(fcinfo, 2, &mut sp, &mut slen, eb) })?;
            } else if which == 4 {
                leaf = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                let op_p = f1t_cstr(fcinfo, 2)?;
                let op_s = unsafe { core::ffi::CStr::from_ptr(op_p) }
                    .to_str()
                    .unwrap_or("");
                opc = match op_s {
                    "eq" => 0,
                    "lt" => 2,
                    "le" => 3,
                    "gt" => 4,
                    "ge" => 5,
                    _ => 9,
                };
                host_try(|eb| unsafe { sift_cpg_arg_text(fcinfo, 3, &mut sp, &mut slen, eb) })?;
            } else if which == 5 {
                arg64 = unsafe { sift_cpg_arg_i64(fcinfo, 1) };
            } else if which == 6 {
                leaf = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            }
            run_seg_srf(fcinfo, which, am, leaf, arg64, sp, slen, opc)?;
            Ok(0)
        }
        31 => {
            let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
            let maxunits = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let rows = unsafe { sift_cpg_arg_bool(fcinfo, 2) };
            let mut r = SiftTestDamageC::default();
            with_test_scan(oid, ptr::null_mut(), TEST_NOWBUF, true, |sc| {
                let (ts, pagg, cx) = (sc.p[0], sc.p[2], sc.p[3].cast::<HostMemCtx>());
                while r.blobs < i64::from(maxunits) {
                    let Some((seg, u)) = next_stored_unit(ts)? else {
                        break;
                    };
                    host_try(|eb| unsafe {
                        sift_rs_test_unit_cube_damage(
                            seg.cast(),
                            u,
                            rows,
                            pagg.cast(),
                            cx,
                            &mut r,
                            eb,
                        )
                    })?;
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
            let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
            let sp = f1t_cstr(fcinfo, 1)?;
            let ss = unsafe { core::ffi::CStr::from_ptr(sp) }
                .to_str()
                .unwrap_or("");
            let sec = match ss {
                "unit" => 0,
                "chunk" => 1,
                "schema" => 2,
                _ => {
                    let mut ec = CpgCall::default();
                    ec.p[0] = sp.cast();
                    ec.i[0] = 2;
                    cpg_call(sift_cpg_f1t_op, OP_MISC_CALL, &mut ec)?;
                    -1
                }
            };
            let maxunits = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
            let mut tally = [0i64; 7];
            let mut flags = 0u32;
            with_test_scan(oid, ptr::null_mut(), TEST_NOWBUF, false, |sc| {
                let (ts, schema) = (sc.p[0], sc.p[1]);
                if sec == 2 {
                    host_try(|eb| unsafe {
                        sift_rs_test_col_damage_step(
                            sec,
                            schema.cast(),
                            ptr::null_mut(),
                            0,
                            tally.as_mut_ptr(),
                            &mut flags,
                            eb,
                        )
                    })?;
                } else {
                    let mut units = 0i64;
                    while units < i64::from(maxunits) {
                        let Some((seg, u)) = next_stored_unit(ts)? else {
                            break;
                        };
                        units += 1;
                        host_try(|eb| unsafe {
                            sift_rs_test_col_damage_step(
                                sec,
                                schema.cast(),
                                seg.cast(),
                                u,
                                tally.as_mut_ptr(),
                                &mut flags,
                                eb,
                            )
                        })?;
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
            let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
            let mut rsi = ptr::null_mut();
            if id <= 43 {
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
            }
            let preds = match id {
                41 => f1t_cstr(fcinfo, 1)?,
                42 => f1t_cstr(fcinfo, 2)?,
                _ => c"".as_ptr().cast_mut(),
            };
            let flags = if id == 41 {
                i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 2) })
            } else if id >= 44 {
                TEST_NOWBUF
            } else {
                0
            };
            let mut out_d = 0usize;
            with_test_scan(oid, preds, flags, id == 44, |sc| {
                let (ts, schema, src, qtcbs, unitcx, ncols) = (
                    sc.p[0],
                    sc.p[1],
                    sc.p[4],
                    sc.p[5],
                    sc.p[3],
                    sc.i[1] as c_int,
                );
                match id {
                    41 => {
                        let mut qc = CpgCall::default();
                        qc.p[0] = ts;
                        qc.i[0] = 3;
                        cpg_call(sift_cpg_f1t_op, OP_MISC_CALL, &mut qc)?;
                        host_try(|eb| unsafe {
                            sift_rs_test_col_tids(
                                rsi,
                                src,
                                qc.p[1].cast(),
                                qc.i[1] as c_int,
                                qc.p[2].cast(),
                                qc.i[2] as c_int,
                                flags as c_int,
                                qc.u[0] as u32,
                                qtcbs.cast(),
                                eb,
                            )
                        })
                    }
                    42 => {
                        let leaf = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                        host_try(|eb| unsafe {
                            sift_rs_test_col_zones(rsi, src, leaf, qtcbs.cast(), eb)
                        })
                    }
                    43 => {
                        let leaf = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                        let mask = unsafe { sift_cpg_arg_i32(fcinfo, 2) } as u32;
                        let deftag = unsafe { sift_cpg_arg_i32(fcinfo, 3) };
                        let mixed = unsafe { sift_cpg_arg_bool(fcinfo, 4) };
                        host_try(|eb| unsafe {
                            sift_rs_test_col_types(
                                rsi,
                                src,
                                ncols,
                                leaf,
                                mask,
                                deftag,
                                mixed,
                                qtcbs.cast(),
                                eb,
                            )
                        })
                    }
                    44 => {
                        let dim = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                        let meas = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
                        let (mut u, mut a, mut ng, mut r, mut tot) = (0i64, 0i64, 0i32, 0i64, 0i64);
                        host_try(|eb| unsafe {
                            sift_rs_test_col_pagg_fold(
                                src,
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
                                eb,
                            )
                        })?;
                        let mut fc = CpgCall::default();
                        fc.p[0] = fcinfo;
                        fc.i[0] = u;
                        fc.i[1] = a;
                        fc.i[2] = i64::from(ng);
                        fc.i[3] = r;
                        fc.i[4] = tot;
                        cpg_call(sift_cpg_f1t_op, OP_PAGG_FOLD_FINISH, &mut fc)?;
                        out_d = fc.u[0] as usize;
                        Ok(())
                    }
                    _ => {
                        let (mut u, mut jn) = (0i64, 0i64);
                        host_try(|eb| unsafe {
                            sift_rs_test_col_zone_flags(
                                src,
                                ncols,
                                &mut u,
                                &mut jn,
                                qtcbs.cast(),
                                eb,
                            )
                        })?;
                        out_d = f1t_result_row(fcinfo, &[u as usize, jn as usize], &[false; 2])?;
                        Ok(())
                    }
                }
            })?;
            Ok(out_d)
        }
        46 | 47 => f1t_fc_op(OP_COL_READ_COUNTERS, i64::from(id - 46), fcinfo, None),
        48..=50 => f1t_fc_op(OP_LEAF_PRE_STATS, i64::from(id - 48), fcinfo, None),
        51 => {
            let mut ac = CpgCall::default();
            ac.p[0] = fcinfo;
            ac.i[0] = 0;
            cpg_call(sift_cpg_f1t_op, OP_SHRED_ARGS, &mut ac)?;
            let mut pk = ptr::null();
            let mut pk_len = 0u32;
            let mut ps = ptr::null();
            let mut ps_len = 0u32;
            host_try(|eb| unsafe { sift_cpg_arg_text(fcinfo, 3, &mut pk, &mut pk_len, eb) })?;
            host_try(|eb| unsafe { sift_cpg_arg_text(fcinfo, 7, &mut ps, &mut ps_len, eb) })?;
            let eq_cb = ac.p[4];
            let mut sc = CpgCall::default();
            sc.p[0] = fcinfo;
            sc.p[1] = ac.p[1];
            sc.p[2] = ac.p[2];
            sc.p[3] = ac.p[3];
            sc.p[4] = eq_cb;
            sc.i[0] = 1;
            sc.i[1] = ac.i[1];
            sc.u[0] = pk as usize as u64;
            sc.u[1] = u64::from(pk_len);
            sc.u[2] = ps as usize as u64;
            sc.u[3] = u64::from(ps_len);
            cpg_call(sift_cpg_f1t_op, OP_SHRED_ARGS, &mut sc)?;
            Ok(0)
        }
        52..=57 => {
            if id == 53 {
                let mut ac = CpgCall::default();
                ac.p[0] = fcinfo;
                ac.i[0] = 2;
                cpg_call(sift_cpg_f1t_op, OP_SHRED_ARGS, &mut ac)?;
                return Ok(ac.i[1] as usize);
            }
            if id == 57 {
                let name = f1t_cstr(fcinfo, 0)?;
                let n = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
                let iters = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
                let mut rate = 0.0f64;
                host_try(|eb| unsafe {
                    sift_rs_test_shred_kern_rate(name, n, iters, &mut rate, eb)
                })?;
                return Ok(unsafe { sift_cpg_f8_datum(rate) });
            }
            let mut ac = CpgCall::default();
            ac.p[0] = fcinfo;
            ac.i[0] = 3;
            cpg_call(sift_cpg_f1t_op, OP_SHRED_ARGS, &mut ac)?;
            let jb = ac.p[1];
            let spec = f1t_cstr(fcinfo, 1)?;
            match id {
                52 => {
                    let me = unsafe { sift_cpg_arg_i32(fcinfo, 2) } as u32;
                    let mb = unsafe { sift_cpg_arg_i32(fcinfo, 3) } as u32;
                    host_try(|eb| unsafe { sift_rs_test_shred(fcinfo, jb, spec, me, mb, eb) })?;
                }
                54 => {
                    let att = f1t_cstr(fcinfo, 2)?;
                    host_try(|eb| unsafe {
                        sift_rs_test_shred_payloads(fcinfo, jb, spec, att, eb)
                    })?;
                }
                55 => {
                    let mode = f1t_cstr(fcinfo, 2)?;
                    host_try(|eb| unsafe {
                        sift_rs_test_shred_recheck(fcinfo, jb, spec, mode, eb)
                    })?;
                }
                _ => {
                    host_try(|eb| unsafe { sift_rs_test_shred_summary(fcinfo, jb, spec, eb) })?;
                }
            }
            Ok(0)
        }
        58 => {
            let is_str = unsafe { sift_cpg_arg_bool(fcinfo, 0) };
            let n = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let seed = unsafe { sift_cpg_arg_i32(fcinfo, 2) };
            let (mut framed, mut ab, mut bb, mut fail) = (0, 0u32, 0u32, 0);
            host_try(|eb| unsafe {
                sift_rs_test_f2_framed_chunks(
                    is_str,
                    n,
                    seed,
                    &mut framed,
                    &mut ab,
                    &mut bb,
                    &mut fail,
                    eb,
                )
            })?;
            let s = format!("{framed} {ab} {bb} {fail}");
            f1t_text_datum(&s)
        }
        59 => {
            let n = unsafe { sift_cpg_arg_i32(fcinfo, 0) };
            let seed = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let mut fail = 0;
            host_try(|eb| unsafe { sift_rs_test_granule_point(n, seed, &mut fail, eb) })?;
            Ok(fail as usize)
        }
        60..=70 => f1t_fc_op(
            OP_STORE_ALLOC_CACHE,
            i64::from(id - 60),
            fcinfo,
            Some(isnull),
        ),
        71 => {
            let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
            let index = f1t_open_col(oid, ACCESS_SHARE, 0)?;
            let work = (|| -> Result<(), SiftError> {
                let mut pc = CpgCall::default();
                pc.p[0] = fcinfo;
                pc.p[1] = index;
                cpg_call(sift_cpg_f1t_op, OP_DIR_PARTS_SRF, &mut pc)?;
                let mcxt = unsafe { sift_cpg_mcxt_current() };
                host_try(|eb| unsafe {
                    sift_rs_test_part_bounds(
                        pc.p[2],
                        index,
                        mcxt,
                        pc.p[3].cast(),
                        pc.p[4].cast(),
                        pc.i[0] as c_int,
                        sift_cpg_f1t_rows_within,
                        eb,
                    )
                })
            })();
            let cr = f1t_close_idx(index, ACCESS_SHARE);
            work.and(cr)?;
            Ok(0)
        }
        72..=78 => f1t_fc_op(OP_PART_OP, i64::from(id - 72), fcinfo, None),
        79 => f1t_fc_op(OP_VIS_COUNTS, 0, fcinfo, None),
        _ => Ok(0),
    }
}
