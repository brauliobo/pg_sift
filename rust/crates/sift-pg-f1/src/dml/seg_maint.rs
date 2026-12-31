use crate::abi::src::SiftDirSnapshotC;
use crate::bm25::merge::sift_merge_pick;
use crate::consts::SIFT_MERGE_FANIN;
use crate::dml::c_prims::{default_mcxt, window_mcxt};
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
use crate::dml::segment::OpenSegment;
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
use sift_abi::{HostMemCtx, HostRel};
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
pub(crate) fn segs_of(dir: &SiftDirSnapshotC) -> &[CSiftSegEntry] {
    // SAFETY: `dir` is a live `SiftDirSnapshotC` followed by `nsegs` `CSiftSegEntry` items.
    unsafe {
        let d = ptr::from_ref(dir);
        let segs: *const CSiftSegEntry = d.add(1).cast();
        opt_slice(segs, dir.nsegs.max(0) as usize)
    }
}
#[inline]
fn seg_units(seg: &SiftColSegmentC) -> &[SiftColSBRefC] {
    // SAFETY: an open `SiftColSegmentC` has `nsb` initialized `SiftColSBRefC` entries in `sbdir`.
    unsafe { opt_slice(seg.sbdir, seg.nsb as usize) }
}
pub(crate) fn drop_dead_groups_rs(rel: &HostRel, st: &F1TblRel) -> Result<c_int, SiftError> {
    let rel_ptr = rel.as_ptr();
    refresh(rel, st)?;
    let mut segcx = window_mcxt()?;
    let mut gone: Vec<CSiftSegEntry> = Vec::new();
    for e in st.dir_segs_copy() {
        let unf = seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved);
        let dirty_nonscope = e.kind == SIFT_SEG_IMMUTABLE
            && (u32::from(e.flags) & SIFT_SEG_DIRTY as u32) != 0
            && (u32::from(e.flags) & SIFT_SEG_SCOPE as u32) == 0;
        if unf || dirty_nonscope {
            let seg =
                crate::dml::stor_direct::cseg_open(rel_ptr.cast(), ptr::from_ref(&e).cast(), segcx.mcxt().as_ptr())?;
            let live = crate::dml::stor_direct::cseg_live_rows(seg);
            let _ = crate::dml::stor_direct::cseg_close(seg);
            if live? == 0 {
                gone.push(e);
            }
            segcx.reset()?;
        }
    }
    drop(segcx);
    let n = gone.len() as i32;
    if n > 0 {
        // SAFETY: `rel` is open and `gone` holds `n` entries.
        let mi = unsafe { sift_maint_inputs(rel_ptr, gone.as_ptr(), n) };
        let desc = sift_pg_base::cstr::cstring_lossy(format!("dropped {n} column segments without a live row of"));
        let now = crate::table::f2::leaf_fast::timestamp()?;
        crate::table::f2::pg::maint_replace(
            rel_ptr,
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
        refresh(rel, st)?;
    }
    Ok(n)
}
fn with_cseg_in<T>(
    rel: &HostRel,
    e: &CSiftSegEntry,
    cx: &HostMemCtx,
    f: impl FnOnce(&mut SiftColSegmentC) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut seg = OpenSegment::open(rel, e, Some(cx))?;
    f(seg.as_mut())
}
pub(crate) fn group_bulkdelete_rs(
    rel: &HostRel,
    st: &F1TblRel,
    batch: &mut sift_table_f1::vac_engine::F1VacBatch,
    sb_lo: u32,
    sb_hi: u32,
) -> Result<i64, SiftError> {
    let mut segcx = window_mcxt()?;
    let mut stats = IndexBulkDeleteResult {
        num_pages: 0,
        estimated_count: false,
        num_index_tuples: 0.0,
        tuples_removed: 0.0,
        pages_newly_deleted: 0,
        pages_deleted: 0,
        pages_free: 0,
    };
    let cb_ptr = (crate::dml::vac::vac_dead_has as *mut u8).cast();
    let state_ptr = ptr::from_mut(batch).cast();
    for e in st.dir_segs_copy() {
        if e.kind != SIFT_SEG_IMMUTABLE || e.sb_hi < sb_lo || e.sb_lo > sb_hi {
            continue;
        }
        let cx_ref = segcx.mcxt();
        // SAFETY: `segcx` is our dedicated window memory context.
        let _in_seg = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_ref.as_ptr()) };
        with_cseg_in(rel, &e, cx_ref, |seg| {
            crate::dml::stor_direct::cseg_bulkdelete(ptr::from_mut(seg), cb_ptr, state_ptr, (&raw mut stats).cast())?;
            Ok(())
        })?;
        drop(_in_seg);
        segcx.reset()?;
    }
    Ok(stats.tuples_removed as i64)
}
pub(crate) fn freeze_groups_rs(rel: &HostRel, st: &F1TblRel, oldest: u32) -> Result<c_int, SiftError> {
    let rel_ptr = rel.as_ptr();
    refresh(rel, st)?;
    let mut gens: Vec<u64> = Vec::new();
    let segs = st.dir_segs_copy();
    let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut live = vec![0u64; NWORDS_UNIT];
    for e in &segs {
        if !seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved) {
            continue;
        }
        let cx = default_mcxt()?;
        let cx_ref = cx.mcxt();
        // SAFETY: `cx` is a fresh context dropped after `_old_mcxt`.
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_ref.as_ptr()) };
        let fin = with_cseg_in(rel, e, cx_ref, |seg| {
            let vr = crate::dml::stor_direct::version_range(seg)?;
            let mut fin = xid_precedes(vr.high as u32, oldest);
            let seg_ptr = ptr::from_mut(seg);
            let nunits = seg_units(seg).len();
            let mut m = CF1XidFinal { oldest, ..Default::default() };
            for u_idx in 0..nunits {
                if !fin {
                    break;
                }
                let nrows = seg_units(seg)[u_idx].nrows;
                let u = u_idx as u32;
                let sum = crate::dml::stor_direct::cseg_ver_sum(seg_ptr, u)?;
                let dirty = crate::table::f2::pg::segment_dirty(seg_ptr.cast(), u)?;
                let mut has_live = !dirty;
                if !has_live {
                    crate::dml::stor_direct::cseg_live(seg_ptr, live.as_mut_ptr().cast(), u64::from(u))?;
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
        })?;
        drop(_old_mcxt);
        drop(cx);
        if fin {
            gens.push(e.generation);
        }
    }
    let n = gens.len() as i32;
    if n > 0 {
        update_dir(rel_ptr, 0, |dir| {
            for s in dir.segs_mut().iter_mut().filter(|s| gens.contains(&s.generation)) {
                if s.format < SIFT_COL_FORMAT_VERS {
                    s.reserved = 0;
                }
                s.flags &= !SIFT_SEG_VERS;
            }
        })?;
        refresh(rel, st)?;
    }
    Ok(n)
}
pub(crate) fn aborted_runs_rs(
    rel: &HostRel,
    st: &F1TblRel,
    runs: &mut CSiftTblKeyRuns,
    scan: &mut CSiftTblAbortScan,
    max_runs: c_int,
    sb_lo: &mut u32,
    sb_hi: &mut u32,
) -> Result<bool, SiftError> {
    let cx = default_mcxt()?;
    let cx_ref = cx.mcxt();
    // SAFETY: `cx` is a fresh context dropped after `_old_mcxt`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_ref.as_ptr()) };
    let segs = st.dir_segs_copy();
    let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut live = vec![0u64; NWORDS_UNIT];
    let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS];
    let mut done = true;
    while done && (scan.seg as usize) < segs.len() {
        let e = &segs[scan.seg as usize];
        if seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved) {
            with_cseg_in(rel, e, cx_ref, |seg| {
                let seg_ptr = ptr::from_mut(seg);
                let nunits = seg_units(seg).len();
                while (scan.unit as usize) < nunits {
                    let u = scan.unit;
                    scan.unit += 1;
                    let sum = crate::dml::stor_direct::cseg_ver_sum(seg_ptr, u)?;
                    if sum.any {
                        let nrows = seg_units(seg)[u as usize].nrows;
                        unit_versions(seg, u, &mut xm, &mut cm, &mut live)?;
                        let aborted = unit_aborted_runs(&xm[..nrows as usize], &live)?;
                        if !aborted.is_empty() {
                            crate::dml::stor_direct::cseg_unit_keys(seg_ptr, keys.as_mut_ptr().cast(), u64::from(u))?;
                            for run in aborted {
                                if runs.n == runs.cap {
                                    let new_cap = (runs.cap * 2).max(64);
                                    let new_buf =
                                        pg_alloc_in(runs.mcxt, (new_cap as usize) * size_of::<[u64; 2]>(), false)?
                                            .cast::<[u64; 2]>();
                                    if !runs.run.is_null() && runs.n > 0 {
                                        // SAFETY: `runs.run` has `runs.n` initialized pairs and `new_buf` has `new_cap`.
                                        unsafe {
                                            sift_pg_base::guard::copy_opt(runs.run, new_buf, runs.n.max(0) as usize);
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
                            let usb = crate::table::f2::pg::unit_sb(seg_ptr.cast(), u)?;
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
}
pub(crate) fn group_live_rows_rs(rel: &HostRel, st: &F1TblRel) -> Result<f64, SiftError> {
    let mut segcx = window_mcxt()?;
    let mut total = 0.0f64;
    let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS];
    let mut live = vec![0u64; NWORDS_UNIT];
    for e in st.dir_segs_copy() {
        if e.kind != SIFT_SEG_IMMUTABLE {
            continue;
        }
        if seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved) {
            let cx = default_mcxt()?;
            let cx_ref = cx.mcxt();
            // SAFETY: `cx` is a fresh context dropped after `_old_mcxt`.
            let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_ref.as_ptr()) };
            with_cseg_in(rel, &e, cx_ref, |seg| {
                let seg_ptr = ptr::from_mut(seg);
                let units = seg_units(seg);
                for (u_idx, unit) in units.iter().enumerate() {
                    let u = u_idx as u32;
                    let sum = crate::dml::stor_direct::cseg_ver_sum(seg_ptr, u)?;
                    crate::dml::stor_direct::cseg_live(seg_ptr, live.as_mut_ptr().cast(), u64::from(u))?;
                    if sum.any {
                        crate::dml::stor_direct::cseg_ver_unit(
                            seg_ptr,
                            xm.as_mut_ptr().cast(),
                            cm.as_mut_ptr().cast(),
                            u64::from(u),
                        )?;
                    }
                    total += unit_live_count(sum.any.then_some(xm.as_slice()), &live, unit.nrows as usize)? as f64;
                    crate::table::f2::leaf_fast::check_interrupts()?;
                }
                Ok(())
            })?;
        } else {
            total +=
                with_cseg_in(rel, &e, segcx.mcxt(), |seg| crate::dml::stor_direct::cseg_live_rows(ptr::from_mut(seg)))?
                    as f64;
            segcx.reset()?;
        }
    }
    Ok(total)
}
pub(crate) fn merge_rs(rel: &HostRel, st: &F1TblRel, oldest: u32) -> Result<u64, SiftError> {
    let rel_ptr = rel.as_ptr();
    let l = layout_of_rs(rel, st)?;
    refresh(rel, st)?;
    let opts = st.opts.get();
    let wbuf_kb = f1_opt_int_rs(opts, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
    let dead_pct = f1_opt_int_rs(opts, SIFT_TBL_OPT_DEAD_REWRITE_PCT);
    let pressure = st.dir_pressure();
    let segs = st.dir_segs_copy();
    // SAFETY: `l` is a live `CSiftTblLayout` owning its `SiftColSchema`.
    let l_schema = unsafe { &*l.schema.cast::<SiftColSchema>() };
    let l_hash = l_schema.hash;
    let mut sel = vec![CSiftSegEntry::default(); segs.len().max(1)];
    let pol = CMergePolicy {
        small: (wbuf_kb as u64) * 1024,
        fanin: SIFT_MERGE_FANIN,
        _pad0: 0,
        dead: no_dead_cb,
        _rest: [0; 32],
    };
    // SAFETY: `rel`, `pol`, `st.dir`, and `sel` are valid.
    let mut n = unsafe {
        sift_merge_pick(rel_ptr, (&raw const pol).cast(), st.dir.get().cast(), false, sel.as_mut_ptr().cast())
    };
    if n == 0 {
        let (mut bd, mut bdocs) = (0u64, 1u64);
        let mut segcx = window_mcxt()?;
        for e in &segs {
            if e.kind != SIFT_SEG_IMMUTABLE || (u32::from(e.flags) & SIFT_SEG_DIRTY as u32) == 0 {
                continue;
            }
            if gscan_schema_of_rs(rel, st, e)?.hash != l_hash {
                continue;
            }
            let lr =
                with_cseg_in(rel, e, segcx.mcxt(), |seg| crate::dml::stor_direct::cseg_live_rows(ptr::from_mut(seg)))?;
            let dead = e.ndocs.saturating_sub(lr);
            segcx.reset()?;
            if sift_rs_f1_freeze_dead_better(dead, e.ndocs, dead_pct, bd, bdocs) {
                sel[0] = *e;
                bd = dead;
                bdocs = e.ndocs;
                n = 1;
            }
        }
    }
    let collect_matching = |segs: &[CSiftSegEntry]| -> Result<Vec<CSiftSegEntry>, SiftError> {
        let mut out = Vec::new();
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE && gscan_schema_of_rs(rel, st, e)?.hash == l_hash {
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
        if gscan_schema_of_rs(rel, st, e)?.hash != l_hash {
            n = 0;
            break;
        }
        bytes += e.bytes;
        any_v |= seg_is_unfrozen(u32::from(e.kind), u32::from(e.flags), u32::from(e.format), e.reserved);
    }
    if n > 0 {
        let mut spec = SiftCPaggSpecC::new_zeroed();
        pagg_spec(rel, l_schema, &mut spec)?;
        let policy = layout_policy_rs(rel, l)?;
        let mut fin = CF1XidFinal { oldest, ..Default::default() };
        let fmt = tbl_col_format_rs(any_v);
        crate::table::f2::pg::merge_segments(
            rel_ptr,
            ptr::from_ref(l_schema).cast_mut().cast(),
            policy.cast(),
            (&raw mut spec).cast(),
            sel.as_mut_ptr().cast(),
            (sift_rs_f1_xid_final as *mut u8).cast(),
            (&raw mut fin).cast(),
            n,
            fmt,
        )?;
        refresh(rel, st)?;
        return Ok(bytes);
    }
    Ok(0)
}
fn unit_versions(
    seg: &mut SiftColSegmentC,
    unit: u32,
    xmin: &mut [u32],
    cmin: &mut [u32],
    live: &mut [u64],
) -> Result<(), SiftError> {
    let seg_ptr = ptr::from_mut(seg);
    crate::dml::stor_direct::cseg_ver_unit(
        seg_ptr,
        xmin.as_mut_ptr().cast(),
        cmin.as_mut_ptr().cast(),
        u64::from(unit),
    )?;
    crate::dml::stor_direct::cseg_live(seg_ptr, live.as_mut_ptr().cast(), u64::from(unit))
}
