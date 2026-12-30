use crate::bm25::caches_api::sift_merge_pick;
use crate::consts::SIFT_MERGE_FANIN;
use crate::dml::c_prims::{
    CSiftColVerSum, col_off, dir_off, mcxt_delete, mcxt_reset, ptr_at, rd_at, rel_off,
};
use crate::dml::core::{dir_pressure_rs, refresh_rs};
use crate::dml::core_gscan::{sift_rs_f1_freeze_apply, sift_rs_f1_xid_final};
use crate::dml::gscan_exec::schema_of_rs as gscan_schema_of_rs;
use crate::dml::leaf::{
    CSiftTblAbortScan, CSiftTblKeyRuns, SIFT_COL_UNIT_MAX_ROWS, SIFT_SEG_DIRTY, SIFT_SEG_IMMUTABLE,
    SIFT_SEG_SCOPE, SIFT_TBL_OPT_DEAD_REWRITE_PCT, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT,
};
use crate::dml::maint_load::{
    CKeyRun, sift_rs_f1_freeze_dead_better, sift_rs_f1_freeze_pick_adjacent,
    sift_rs_f1_freeze_pick_smallest, sift_rs_f1_vac_group_final_unit,
    sift_rs_f1_vac_unfrozen_live_unit, sift_rs_f1_vac_unit_collect_aborted,
    sift_rs_f1_vac_unit_has_aborted,
};
use crate::dml::seg_layout::{
    layout_of_rs, layout_policy_rs, pagg_spec_rs, seg_is_unfrozen, tbl_col_format_rs,
};
use crate::host::sift_maint_inputs;
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::f1_opt_int_rs;
use crate::table::common::pg_alloc_in;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
const NWORDS_UNIT: usize = SIFT_COL_UNIT_MAX_ROWS.div_ceil(512) * 8;
use crate::dml::load_ring::CDirChange;
use crate::table::lock::tier1_settle::sift_pg_xid_precedes;
use sift_pg_table::f2::leaf_fast::SIFT_TBL_COALESCE;
#[repr(C)]
struct CFreezeArg {
    gens: *const u64,
    n: c_int,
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
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let fa = &*arg.cast::<CFreezeArg>();
            let nsegs = rd_at::<c_int>(d, 4).max(0) as usize;
            if nsegs == 0 {
                return;
            }
            let segs = ptr_at(d.cast(), 8).cast::<CSiftSegEntry>();
            let mut sgens = vec![0u64; nsegs];
            let mut sfmts = vec![0u32; nsegs];
            let mut sflgs = vec![0u32; nsegs];
            let mut sresv = vec![0u32; nsegs];
            for (i, e) in opt_slice(segs, nsegs).iter().enumerate() {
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
                nsegs as i32,
            );
            for i in 0..nsegs {
                let e = &mut *segs.add(i);
                e.flags = sflgs[i] as u16;
                e.reserved = sresv[i];
            }
        }
    })
}
#[inline]
pub(crate) unsafe fn dir_segs<'a>(st: *mut sift_abi::HostTableState) -> &'a [CSiftSegEntry] {
    unsafe {
        let dir: *mut c_void = rd_at(st, rel_off::DIR);
        let n = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
        {
            let ptr: *const CSiftSegEntry = ptr_at(dir.cast(), dir_off::SEGS).cast();
            crate::guard::opt_slice(ptr, n)
        }
    }
}
pub(crate) fn drop_dead_groups_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<c_int, SiftError> {
    unsafe {
        refresh_rs(rel, st)?;
        let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
        let mut gone: Vec<CSiftSegEntry> = Vec::new();
        let scan_res = (|| -> Result<(), SiftError> {
            let segs = dir_segs(st);
            for e in segs {
                let unf = seg_is_unfrozen(
                    u32::from(e.kind),
                    u32::from(e.flags),
                    u32::from(e.format),
                    e.reserved,
                );
                let dirty_nonscope = e.kind == SIFT_SEG_IMMUTABLE
                    && (u32::from(e.flags) & SIFT_SEG_DIRTY as u32) != 0
                    && (u32::from(e.flags) & SIFT_SEG_SCOPE as u32) == 0;
                if unf || dirty_nonscope {
                    let seg = crate::dml::stor_direct::cseg_open(
                        rel.cast(),
                        core::ptr::from_ref(e).cast(),
                        segcx.cast(),
                    )?;
                    let live = crate::dml::stor_direct::cseg_live_rows(seg);
                    let _ = crate::dml::stor_direct::cseg_close(seg);
                    if live? == 0 {
                        gone.push(*e);
                    }
                    mcxt_reset(segcx.cast())?;
                }
            }
            Ok(())
        })();
        let _ = mcxt_delete(segcx.cast());
        scan_res?;
        let n = gone.len() as i32;
        if n > 0 {
            let mi = sift_maint_inputs(rel, gone.as_ptr(), n);
            let desc = sift_pg_base::cstr::cstring_lossy(format!(
                "dropped {n} column segments without a live row of"
            ));
            let now = crate::table::f2::leaf_fast::timestamp()?;
            crate::table::f2::pg::maint_replace(
                rel,
                ptr::null_mut(),
                mi.gens.cast(),
                ptr::null_mut(),
                mi.release.cast(),
                desc.as_ptr().cast_mut(),
                mi.nrelease,
                now as i64,
                0,
                n,
            )?;
            refresh_rs(rel, st)?;
        }
        Ok(n)
    }
}
fn with_cseg_in<T>(
    rel: *mut sift_abi::HostRel,
    e: &CSiftSegEntry,
    cx: *mut sift_abi::HostMemCtx,
    f: impl FnOnce(*mut sift_pg_col::host::types::SiftColSegmentC) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let seg = crate::dml::stor_direct::cseg_open(rel.cast(), core::ptr::from_ref(e).cast(), cx)?;
    let r = f(seg);
    let _ = crate::dml::stor_direct::cseg_close(seg);
    r
}
pub(crate) fn group_bulkdelete_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    cb: *mut c_void,
    state: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
) -> Result<i64, SiftError> {
    unsafe {
        let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
        let mut stats = [0u8; 40];
        let res = (|| -> Result<(), SiftError> {
            let segs = dir_segs(st);
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE || e.sb_hi < sb_lo || e.sb_lo > sb_hi {
                    continue;
                }
                with_cseg_in(rel, e, segcx.cast(), |seg| {
                    crate::dml::stor_direct::cseg_bulkdelete(
                        seg,
                        cb,
                        state,
                        stats.as_mut_ptr().cast(),
                    )?;
                    Ok(())
                })?;
                mcxt_reset(segcx.cast())?;
            }
            Ok(())
        })();
        let _ = mcxt_delete(segcx.cast());
        res?;
        let removed: f64 = rd_at(stats.as_ptr(), 16);
        Ok(removed as i64)
    }
}
pub(crate) fn freeze_groups_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
) -> Result<c_int, SiftError> {
    unsafe {
        refresh_rs(rel, st)?;
        let mut gens: Vec<u64> = Vec::new();
        let segs: Vec<CSiftSegEntry> = dir_segs(st).to_vec();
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
            let cx = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            let fin_res = (|| -> Result<bool, SiftError> {
                let seg = crate::dml::stor_direct::cseg_open(
                    rel.cast(),
                    core::ptr::from_ref(e).cast(),
                    cx.cast(),
                )?;
                let step = (|| -> Result<bool, SiftError> {
                    let vr = crate::dml::stor_direct::version_range(seg)?;
                    let hi = vr.high as u32;
                    let mut fin = sift_pg_xid_precedes(hi, oldest);
                    let nsb: u32 = rd_at(seg, col_off::SEG_NSB);
                    let sbdir: *const u8 = rd_at(seg, col_off::SEG_SBDIR);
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
                        let dirty = crate::table::f2::pg::segment_dirty(seg.cast(), u)?;
                        crate::dml::stor_direct::cseg_ver_sum(
                            seg,
                            (&raw mut sum).cast(),
                            u64::from(u),
                        )?;
                        let nrows: u32 = rd_at(sbdir.add(u as usize * col_off::SBDIR_ELEM), 4);
                        let mut has_live = !dirty;
                        if !has_live {
                            crate::dml::stor_direct::cseg_live(
                                seg,
                                live.as_mut_ptr().cast(),
                                u64::from(u),
                            )?;
                            let nw = (nrows as usize + 63) / 64;
                            has_live = live[..nw].iter().any(|&w| w != 0);
                        }
                        if !sum.any || !has_live {
                            continue;
                        }
                        let frozen_rows: bool = rd_at(&raw const sum, 1);
                        let xmin_lo: u32 = rd_at(&raw const sum, 4);
                        let xmin_hi: u32 = rd_at(&raw const sum, 8);
                        if !frozen_rows && xmin_lo == xmin_hi {
                            fin = sift_rs_f1_xid_final((&raw mut m).cast(), xmin_lo, 0);
                            continue;
                        }
                        unit_versions(seg, u, &mut xm, &mut cm, &mut live)?;
                        fin = sift_rs_f1_vac_group_final_unit(
                            opt_slice(xm.as_ptr(), nrows as usize),
                            live.as_ptr(),
                            nrows,
                            oldest,
                        );
                        crate::table::f2::leaf_fast::check_interrupts()?;
                    }
                    Ok(fin)
                })();
                let _ = crate::dml::stor_direct::cseg_close(seg);
                step
            })();
            drop(_old_mcxt);
            let _ = mcxt_delete(cx.cast());
            if fin_res? {
                gens.push(e.generation);
            }
        }
        let n = gens.len() as i32;
        if n > 0 {
            let mut fa = CFreezeArg {
                gens: gens.as_ptr(),
                n,
            };
            let ch = CDirChange::new(freeze_swap_cb, (&raw mut fa).cast(), 0);
            crate::table::f2::pg::dir_update(
                rel,
                (&raw const ch)
                    .cast::<sift_abi::handles::SiftDirChange>()
                    .cast_mut(),
            )?;
            refresh_rs(rel, st)?;
        }
        Ok(n)
    }
}
pub(crate) fn aborted_runs_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    runs: &mut CSiftTblKeyRuns,
    scan: &mut CSiftTblAbortScan,
    max_runs: c_int,
    sb_lo: &mut u32,
    sb_hi: &mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        let cx = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let res = (|| -> Result<bool, SiftError> {
            let segs = dir_segs(st);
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
                    let seg = crate::dml::stor_direct::cseg_open(
                        rel.cast(),
                        core::ptr::from_ref(e).cast(),
                        cx.cast(),
                    )?;
                    let nsb: u32 = rd_at(seg, col_off::SEG_NSB);
                    let sbdir: *const u8 = rd_at(seg, col_off::SEG_SBDIR);
                    let step = (|| -> Result<(), SiftError> {
                        while scan.unit < nsb {
                            let u = scan.unit;
                            scan.unit += 1;
                            let mut sum = CSiftColVerSum::default();
                            crate::dml::stor_direct::cseg_ver_sum(
                                seg,
                                (&raw mut sum).cast(),
                                u64::from(u),
                            )?;
                            if sum.any {
                                let nrows: u32 =
                                    rd_at(sbdir.add(u as usize * col_off::SBDIR_ELEM), 4);
                                unit_versions(seg, u, &mut xm, &mut cm, &mut live)?;
                                if sift_rs_f1_vac_unit_has_aborted(
                                    opt_slice(xm.as_ptr(), nrows as usize),
                                    live.as_ptr(),
                                    nrows,
                                ) {
                                    crate::dml::stor_direct::cseg_unit_keys(
                                        seg,
                                        keys.as_mut_ptr().cast(),
                                        u64::from(u),
                                    )?;
                                    let nr = sift_rs_f1_vac_unit_collect_aborted(
                                        opt_slice(xm.as_ptr(), nrows as usize),
                                        live.as_ptr(),
                                        opt_slice(keys.as_ptr(), nrows as usize),
                                        nrows,
                                        tmp.as_mut_ptr(),
                                        tmp.len(),
                                    );
                                    for r in 0..nr {
                                        if runs.n == runs.cap {
                                            let new_cap = (runs.cap * 2).max(64);
                                            let new_buf = pg_alloc_in(
                                                runs.mcxt,
                                                (new_cap as usize) * size_of::<[u64; 2]>(),
                                                false,
                                            )?
                                            .cast::<[u64; 2]>();
                                            if !runs.run.is_null() && runs.n > 0 {
                                                sift_pg_base::guard::copy_opt(
                                                    runs.run,
                                                    new_buf,
                                                    runs.n.max(0) as usize,
                                                );
                                            }
                                            runs.run = new_buf;
                                            runs.cap = new_cap;
                                        }
                                        *runs.run.add(runs.n as usize) = [tmp[r].lo, tmp[r].hi];
                                        runs.n += 1;
                                    }
                                    let usb = crate::table::f2::pg::unit_sb(seg.cast(), u)?;
                                    *sb_lo = (*sb_lo).min(usb);
                                    *sb_hi = (*sb_hi).max(usb);
                                }
                            }
                            crate::table::f2::leaf_fast::check_interrupts()?;
                            if runs.n >= max_runs {
                                done = false;
                                break;
                            }
                        }
                        Ok(())
                    })();
                    let _ = crate::dml::stor_direct::cseg_close(seg);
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
        drop(_old_mcxt);
        let _ = mcxt_delete(cx.cast());
        res
    }
}
pub(crate) fn group_live_rows_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<f64, SiftError> {
    unsafe {
        let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
        let mut total = 0.0f64;
        let res = (|| -> Result<(), SiftError> {
            let segs = dir_segs(st);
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
                    let cx = core::ptr::with_exposed_provenance_mut::<u8>(
                        crate::table::f2::pg::alloc_context(ptr::null_mut(), true)? as usize,
                    );
                    let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                    let step = (|| -> Result<(), SiftError> {
                        let seg = crate::dml::stor_direct::cseg_open(
                            rel.cast(),
                            core::ptr::from_ref(e).cast(),
                            cx.cast(),
                        )?;
                        let inner = (|| -> Result<(), SiftError> {
                            let nsb: u32 = rd_at(seg, col_off::SEG_NSB);
                            let sbdir: *const u8 = rd_at(seg, col_off::SEG_SBDIR);
                            for u in 0..nsb {
                                let mut sum = CSiftColVerSum::default();
                                crate::dml::stor_direct::cseg_ver_sum(
                                    seg,
                                    (&raw mut sum).cast(),
                                    u64::from(u),
                                )?;
                                crate::dml::stor_direct::cseg_live(
                                    seg,
                                    live.as_mut_ptr().cast(),
                                    u64::from(u),
                                )?;
                                if sum.any {
                                    crate::dml::stor_direct::cseg_ver_unit(
                                        seg,
                                        xm.as_mut_ptr().cast(),
                                        cm.as_mut_ptr().cast(),
                                        u64::from(u),
                                    )?;
                                }
                                let nrows: u32 =
                                    rd_at(sbdir.add(u as usize * col_off::SBDIR_ELEM), 4);
                                total += sift_rs_f1_vac_unfrozen_live_unit(
                                    xm.as_ptr(),
                                    live.as_ptr(),
                                    nrows,
                                    sum.any,
                                ) as f64;
                                crate::table::f2::leaf_fast::check_interrupts()?;
                            }
                            Ok(())
                        })();
                        let _ = crate::dml::stor_direct::cseg_close(seg);
                        inner
                    })();
                    drop(_old_mcxt);
                    let _ = mcxt_delete(cx.cast());
                    step?;
                } else {
                    let seg = crate::dml::stor_direct::cseg_open(
                        rel.cast(),
                        core::ptr::from_ref(e).cast(),
                        segcx.cast(),
                    )?;
                    let lr = crate::dml::stor_direct::cseg_live_rows(seg);
                    let _ = crate::dml::stor_direct::cseg_close(seg);
                    total += lr? as f64;
                    mcxt_reset(segcx.cast())?;
                }
            }
            Ok(())
        })();
        let _ = mcxt_delete(segcx.cast());
        res?;
        Ok(total)
    }
}
pub(crate) fn merge_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
) -> Result<u64, SiftError> {
    unsafe {
        let l = layout_of_rs(rel, st)?;
        refresh_rs(rel, st)?;
        let opts: *const crate::table::am::opts::SiftTblOptsRs = rd_at(st, rel_off::OPTS);
        let wbuf_kb = f1_opt_int_rs(opts, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
        let dead_pct = f1_opt_int_rs(opts, SIFT_TBL_OPT_DEAD_REWRITE_PCT);
        let pressure = dir_pressure_rs(st);
        let dir: *const c_void = rd_at(st, rel_off::DIR);
        let segs: Vec<CSiftSegEntry> = dir_segs(st).to_vec();
        let l_schema: *const c_void = rd_at(l, 0);
        let l_hash: u64 = rd_at(l_schema, col_off::SCHEMA_HASH);
        let mut sel = vec![CSiftSegEntry::default(); segs.len().max(1)];
        let pol = CMergePolicy {
            small: (wbuf_kb as u64) * 1024,
            fanin: SIFT_MERGE_FANIN,
            _pad0: 0,
            dead: no_dead_cb,
            _rest: [0; 32],
        };
        let mut n = sift_merge_pick(
            rel,
            (&raw const pol).cast(),
            dir.cast(),
            false,
            sel.as_mut_ptr().cast(),
        );
        if n == 0 {
            let (mut bd, mut bdocs) = (0u64, 1u64);
            let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
            let scan_r = (|| -> Result<(), SiftError> {
                for e in &segs {
                    if e.kind != SIFT_SEG_IMMUTABLE
                        || (u32::from(e.flags) & SIFT_SEG_DIRTY as u32) == 0
                    {
                        continue;
                    }
                    let sc = gscan_schema_of_rs(rel, st, e)?;
                    if rd_at::<u64>(sc, col_off::SCHEMA_HASH) != l_hash {
                        continue;
                    }
                    let lr = with_cseg_in(rel, e, segcx.cast(), |seg| {
                        crate::dml::stor_direct::cseg_live_rows(seg)
                    })?;
                    let dead = e.ndocs.saturating_sub(lr);
                    mcxt_reset(segcx.cast())?;
                    if sift_rs_f1_freeze_dead_better(dead, e.ndocs, dead_pct, bd, bdocs) {
                        sel[0] = *e;
                        bd = dead;
                        bdocs = e.ndocs;
                        n = 1;
                    }
                }
                Ok(())
            })();
            let _ = mcxt_delete(segcx.cast());
            scan_r?;
        }
        let collect_matching = |segs: &[CSiftSegEntry]| -> Result<Vec<CSiftSegEntry>, SiftError> {
            let mut out = Vec::new();
            for e in segs {
                if e.kind == SIFT_SEG_IMMUTABLE {
                    let sc = gscan_schema_of_rs(rel, st, e)?;
                    if rd_at::<u64>(sc, col_off::SCHEMA_HASH) == l_hash {
                        out.push(*e);
                    }
                }
            }
            Ok(out)
        };
        if n <= 1 && SIFT_TBL_COALESCE.load(core::sync::atomic::Ordering::Relaxed) {
            let mut all = collect_matching(&segs)?;
            if !all.is_empty() {
                n = sift_rs_f1_freeze_pick_adjacent(
                    opt_slice_mut(all.as_mut_ptr(), (all.len() as i32).max(0) as usize),
                    all.len() as i32,
                    (wbuf_kb as u64) * 1024 / 2,
                    sel.as_mut_ptr(),
                    n,
                );
            }
        }
        if n == 0 && pressure {
            let mut cand = collect_matching(&segs)?;
            if !cand.is_empty() {
                n = sift_rs_f1_freeze_pick_smallest(
                    cand.as_mut_ptr(),
                    cand.len() as i32,
                    sel.as_mut_ptr(),
                );
            }
        }
        let (mut bytes, mut any_v) = (0u64, false);
        for e in &sel[..(n.max(0) as usize)] {
            let sc = gscan_schema_of_rs(rel, st, e)?;
            if rd_at::<u64>(sc, col_off::SCHEMA_HASH) != l_hash {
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
            pagg_spec_rs(rel, l_schema.cast(), spec.as_mut_ptr().cast())?;
            let policy = layout_policy_rs(rel, l.cast())?;
            let mut fin = CXidFinal {
                oldest,
                xid: 0,
                final_ok: false,
                _pad: [0; 3],
            };
            let fmt = tbl_col_format_rs(any_v);
            crate::table::f2::pg::merge_segments(
                rel,
                l_schema
                    .cast::<sift_abi::handles::SiftColSchema>()
                    .cast_mut(),
                policy.cast(),
                spec.as_mut_ptr().cast(),
                sel.as_mut_ptr().cast(),
                (sift_rs_f1_xid_final as *mut u8).cast(),
                (&raw mut fin).cast(),
                n,
                fmt,
            )?;
            refresh_rs(rel, st)?;
            return Ok(bytes);
        }
        let _ = INVALID_BLOCK_NUMBER;
        Ok(0)
    }
}
fn unit_versions(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    unit: u32,
    xmin: &mut [u32],
    cmin: &mut [u32],
    live: &mut [u64],
) -> Result<(), SiftError> {
    crate::dml::stor_direct::cseg_ver_unit(
        seg,
        xmin.as_mut_ptr().cast(),
        cmin.as_mut_ptr().cast(),
        u64::from(unit),
    )?;
    crate::dml::stor_direct::cseg_live(seg, live.as_mut_ptr().cast(), u64::from(unit))
}
