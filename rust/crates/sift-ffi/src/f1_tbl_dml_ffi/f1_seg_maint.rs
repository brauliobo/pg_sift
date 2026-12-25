//! Pure Rust Format 1 segment maintenance passes: dead-group drop, bulkdelete,
//! freeze, aborted-run collection, live-row count, and segment merge
//! (replacing `case 261` and `freeze_swap_cb` from `table_f1_seg_load_pg.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_c_prims::{
    CSiftColVerSum, MemoryContextSwitchTo, col_off, dir_off, f1_stor_a, f1_stor_b, f1_xact,
    mcxt_delete, mcxt_reset, ptr_at, rd_at, rel_off,
};
use crate::f1_tbl_dml_ffi::f1_core_gscan_ffi::{sift_rs_f1_freeze_apply, sift_rs_f1_xid_final};
use crate::f1_tbl_dml_ffi::f1_core_ops::{dir_pressure_rs, refresh_rs};
use crate::f1_tbl_dml_ffi::f1_gscan_exec::schema_of_rs as gscan_schema_of_rs;
use crate::f1_tbl_dml_ffi::f1_leaf::{
    CSiftTblAbortScan, CSiftTblKeyRuns, SIFT_COL_FORMAT_VERS, SIFT_COL_UNIT_MAX_ROWS,
    SIFT_SEG_DIRTY, SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE, SIFT_TBL_OPT_DEAD_REWRITE_PCT,
    SIFT_TBL_OPT_WRITE_BUFFER_LIMIT,
};
use crate::f1_tbl_dml_ffi::f1_seg_layout::{
    layout_of_rs, layout_policy_rs, pagg_spec_rs, seg_is_unfrozen, tbl_col_format_rs,
};
use crate::flip1_bm25::caches_api::sift_merge_pick;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_maint_inputs;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::tbl_maint_load::{
    CKeyRun, sift_rs_f1_freeze_dead_better, sift_rs_f1_freeze_pick_adjacent,
    sift_rs_f1_freeze_pick_smallest, sift_rs_f1_vac_group_final_unit,
    sift_rs_f1_vac_unfrozen_live_unit, sift_rs_f1_vac_unit_collect_aborted,
    sift_rs_f1_vac_unit_has_aborted,
};
use crate::r3_tbl2_ffi::pg_alloc_in;
use crate::r3_tbl2_ffi::tbl_opts_leaf::f1_opt_int_rs;

const SIFT_MERGE_FANIN: c_int = 8;
const SIFT_COL_FORMAT_MINOR_VAL: c_int = 15;
const NWORDS_UNIT: usize = (SIFT_COL_UNIT_MAX_ROWS + 63) / 64;

unsafe extern "C" {
    static sift_tbl_coalesce: bool;
    fn sift_pg_xid_precedes(a: u32, b: u32) -> bool;
}

#[repr(C)]
struct CFreezeArg {
    gens: *const u64,
    n: c_int,
}

#[repr(C)]
struct CDirChange {
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void),
    arg: *mut c_void,
    _pad0: [u8; 12],
    extra: c_int,
    _pad1: u32,
    nadd: c_int,
    _pad2: [u8; 16],
}

#[repr(C)]
struct CXidFinal {
    oldest: u32,
    xid: u32,
    final_ok: bool,
    _pad: [u8; 3],
}

#[repr(C)]
struct CMergePolicy {
    small: u64,
    fanin: c_int,
    _pad0: u32,
    dead: unsafe extern "C" fn(*mut c_void, *const CSiftSegEntry) -> bool,
    _rest: [u8; 32],
}

unsafe extern "C" fn no_dead_cb(_rel: *mut c_void, _e: *const CSiftSegEntry) -> bool {
    false
}

unsafe extern "C" fn freeze_swap_cb(
    _m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: `d` is `SiftDirectoryData *` (`nsegs` at 4, `segs` at 8); `arg` is `CFreezeArg *`.
    unsafe {
        let fa = &*arg.cast::<CFreezeArg>();
        let nsegs = rd_at::<c_int>(d, 4).max(0) as usize;
        if nsegs == 0 {
            return;
        }
        let segs = ptr_at(d, 8).cast::<CSiftSegEntry>();
        let mut sgens = vec![0u64; nsegs];
        let mut sfmts = vec![0u32; nsegs];
        let mut sflgs = vec![0u32; nsegs];
        let mut sresv = vec![0u32; nsegs];
        for i in 0..nsegs {
            let e = &*segs.add(i);
            sgens[i] = e.generation;
            sfmts[i] = u32::from(e.format);
            sflgs[i] = u32::from(e.flags);
            sresv[i] = e.reserved;
        }
        sift_rs_f1_freeze_apply(
            fa.gens,
            fa.n,
            sgens.as_ptr(),
            sfmts.as_ptr(),
            sflgs.as_mut_ptr(),
            sresv.as_mut_ptr(),
            nsegs as c_int,
        );
        for i in 0..nsegs {
            let e = &mut *segs.add(i);
            e.flags = sflgs[i] as u16;
            e.reserved = sresv[i];
        }
    }
}

#[inline]
pub(crate) unsafe fn dir_segs<'a>(st: *mut c_void) -> &'a [CSiftSegEntry] {
    // SAFETY: `st->dir` is a valid `SiftDirSnapshot *`.
    unsafe {
        let dir: *mut c_void = rd_at(st, rel_off::DIR);
        let n = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
        core::slice::from_raw_parts(ptr_at(dir, dir_off::SEGS).cast::<CSiftSegEntry>(), n)
    }
}

pub(crate) fn drop_dead_groups_rs(rel: *mut c_void, st: *mut c_void) -> Result<c_int, SiftError> {
    refresh_rs(rel, st)?;
    let segcx = f1_xact(23, &[ptr::null_mut()], &[], 0)?.u[0] as usize as *mut c_void;
    let mut gone: Vec<CSiftSegEntry> = Vec::new();
    let scan_res = (|| -> Result<(), SiftError> {
        let segs = unsafe { dir_segs(st) };
        for e in segs {
            let unf = seg_is_unfrozen(
                u32::from(e.kind),
                u32::from(e.flags),
                u32::from(e.format),
                e.reserved,
            );
            let dirty_nonscope = e.kind == SIFT_SEG_IMMUTABLE
                && (u32::from(e.flags) & SIFT_SEG_DIRTY) != 0
                && (u32::from(e.flags) & SIFT_SEG_SCOPE) == 0;
            if unf || dirty_nonscope {
                let seg = f1_stor_b(
                    10,
                    &[rel, (e as *const CSiftSegEntry).cast_mut().cast(), segcx],
                    &[],
                    0,
                )?
                .u[0] as usize as *mut c_void;
                let live = f1_stor_b(42, &[seg], &[], 0);
                let _ = f1_stor_b(11, &[seg], &[], 0);
                if live?.u[0] == 0 {
                    gone.push(*e);
                }
                mcxt_reset(segcx)?;
            }
        }
        Ok(())
    })();
    let _ = mcxt_delete(segcx);
    scan_res?;
    let n = gone.len() as c_int;
    if n > 0 {
        let mi = unsafe { sift_maint_inputs(rel, gone.as_ptr().cast(), n) };
        let desc =
            std::ffi::CString::new(format!("dropped {n} column segments without a live row of"))
                .unwrap();
        let now = f1_xact(26, &[], &[], 0)?.u[0];
        let _ = f1_stor_a(
            14,
            &[
                rel,
                ptr::null_mut(),
                mi.gens.cast(),
                ptr::null_mut(),
                mi.release.cast(),
                desc.as_ptr().cast_mut().cast(),
            ],
            &[mi.nrelease as u64, now, 0],
            i64::from(n),
        )?;
        refresh_rs(rel, st)?;
    }
    Ok(n)
}

fn with_cseg_in<T>(
    rel: *mut c_void,
    e: &CSiftSegEntry,
    cx: *mut c_void,
    f: impl FnOnce(*mut c_void) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let seg = f1_stor_b(
        10,
        &[rel, (e as *const CSiftSegEntry).cast_mut().cast(), cx],
        &[],
        0,
    )?
    .u[0] as usize as *mut c_void;
    let r = f(seg);
    let _ = f1_stor_b(11, &[seg], &[], 0);
    r
}

pub(crate) fn group_bulkdelete_rs(
    rel: *mut c_void,
    st: *mut c_void,
    cb: *mut c_void,
    state: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
) -> Result<i64, SiftError> {
    let segcx = f1_xact(23, &[ptr::null_mut()], &[], 0)?.u[0] as usize as *mut c_void;
    let mut stats = [0u8; 40];
    let res = (|| -> Result<(), SiftError> {
        let segs = unsafe { dir_segs(st) };
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE || e.sb_hi < sb_lo || e.sb_lo > sb_hi {
                continue;
            }
            with_cseg_in(rel, e, segcx, |seg| {
                let _ = f1_stor_b(43, &[seg, cb, state, stats.as_mut_ptr().cast()], &[], 0)?;
                Ok(())
            })?;
            mcxt_reset(segcx)?;
        }
        Ok(())
    })();
    let _ = mcxt_delete(segcx);
    res?;
    let removed: f64 = unsafe { rd_at(stats.as_ptr().cast(), 16) };
    Ok(removed as i64)
}

pub(crate) fn freeze_groups_rs(
    rel: *mut c_void,
    st: *mut c_void,
    oldest: u32,
) -> Result<c_int, SiftError> {
    refresh_rs(rel, st)?;
    let mut gens: Vec<u64> = Vec::new();
    let segs: Vec<CSiftSegEntry> = unsafe { dir_segs(st) }.to_vec();
    let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut live = vec![0u64; NWORDS_UNIT];
    for e in &segs {
        if !seg_is_unfrozen(
            u32::from(e.kind),
            u32::from(e.flags),
            u32::from(e.format),
            e.reserved,
        ) {
            continue;
        }
        let cx = f1_xact(22, &[ptr::null_mut()], &[], 1)?.u[0] as usize as *mut c_void;
        let old = unsafe { MemoryContextSwitchTo(cx) };
        let fin_res = (|| -> Result<bool, SiftError> {
            let seg = f1_stor_b(
                10,
                &[rel, (e as *const CSiftSegEntry).cast_mut().cast(), cx],
                &[],
                0,
            )?
            .u[0] as usize as *mut c_void;
            let step = (|| -> Result<bool, SiftError> {
                let vr = f1_stor_b(44, &[seg], &[], 0)?;
                let hi = vr.u[1] as u32;
                let mut fin = unsafe { sift_pg_xid_precedes(hi, oldest) };
                let nsb: u32 = unsafe { rd_at(seg, col_off::SEG_NSB) };
                let sbdir: *const u8 = unsafe { rd_at(seg, col_off::SEG_SBDIR) };
                let mut m = CXidFinal {
                    oldest,
                    xid: 0,
                    final_ok: false,
                    _pad: [0; 3],
                };
                for u in 0..nsb {
                    if !fin {
                        break;
                    }
                    let mut sum = CSiftColVerSum::default();
                    let dirty = f1_stor_b(45, &[seg], &[u64::from(u)], 0)?.u[0] != 0;
                    let _ = f1_stor_b(12, &[seg, (&raw mut sum).cast()], &[u64::from(u)], 0)?;
                    let nrows: u32 =
                        unsafe { rd_at(sbdir.add(u as usize * col_off::SBDIR_ELEM).cast(), 4) };
                    let mut has_live = !dirty;
                    if !has_live {
                        let _ =
                            f1_stor_b(46, &[seg, live.as_mut_ptr().cast()], &[u64::from(u)], 0)?;
                        let nw = (nrows as usize + 63) / 64;
                        has_live = live[..nw].iter().any(|&w| w != 0);
                    }
                    if !sum.any || !has_live {
                        continue;
                    }
                    let frozen_rows: bool = unsafe { rd_at((&raw const sum).cast(), 1) };
                    let xmin_lo: u32 = unsafe { rd_at((&raw const sum).cast(), 4) };
                    let xmin_hi: u32 = unsafe { rd_at((&raw const sum).cast(), 8) };
                    if !frozen_rows && xmin_lo == xmin_hi {
                        fin = unsafe { sift_rs_f1_xid_final((&raw mut m).cast(), xmin_lo, 0) };
                        continue;
                    }
                    let _ = f1_stor_b(
                        13,
                        &[seg, xm.as_mut_ptr().cast(), cm.as_mut_ptr().cast()],
                        &[u64::from(u)],
                        0,
                    )?;
                    let _ = f1_stor_b(46, &[seg, live.as_mut_ptr().cast()], &[u64::from(u)], 0)?;
                    fin = unsafe {
                        sift_rs_f1_vac_group_final_unit(xm.as_ptr(), live.as_ptr(), nrows, oldest)
                    };
                    let _ = f1_xact(24, &[], &[], 0)?;
                }
                Ok(fin)
            })();
            let _ = f1_stor_b(11, &[seg], &[], 0);
            step
        })();
        unsafe { MemoryContextSwitchTo(old) };
        let _ = mcxt_delete(cx);
        if fin_res? {
            gens.push(e.generation);
        }
    }
    let n = gens.len() as c_int;
    if n > 0 {
        let mut fa = CFreezeArg {
            gens: gens.as_ptr(),
            n,
        };
        let ch = CDirChange {
            fn_cb: freeze_swap_cb,
            arg: (&raw mut fa).cast(),
            _pad0: [0; 12],
            extra: 0,
            _pad1: 0,
            nadd: 0,
            _pad2: [0; 16],
        };
        let _ = f1_stor_a(2, &[rel, (&raw const ch).cast_mut().cast()], &[], 0)?;
        refresh_rs(rel, st)?;
    }
    Ok(n)
}

pub(crate) fn aborted_runs_rs(
    rel: *mut c_void,
    st: *mut c_void,
    runs: &mut CSiftTblKeyRuns,
    scan: &mut CSiftTblAbortScan,
    max_runs: c_int,
    sb_lo: &mut u32,
    sb_hi: &mut u32,
) -> Result<bool, SiftError> {
    let cx = f1_xact(22, &[ptr::null_mut()], &[], 1)?.u[0] as usize as *mut c_void;
    let old = unsafe { MemoryContextSwitchTo(cx) };
    let res = (|| -> Result<bool, SiftError> {
        let segs = unsafe { dir_segs(st) };
        let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut live = vec![0u64; NWORDS_UNIT];
        let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS];
        let mut tmp = vec![CKeyRun { lo: 0, hi: 0 }; SIFT_COL_UNIT_MAX_ROWS / 2 + 1];
        let mut done = true;
        while done && (scan.seg as usize) < segs.len() {
            let e = &segs[scan.seg as usize];
            if seg_is_unfrozen(
                u32::from(e.kind),
                u32::from(e.flags),
                u32::from(e.format),
                e.reserved,
            ) {
                let seg = f1_stor_b(
                    10,
                    &[rel, (e as *const CSiftSegEntry).cast_mut().cast(), cx],
                    &[],
                    0,
                )?
                .u[0] as usize as *mut c_void;
                let nsb: u32 = unsafe { rd_at(seg, col_off::SEG_NSB) };
                let sbdir: *const u8 = unsafe { rd_at(seg, col_off::SEG_SBDIR) };
                let step = (|| -> Result<(), SiftError> {
                    while scan.unit < nsb {
                        let u = scan.unit;
                        scan.unit += 1;
                        let mut sum = CSiftColVerSum::default();
                        let _ = f1_stor_b(12, &[seg, (&raw mut sum).cast()], &[u64::from(u)], 0)?;
                        if sum.any {
                            let nrows: u32 = unsafe {
                                rd_at(sbdir.add(u as usize * col_off::SBDIR_ELEM).cast(), 4)
                            };
                            let _ = f1_stor_b(
                                13,
                                &[seg, xm.as_mut_ptr().cast(), cm.as_mut_ptr().cast()],
                                &[u64::from(u)],
                                0,
                            )?;
                            let _ = f1_stor_b(
                                46,
                                &[seg, live.as_mut_ptr().cast()],
                                &[u64::from(u)],
                                0,
                            )?;
                            if unsafe {
                                sift_rs_f1_vac_unit_has_aborted(xm.as_ptr(), live.as_ptr(), nrows)
                            } {
                                let _ = f1_stor_b(
                                    47,
                                    &[seg, keys.as_mut_ptr().cast()],
                                    &[u64::from(u)],
                                    0,
                                )?;
                                let nr = unsafe {
                                    sift_rs_f1_vac_unit_collect_aborted(
                                        xm.as_ptr(),
                                        live.as_ptr(),
                                        keys.as_ptr(),
                                        nrows,
                                        tmp.as_mut_ptr(),
                                        tmp.len(),
                                    )
                                };
                                for r in 0..nr {
                                    if runs.n == runs.cap {
                                        let new_cap = (runs.cap * 2).max(64);
                                        let new_buf = pg_alloc_in(
                                            runs.mcxt.cast(),
                                            (new_cap as usize) * size_of::<[u64; 2]>(),
                                            false,
                                        )?
                                        .cast::<[u64; 2]>();
                                        if !runs.run.is_null() && runs.n > 0 {
                                            unsafe {
                                                ptr::copy_nonoverlapping(
                                                    runs.run,
                                                    new_buf,
                                                    runs.n as usize,
                                                )
                                            };
                                        }
                                        runs.run = new_buf;
                                        runs.cap = new_cap;
                                    }
                                    unsafe {
                                        *runs.run.add(runs.n as usize) = [tmp[r].lo, tmp[r].hi];
                                    }
                                    runs.n += 1;
                                }
                                let usb = f1_stor_b(48, &[seg], &[u64::from(u)], 0)?.u[0] as u32;
                                *sb_lo = (*sb_lo).min(usb);
                                *sb_hi = (*sb_hi).max(usb);
                            }
                        }
                        let _ = f1_xact(24, &[], &[], 0)?;
                        if runs.n >= max_runs {
                            done = false;
                            break;
                        }
                    }
                    Ok(())
                })();
                let _ = f1_stor_b(11, &[seg], &[], 0);
                step?;
                if !done {
                    break;
                }
            }
            scan.seg += 1;
            scan.unit = 0;
        }
        Ok(done)
    })();
    unsafe { MemoryContextSwitchTo(old) };
    let _ = mcxt_delete(cx);
    res
}

pub(crate) fn group_live_rows_rs(rel: *mut c_void, st: *mut c_void) -> Result<f64, SiftError> {
    let segcx = f1_xact(23, &[ptr::null_mut()], &[], 0)?.u[0] as usize as *mut c_void;
    let mut total = 0.0f64;
    let res = (|| -> Result<(), SiftError> {
        let segs = unsafe { dir_segs(st) };
        let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut live = vec![0u64; NWORDS_UNIT];
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            if seg_is_unfrozen(
                u32::from(e.kind),
                u32::from(e.flags),
                u32::from(e.format),
                e.reserved,
            ) {
                let cx = f1_xact(22, &[ptr::null_mut()], &[], 1)?.u[0] as usize as *mut c_void;
                let old = unsafe { MemoryContextSwitchTo(cx) };
                let step = (|| -> Result<(), SiftError> {
                    let seg = f1_stor_b(
                        10,
                        &[rel, (e as *const CSiftSegEntry).cast_mut().cast(), cx],
                        &[],
                        0,
                    )?
                    .u[0] as usize as *mut c_void;
                    let inner = (|| -> Result<(), SiftError> {
                        let nsb: u32 = unsafe { rd_at(seg, col_off::SEG_NSB) };
                        let sbdir: *const u8 = unsafe { rd_at(seg, col_off::SEG_SBDIR) };
                        for u in 0..nsb {
                            let mut sum = CSiftColVerSum::default();
                            let _ =
                                f1_stor_b(12, &[seg, (&raw mut sum).cast()], &[u64::from(u)], 0)?;
                            let _ = f1_stor_b(
                                46,
                                &[seg, live.as_mut_ptr().cast()],
                                &[u64::from(u)],
                                0,
                            )?;
                            if sum.any {
                                let _ = f1_stor_b(
                                    13,
                                    &[seg, xm.as_mut_ptr().cast(), cm.as_mut_ptr().cast()],
                                    &[u64::from(u)],
                                    0,
                                )?;
                            }
                            let nrows: u32 = unsafe {
                                rd_at(sbdir.add(u as usize * col_off::SBDIR_ELEM).cast(), 4)
                            };
                            total += unsafe {
                                sift_rs_f1_vac_unfrozen_live_unit(
                                    xm.as_ptr(),
                                    live.as_ptr(),
                                    nrows,
                                    sum.any,
                                )
                            } as f64;
                            let _ = f1_xact(24, &[], &[], 0)?;
                        }
                        Ok(())
                    })();
                    let _ = f1_stor_b(11, &[seg], &[], 0);
                    inner
                })();
                unsafe { MemoryContextSwitchTo(old) };
                let _ = mcxt_delete(cx);
                step?;
            } else {
                let seg = f1_stor_b(
                    10,
                    &[rel, (e as *const CSiftSegEntry).cast_mut().cast(), segcx],
                    &[],
                    0,
                )?
                .u[0] as usize as *mut c_void;
                let lr = f1_stor_b(42, &[seg], &[], 0);
                let _ = f1_stor_b(11, &[seg], &[], 0);
                total += lr?.u[0] as f64;
                mcxt_reset(segcx)?;
            }
        }
        Ok(())
    })();
    let _ = mcxt_delete(segcx);
    res?;
    Ok(total)
}

pub(crate) fn merge_rs(rel: *mut c_void, st: *mut c_void, oldest: u32) -> Result<u64, SiftError> {
    let l = layout_of_rs(rel, st)?;
    refresh_rs(rel, st)?;
    let opts: *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs =
        unsafe { rd_at(st, rel_off::OPTS) };
    let wbuf_kb = f1_opt_int_rs(opts, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
    let dead_pct = f1_opt_int_rs(opts, SIFT_TBL_OPT_DEAD_REWRITE_PCT);
    let pressure = dir_pressure_rs(st);
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let segs: Vec<CSiftSegEntry> = unsafe { dir_segs(st) }.to_vec();
    let l_schema: *const c_void = unsafe { rd_at(l.cast(), 0) };
    let l_hash: u64 = unsafe { rd_at(l_schema, col_off::SCHEMA_HASH) };
    let mut sel = vec![CSiftSegEntry::default(); segs.len().max(1)];
    let pol = CMergePolicy {
        small: (wbuf_kb as u64) * 1024,
        fanin: SIFT_MERGE_FANIN,
        _pad0: 0,
        dead: no_dead_cb,
        _rest: [0; 32],
    };
    let mut n = unsafe {
        sift_merge_pick(
            rel,
            (&raw const pol).cast(),
            dir.cast(),
            false,
            sel.as_mut_ptr().cast(),
        )
    };
    if n == 0 {
        let (mut bd, mut bdocs) = (0u64, 1u64);
        let segcx = f1_xact(23, &[ptr::null_mut()], &[], 0)?.u[0] as usize as *mut c_void;
        let scan_r = (|| -> Result<(), SiftError> {
            for e in &segs {
                if e.kind != SIFT_SEG_IMMUTABLE || (u32::from(e.flags) & SIFT_SEG_DIRTY) == 0 {
                    continue;
                }
                let sc = gscan_schema_of_rs(rel, st, e)?;
                if unsafe { rd_at::<u64>(sc, col_off::SCHEMA_HASH) } != l_hash {
                    continue;
                }
                let lr = with_cseg_in(rel, e, segcx, |seg| f1_stor_b(42, &[seg], &[], 0))?;
                let dead = e.ndocs.saturating_sub(lr.u[0]);
                mcxt_reset(segcx)?;
                if sift_rs_f1_freeze_dead_better(dead, e.ndocs, dead_pct, bd, bdocs) {
                    sel[0] = *e;
                    bd = dead;
                    bdocs = e.ndocs;
                    n = 1;
                }
            }
            Ok(())
        })();
        let _ = mcxt_delete(segcx);
        scan_r?;
    }
    let collect_matching = |segs: &[CSiftSegEntry]| -> Result<Vec<CSiftSegEntry>, SiftError> {
        let mut out = Vec::new();
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let sc = gscan_schema_of_rs(rel, st, e)?;
                if unsafe { rd_at::<u64>(sc, col_off::SCHEMA_HASH) } == l_hash {
                    out.push(*e);
                }
            }
        }
        Ok(out)
    };
    if n <= 1 && unsafe { sift_tbl_coalesce } {
        let mut all = collect_matching(&segs)?;
        if !all.is_empty() {
            n = unsafe {
                sift_rs_f1_freeze_pick_adjacent(
                    all.as_mut_ptr(),
                    all.len() as c_int,
                    (wbuf_kb as u64) * 1024 / 2,
                    sel.as_mut_ptr(),
                    n,
                )
            };
        }
    }
    if n == 0 && pressure {
        let mut cand = collect_matching(&segs)?;
        if !cand.is_empty() {
            n = unsafe {
                sift_rs_f1_freeze_pick_smallest(
                    cand.as_mut_ptr(),
                    cand.len() as c_int,
                    sel.as_mut_ptr(),
                )
            };
        }
    }
    let (mut bytes, mut any_v) = (0u64, false);
    for e in &sel[..(n.max(0) as usize)] {
        let sc = gscan_schema_of_rs(rel, st, e)?;
        if unsafe { rd_at::<u64>(sc, col_off::SCHEMA_HASH) } != l_hash {
            n = 0;
            break;
        }
        bytes += e.bytes;
        any_v |= seg_is_unfrozen(
            u32::from(e.kind),
            u32::from(e.flags),
            u32::from(e.format),
            e.reserved,
        );
    }
    if n > 0 {
        let mut spec = vec![0u8; 3512];
        pagg_spec_rs(rel, l_schema, spec.as_mut_ptr().cast())?;
        let policy = layout_policy_rs(rel, l.cast())?;
        let mut fin = CXidFinal {
            oldest,
            xid: 0,
            final_ok: false,
            _pad: [0; 3],
        };
        let fmt = tbl_col_format_rs(any_v);
        let _ = crate::r3_tbl2_ffi::tbl_leaf::tbl_call(
            crate::f1_tbl_dml_ffi::f1_c_prims::OP_F1_STOR_B,
            &[
                rel,
                l_schema.cast_mut(),
                policy,
                spec.as_mut_ptr().cast(),
                sel.as_mut_ptr().cast(),
                sift_rs_f1_xid_final as *mut c_void,
                (&raw mut fin).cast(),
            ],
            &[],
            &[49, i64::from(n), i64::from(fmt)],
        )?;
        refresh_rs(rel, st)?;
        return Ok(bytes);
    }
    let _ = INVALID_BLOCK_NUMBER;
    Ok(0)
}
