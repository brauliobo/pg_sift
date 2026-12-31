use crate::abi::src::SiftDirSnapshotC;
use crate::bm25::caches_api::sift_merge_pick;
use crate::consts::SIFT_MERGE_FANIN;
use crate::dml::c_prims::{mcxt_delete, mcxt_reset};
use crate::dml::core::refresh;
use crate::dml::core_gscan::{CF1XidFinal, sift_rs_f1_xid_final};
use crate::dml::core_orch::F1TblRel;
use crate::dml::gscan_exec::schema_of_rs as gscan_schema_of_rs;
use crate::dml::leaf::{
    CSiftTblAbortScan, CSiftTblKeyRuns, SIFT_COL_FORMAT_VERS, SIFT_COL_UNIT_MAX_ROWS, SIFT_SEG_DIRTY,
    SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE, SIFT_SEG_VERS, SIFT_TBL_OPT_DEAD_REWRITE_PCT, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT,
};
use crate::dml::maint_load::{
    freeze_pick_adjacent, freeze_pick_smallest, sift_rs_f1_freeze_dead_better, unit_aborted_runs, unit_live_count,
    unit_versions_final,
};
use crate::dml::seg_layout::{layout_of_rs, layout_policy_rs, pagg_spec, seg_is_unfrozen, tbl_col_format_rs};
use crate::host::sift_maint_inputs;
use crate::pagg::types::SiftCPaggSpecC;
use crate::store::dir_edit::update_dir;
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::f1_opt_int_rs;
use crate::table::col::api::SiftColSchema;
use crate::table::common::pg_alloc_in;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::xid::xid_precedes;
use sift_abi::{HostMemCtx, HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{SiftColSBRefC, SiftColSegmentC};
use sift_pg_sys::pg::IndexBulkDeleteResult;
use sift_pg_table::f2::leaf_fast::SIFT_TBL_COALESCE;
const NWORDS_UNIT: usize = SIFT_COL_UNIT_MAX_ROWS.div_ceil(512) * 8;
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
#[inline]
pub(crate) unsafe fn dir_segs<'a>(st: *mut HostTableState) -> &'a [CSiftSegEntry] {
    // SAFETY: caller passes a live table state whose directory stays valid for `'a`.
    unsafe { segs_of(F1TblRel::from_host(st).dir.get().cast()) }
}
/// # Safety
/// `dir` is a directory that nobody changes during the lifetime.
pub(crate) unsafe fn segs_of<'a>(dir: *const c_void) -> &'a [CSiftSegEntry] {
    // SAFETY: `dir` is a live `SiftDirSnapshotC` followed by `nsegs` `CSiftSegEntry` items.
    unsafe {
        let d = dir.cast::<SiftDirSnapshotC>();
        let segs: *const CSiftSegEntry = d.add(1).cast();
        opt_slice(segs, (*d).nsegs.max(0) as usize)
    }
}
#[inline]
fn seg_units(seg: &SiftColSegmentC) -> &[SiftColSBRefC] {
    // SAFETY: an open `SiftColSegmentC` has `nsb` initialized `SiftColSBRefC` entries in `sbdir`.
    unsafe { opt_slice(seg.sbdir, seg.nsb as usize) }
}
#[inline]
fn schema_hash(sc: *const c_void) -> u32 {
    // SAFETY: `sc` is a live `SiftColSchema` returned by `schema_of_rs` or `layout_of_rs`.
    unsafe { (*sc.cast::<SiftColSchema>()).hash }
}
pub(crate) fn drop_dead_groups_rs(rel: *mut HostRel, st: *mut HostTableState) -> Result<c_int, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    refresh(rel, st_ref)?;
    let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
    let mut gone: Vec<CSiftSegEntry> = Vec::new();
    let scan_res = (|| -> Result<(), SiftError> {
        for e in st_ref.dir_segs_copy() {
            let unf = seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved);
            let dirty_nonscope = e.kind == SIFT_SEG_IMMUTABLE
                && (u32::from(e.flags) & SIFT_SEG_DIRTY as u32) != 0
                && (u32::from(e.flags) & SIFT_SEG_SCOPE as u32) == 0;
            if unf || dirty_nonscope {
                let seg = crate::dml::stor_direct::cseg_open(rel.cast(), ptr::from_ref(&e).cast(), segcx.cast())?;
                let live = crate::dml::stor_direct::cseg_live_rows(seg);
                let _ = crate::dml::stor_direct::cseg_close(seg);
                if live? == 0 {
                    gone.push(e);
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
        // SAFETY: `rel` is open and `gone` holds `n` entries.
        let mi = unsafe { sift_maint_inputs(rel, gone.as_ptr(), n) };
        let desc = sift_pg_base::cstr::cstring_lossy(format!("dropped {n} column segments without a live row of"));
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
        refresh(rel, st_ref)?;
    }
    Ok(n)
}
fn with_cseg_in<T>(
    rel: *mut HostRel,
    e: &CSiftSegEntry,
    cx: *mut HostMemCtx,
    f: impl FnOnce(*mut SiftColSegmentC) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let seg = crate::dml::stor_direct::cseg_open(rel.cast(), ptr::from_ref(e).cast(), cx)?;
    let r = f(seg);
    let _ = crate::dml::stor_direct::cseg_close(seg);
    r
}
pub(crate) fn group_bulkdelete_rs(
    rel: *mut HostRel,
    st: *mut HostTableState,
    cb: *mut c_void,
    state: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
) -> Result<i64, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
    let mut stats = IndexBulkDeleteResult {
        num_pages: 0,
        estimated_count: false,
        num_index_tuples: 0.0,
        tuples_removed: 0.0,
        pages_newly_deleted: 0,
        pages_deleted: 0,
        pages_free: 0,
    };
    let res = (|| -> Result<(), SiftError> {
        for e in st_ref.dir_segs_copy() {
            if e.kind != SIFT_SEG_IMMUTABLE || e.sb_hi < sb_lo || e.sb_lo > sb_hi {
                continue;
            }
            // SAFETY: `segcx` is our dedicated window memory context.
            let _in_seg = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(segcx.cast()) };
            with_cseg_in(rel, &e, segcx.cast(), |seg| {
                crate::dml::stor_direct::cseg_bulkdelete(seg, cb, state, (&raw mut stats).cast())?;
                Ok(())
            })?;
            drop(_in_seg);
            mcxt_reset(segcx.cast())?;
        }
        Ok(())
    })();
    let _ = mcxt_delete(segcx.cast());
    res?;
    Ok(stats.tuples_removed as i64)
}
pub(crate) fn freeze_groups_rs(rel: *mut HostRel, st: *mut HostTableState, oldest: u32) -> Result<c_int, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    refresh(rel, st_ref)?;
    let mut gens: Vec<u64> = Vec::new();
    let segs = st_ref.dir_segs_copy();
    let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut live = vec![0u64; NWORDS_UNIT];
    for e in &segs {
        if !seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved) {
            continue;
        }
        let cx = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
        // SAFETY: `cx` is a fresh context deleted after `_old_mcxt` drops.
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
        let fin_res = with_cseg_in(rel, e, cx.cast(), |seg| {
            let vr = crate::dml::stor_direct::version_range(seg)?;
            let mut fin = xid_precedes(vr.high as u32, oldest);
            // SAFETY: `seg` is open until `with_cseg_in` closes it.
            let units = seg_units(unsafe { &*seg });
            let mut m = CF1XidFinal { oldest, ..Default::default() };
            for (u_idx, unit) in units.iter().enumerate() {
                if !fin {
                    break;
                }
                let u = u_idx as u32;
                let sum = crate::dml::stor_direct::cseg_ver_sum(seg, u)?;
                let dirty = crate::table::f2::pg::segment_dirty(seg.cast(), u)?;
                let nrows = unit.nrows;
                let mut has_live = !dirty;
                if !has_live {
                    crate::dml::stor_direct::cseg_live(seg, live.as_mut_ptr().cast(), u64::from(u))?;
                    let nw = (nrows as usize + 63) / 64;
                    has_live = live[..nw].iter().any(|&w| w != 0);
                }
                if !sum.any || !has_live {
                    continue;
                }
                if !sum.frozen_rows && sum.xmin_lo == sum.xmin_hi {
                    fin = m.check(sum.xmin_lo)?;
                    continue;
                }
                unit_versions(seg, u, &mut xm, &mut cm, &mut live)?;
                fin = unit_versions_final(&xm[..nrows as usize], &live, oldest)?;
                crate::table::f2::leaf_fast::check_interrupts()?;
            }
            Ok(fin)
        });
        drop(_old_mcxt);
        let _ = mcxt_delete(cx.cast());
        if fin_res? {
            gens.push(e.generation);
        }
    }
    let n = gens.len() as i32;
    if n > 0 {
        update_dir(rel, 0, |dir| {
            for s in dir.segs_mut().iter_mut().filter(|s| gens.contains(&s.generation)) {
                if s.format < SIFT_COL_FORMAT_VERS {
                    s.reserved = 0;
                }
                s.flags &= !SIFT_SEG_VERS;
            }
        })?;
        refresh(rel, st_ref)?;
    }
    Ok(n)
}
pub(crate) fn aborted_runs_rs(
    rel: *mut HostRel,
    st: *mut HostTableState,
    runs: &mut CSiftTblKeyRuns,
    scan: &mut CSiftTblAbortScan,
    max_runs: c_int,
    sb_lo: &mut u32,
    sb_hi: &mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    let cx = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
    // SAFETY: `cx` is a fresh context deleted after `_old_mcxt` drops.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let res = (|| -> Result<bool, SiftError> {
        let segs = st_ref.dir_segs_copy();
        let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut live = vec![0u64; NWORDS_UNIT];
        let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS];
        let mut done = true;
        while done && (scan.seg as usize) < segs.len() {
            let e = &segs[scan.seg as usize];
            if seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved) {
                with_cseg_in(rel, e, cx.cast(), |seg| {
                    // SAFETY: `seg` is open inside `with_cseg_in`.
                    let units = seg_units(unsafe { &*seg });
                    while (scan.unit as usize) < units.len() {
                        let u = scan.unit;
                        scan.unit += 1;
                        let sum = crate::dml::stor_direct::cseg_ver_sum(seg, u)?;
                        if sum.any {
                            let nrows = units[u as usize].nrows;
                            unit_versions(seg, u, &mut xm, &mut cm, &mut live)?;
                            let aborted = unit_aborted_runs(&xm[..nrows as usize], &live)?;
                            if !aborted.is_empty() {
                                crate::dml::stor_direct::cseg_unit_keys(seg, keys.as_mut_ptr().cast(), u64::from(u))?;
                                for run in aborted {
                                    if runs.n == runs.cap {
                                        let new_cap = (runs.cap * 2).max(64);
                                        let new_buf =
                                            pg_alloc_in(runs.mcxt, (new_cap as usize) * size_of::<[u64; 2]>(), false)?
                                                .cast::<[u64; 2]>();
                                        if !runs.run.is_null() && runs.n > 0 {
                                            // SAFETY: `runs.run` has `runs.n` initialized pairs and `new_buf` has `new_cap`.
                                            unsafe {
                                                sift_pg_base::guard::copy_opt(
                                                    runs.run,
                                                    new_buf,
                                                    runs.n.max(0) as usize,
                                                );
                                            }
                                        }
                                        runs.run = new_buf;
                                        runs.cap = new_cap;
                                    }
                                    // SAFETY: `runs.n < runs.cap`, so `runs.run` has room at `runs.n`.
                                    let dst = unsafe { opt_slice_mut(runs.run, runs.cap as usize) };
                                    dst[runs.n as usize] = run.map(|i| keys[i]);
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
                })?;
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
pub(crate) fn group_live_rows_rs(rel: *mut HostRel, st: *mut HostTableState) -> Result<f64, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
    let mut total = 0.0f64;
    let res = (|| -> Result<(), SiftError> {
        let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
        let mut live = vec![0u64; NWORDS_UNIT];
        for e in st_ref.dir_segs_copy() {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            if seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved) {
                let cx = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
                // SAFETY: `cx` is a fresh context deleted after `_old_mcxt` drops.
                let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
                let step = with_cseg_in(rel, &e, cx.cast(), |seg| {
                    // SAFETY: `seg` is open inside `with_cseg_in`.
                    let units = seg_units(unsafe { &*seg });
                    for (u_idx, unit) in units.iter().enumerate() {
                        let u = u_idx as u32;
                        let sum = crate::dml::stor_direct::cseg_ver_sum(seg, u)?;
                        crate::dml::stor_direct::cseg_live(seg, live.as_mut_ptr().cast(), u64::from(u))?;
                        if sum.any {
                            crate::dml::stor_direct::cseg_ver_unit(
                                seg,
                                xm.as_mut_ptr().cast(),
                                cm.as_mut_ptr().cast(),
                                u64::from(u),
                            )?;
                        }
                        total += unit_live_count(sum.any.then_some(xm.as_slice()), &live, unit.nrows as usize)? as f64;
                        crate::table::f2::leaf_fast::check_interrupts()?;
                    }
                    Ok(())
                });
                drop(_old_mcxt);
                let _ = mcxt_delete(cx.cast());
                step?;
            } else {
                total += with_cseg_in(rel, &e, segcx.cast(), crate::dml::stor_direct::cseg_live_rows)? as f64;
                mcxt_reset(segcx.cast())?;
            }
        }
        Ok(())
    })();
    let _ = mcxt_delete(segcx.cast());
    res?;
    Ok(total)
}
pub(crate) fn merge_rs(rel: *mut HostRel, st: *mut HostTableState, oldest: u32) -> Result<u64, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    let l = layout_of_rs(rel, st)?;
    refresh(rel, st_ref)?;
    let opts = st_ref.opts.get();
    let wbuf_kb = f1_opt_int_rs(opts, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
    let dead_pct = f1_opt_int_rs(opts, SIFT_TBL_OPT_DEAD_REWRITE_PCT);
    let pressure = st_ref.dir_pressure();
    let segs = st_ref.dir_segs_copy();
    // SAFETY: `l` is a live `CSiftTblLayout` owning its `SiftColSchema`.
    let l_schema = unsafe { &*(*l).schema.cast::<SiftColSchema>() };
    let l_hash = l_schema.hash;
    let mut sel = vec![CSiftSegEntry::default(); segs.len().max(1)];
    let pol = CMergePolicy {
        small: (wbuf_kb as u64) * 1024,
        fanin: SIFT_MERGE_FANIN,
        _pad0: 0,
        dead: no_dead_cb,
        _rest: [0; 32],
    };
    // SAFETY: `rel`, `pol`, `st_ref.dir`, and `sel` are valid.
    let mut n = unsafe {
        sift_merge_pick(rel, (&raw const pol).cast(), st_ref.dir.get().cast(), false, sel.as_mut_ptr().cast())
    };
    if n == 0 {
        let (mut bd, mut bdocs) = (0u64, 1u64);
        let segcx = crate::table::f2::pg::window_context(ptr::null_mut())?;
        let scan_r = (|| -> Result<(), SiftError> {
            for e in &segs {
                if e.kind != SIFT_SEG_IMMUTABLE || (u32::from(e.flags) & SIFT_SEG_DIRTY as u32) == 0 {
                    continue;
                }
                let sc = gscan_schema_of_rs(rel, st, e)?;
                if schema_hash(sc) != l_hash {
                    continue;
                }
                let lr = with_cseg_in(rel, e, segcx.cast(), crate::dml::stor_direct::cseg_live_rows)?;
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
            if e.kind == SIFT_SEG_IMMUTABLE && schema_hash(gscan_schema_of_rs(rel, st, e)?) == l_hash {
                out.push(*e);
            }
        }
        Ok(out)
    };
    if n <= 1 && SIFT_TBL_COALESCE.load(core::sync::atomic::Ordering::Relaxed) {
        let mut all = collect_matching(&segs)?;
        if !all.is_empty() {
            n = freeze_pick_adjacent(&mut all, (wbuf_kb as u64) * 1024 / 2, &mut sel, n);
        }
    }
    if n == 0 && pressure {
        let mut cand = collect_matching(&segs)?;
        n = freeze_pick_smallest(&mut cand, &mut sel);
    }
    let (mut bytes, mut any_v) = (0u64, false);
    for e in &sel[..(n.max(0) as usize)] {
        if schema_hash(gscan_schema_of_rs(rel, st, e)?) != l_hash {
            n = 0;
            break;
        }
        bytes += e.bytes;
        any_v |= seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved);
    }
    if n > 0 {
        let mut spec = SiftCPaggSpecC::new_zeroed();
        // SAFETY: `rel` is open.
        pagg_spec(unsafe { &*rel }, l_schema, &mut spec)?;
        let policy = layout_policy_rs(rel, l.cast())?;
        let mut fin = CF1XidFinal { oldest, ..Default::default() };
        let fmt = tbl_col_format_rs(any_v);
        crate::table::f2::pg::merge_segments(
            rel,
            ptr::from_ref(l_schema).cast_mut().cast(),
            policy.cast(),
            (&raw mut spec).cast(),
            sel.as_mut_ptr().cast(),
            (sift_rs_f1_xid_final as *mut u8).cast(),
            (&raw mut fin).cast(),
            n,
            fmt,
        )?;
        refresh(rel, st_ref)?;
        return Ok(bytes);
    }
    Ok(0)
}
fn unit_versions(
    seg: *mut SiftColSegmentC,
    unit: u32,
    xmin: &mut [u32],
    cmin: &mut [u32],
    live: &mut [u64],
) -> Result<(), SiftError> {
    crate::dml::stor_direct::cseg_ver_unit(seg, xmin.as_mut_ptr().cast(), cmin.as_mut_ptr().cast(), u64::from(unit))?;
    crate::dml::stor_direct::cseg_live(seg, live.as_mut_ptr().cast(), u64::from(unit))
}
