//! Rust drivers for Format 1 segment merge selection, rewrite-due evaluation, rolling merge,
//! merge-next step orchestration, merge switch, write-buffer read/share checks, and scope merge
//! stepping (eliminating `src/host_pg/f1_pg_merge_ext.c`).

use crate::pg::mcxt::host_mcxt_delete;
use crate::seg::seg_core::cseg_close_impl;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
use crate::maint::inspect_orch::sift_rs_maint_buf_rows;
use crate::maint::merge_exec::merge_segments_simple;
use crate::maint::merge_orch::{
    sift_rs_maint_force_min_ok, sift_rs_maint_pick_ov_runs, sift_rs_maint_switch_bounds,
    sift_rs_maint_use_partitions,
};
use crate::maint::orch::{
    sift_rs_maint_clean_apart, sift_rs_maint_keep_overlays, sift_rs_maint_rewrite_due_tally,
    sift_rs_maint_scope_chained, sift_rs_maint_wbuf_read_due,
};
use crate::maint::pick::{
    sift_rs_maint_cheapest_window, sift_rs_maint_merge_settled, sift_rs_maint_segs_settle,
};
use crate::maint::pick_orch::{
    OverlayEvC, RewriteViewC, RollStepC, sift_rs_maint_all_part, sift_rs_maint_mostly_dead,
    sift_rs_maint_overlay_set, sift_rs_maint_pick_big_overlays_view,
    sift_rs_maint_pick_rewrite_view,
};
use crate::maint::{
    maint_after_build, maint_force_bounded, maint_merge_workers, maint_overlay_asked,
    maint_part_kb, maint_pass_bytes, maint_pass_gen, maint_redecided,
    sift_col_auto_merge_buffer_pct, sift_col_auto_merge_fragmentation, sift_rs_maint_is_partition,
    sift_rs_maint_merge_parts, sift_rs_maint_overlay_worth,
};
use crate::root::verify_orch::SiftDirPartC;
use sift_pg_core::sys::root::range::SiftBound;

use crate::abi::consts::SIFT_SEG_SCOPE;
pub(crate) use crate::consts::SIFT_DIR_WIDE_MAX;
use crate::consts::{SIFT_MERGE_FANIN, SIFT_SEG_UNIT};
const SIFT_MERGE_ENTRIES_FANIN: c_int = 32;
pub(crate) const MERGE_GOAL_REWRITE: c_int = 3;
pub(crate) use crate::abi::consts::SIFT_STEP_DONE;
pub(crate) use crate::consts::SIFT_STEP_IDLE;
const MERGE_PER_INPUT_BYTES: usize = 196_608;
pub(crate) use crate::consts::ROLL_PIECES;

use super::merge_dispatch as merge;

use super::merge_hooks::{
    sift_cpg_mrg_mostly_dead_cb, sift_cpg_mrg_same_tier_cb, sift_cpg_mrg_spans_cb,
    sift_cpg_mrg_wbuf_decoded_cb,
};

pub(crate) struct MrgEnv {
    pub relid: u32,
    pub is_index: bool,
    pub key_cut: bool,
    pub cut_leaf: c_int,
    pub nscope: c_int,
    pub vac_cap: u64,
    pub vac_limit_mb: c_int,
    pub maint_mem: usize,
    pub max_wal_mb: c_int,
    pub max_par_maint: c_int,
    pub fanin_limit: usize,
    pub dead_pct: c_int,
    pub unit_limit: u32,
    pub in_parallel: bool,
}

pub(crate) fn read_env(index: *mut HostRel) -> Result<MrgEnv, SiftError> {
    merge::environment(index, 1)
}

pub(crate) fn dir_read(
    index: *mut HostRel,
    col_dir: bool,
) -> Result<(*mut c_void, *mut SiftSegEntry, c_int, *const c_void), SiftError> {
    let c = merge::directory(index, col_dir)?;
    Ok((c.snapshot, c.segments.cast(), c.count as c_int, c.snapshot))
}

pub(crate) fn dir_free(snap: *mut c_void) {
    unsafe { crate::col::pg_prim::sift_cpg_dir_free(snap) };
}

fn use_partitions(segs: *const SiftSegEntry, nsegs: c_int, env: &MrgEnv) {
    unsafe {
        sift_rs_maint_use_partitions(segs, nsegs, env.vac_cap, env.vac_limit_mb, env.maint_mem);
    }
}

pub(crate) fn par_bytes() -> u64 {
    #[cfg(feature = "testing")]
    {
        (crate::build::sift_test_col_merge_par_kb.load(Ordering::Relaxed) as u64) * 1024
    }
    #[cfg(not(feature = "testing"))]
    {
        12u64 << 20
    }
}

pub(crate) fn pass_limit(env: &MrgEnv) -> u64 {
    #[cfg(feature = "testing")]
    {
        let pkb = crate::maint::sift_test_col_pass_kb.load(Ordering::Relaxed);
        if pkb > 0 {
            return (pkb as u64) * 1024;
        }
    }
    (env.maint_mem as u64) * 16
}

fn buf_share_due(
    index: *mut HostRel,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    rows: u64,
) -> Result<bool, SiftError> {
    let mut buf = 0u64;
    unsafe { sift_rs_maint_buf_rows(index, segs, nsegs, &mut buf) }?;
    let pct = f64::from_bits(sift_col_auto_merge_buffer_pct.load(Ordering::Relaxed));
    Ok(buf > 0 && (buf as f64) * 100.0 > pct * ((rows + buf) as f64))
}

fn is_ov_entry(e: &SiftSegEntry) -> bool {
    e.kind == SIFT_SEG_IMMUTABLE
        && (e.flags & (SIFT_SEG_SCOPE | SIFT_SEG_UNIT)) == 0
        && !unsafe { sift_rs_maint_is_partition(e) }
}

fn clean_apart(
    index: *mut HostRel,
    snap_nsegs: c_int,
    sel: *const SiftSegEntry,
    n: c_int,
    vac_cap: u64,
) -> Result<bool, SiftError> {
    if snap_nsegs > SIFT_MERGE_ENTRIES_FANIN {
        return Ok(false);
    }

    let c = merge::segment_context()?;
    let scx = c.cast::<HostMemCtx>();
    let old = unsafe { sift_cpg_mcxt_switch(scx) };
    let mut apart = false;
    let res = unsafe {
        sift_rs_maint_clean_apart(
            index,
            scx,
            sel,
            n,
            vac_cap,
            sift_cpg_mrg_spans_cb,
            &mut apart,
        )
    };
    unsafe { sift_cpg_mcxt_switch(old) };
    let _ = unsafe { host_mcxt_delete(scx) };
    res?;
    Ok(apart)
}

fn close_view_segs(v: *const RewriteViewC) -> Result<(), SiftError> {
    let n = unsafe { (*v).n }.max(0) as usize;
    for i in 0..n {
        let seg = unsafe { *(*v).seg.add(i) };
        unsafe { cseg_close_impl(seg) }?;
    }
    Ok(())
}

fn pick_big_overlays_impl(
    index: *mut HostRel,
    snap: *mut c_void,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
) -> Result<c_int, SiftError> {
    if maint_part_kb.load(Ordering::Relaxed) == 0
        || maint_after_build.load(Ordering::Relaxed)
        || !env.is_index
        || !env.key_cut
    {
        return Ok(0);
    }

    let ac = merge::allocate(
        c"sift_col big overlay pick".as_ptr().cast_mut().cast(),
        0,
        0,
        false,
    )?;
    let cx = ac.allocation.cast::<HostMemCtx>();

    let res = (|| -> Result<c_int, SiftError> {
        let vc = merge::open_view(index, snap, cx.cast())?;
        let v = vc.view.cast::<RewriteViewC>();
        let n = unsafe { sift_rs_maint_pick_big_overlays_view(v, sel) };
        close_view_segs(v)?;
        Ok(n)
    })();
    let _ = unsafe { host_mcxt_delete(cx) };
    res
}

pub(crate) fn pick_rewrite_impl(
    index: *mut HostRel,
    snap: *mut c_void,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
    cut: &mut bool,
    paced: &mut bool,
    rs: &mut RollStepC,
) -> Result<c_int, SiftError> {
    let ac = merge::allocate(
        c"sift_col rewrite pick".as_ptr().cast_mut().cast(),
        0,
        0,
        false,
    )?;
    let cx = ac.allocation.cast::<HostMemCtx>();
    use_partitions(segs, nsegs, env);
    let res = (|| -> Result<c_int, SiftError> {
        let vc = merge::open_view(index, snap, cx.cast())?;
        let v = vc.view.cast::<RewriteViewC>();
        let dir_units = vc.units;
        let v_n = unsafe { (*v).n }.max(1) as usize;
        let mut bounded_buf = vec![false; v_n];
        rs.bounded = bounded_buf.as_mut_ptr();
        let mut nsel: c_int = 0;
        let p_res = unsafe {
            sift_rs_maint_pick_rewrite_view(
                env.relid,
                (env.maint_mem / 1024) as c_int,
                env.max_wal_mb,
                env.is_index && env.key_cut,
                if env.is_index && env.key_cut {
                    env.cut_leaf
                } else {
                    0
                },
                dir_units,
                pass_limit(env),
                par_bytes(),
                v,
                sel,
                cut,
                paced,
                rs,
                &mut nsel,
            )
        };
        let close_res = close_view_segs(v);
        p_res?;
        close_res?;
        if rs.on {
            // Persist `bounded` in `CurrentMemoryContext` (step context) if rolling merge will use it.

            let bc = merge::allocate(bounded_buf.as_ptr().cast_mut().cast(), v_n as u64, 0, true)?;
            rs.bounded = bc.allocation.cast();
            rs.win.bounded = rs.bounded;
        }
        Ok(nsel)
    })();
    let _ = unsafe { host_mcxt_delete(cx) };
    res
}

pub(crate) fn pick_merge_impl(
    index: *mut HostRel,
    snap: *mut c_void,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    force: bool,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
) -> Result<c_int, SiftError> {
    let p_workers = 1 + if maint_after_build.load(Ordering::Relaxed) {
        maint_merge_workers.load(Ordering::Relaxed)
    } else {
        env.max_par_maint
    }
    .max(0) as usize;
    let par_budget = merge::environment(index, p_workers as i64)?.maint_mem;
    let fan = ((par_budget * 2 / 5 / MERGE_PER_INPUT_BYTES)
        .max(2)
        .min(env.fanin_limit)) as c_int;
    use_partitions(segs, nsegs, env);
    maint_force_bounded.store(false, Ordering::Relaxed);
    let wm_kb = (env.maint_mem / 1024) as c_int;

    let merge_pick = |s_ptr: *mut c_void, frc: bool, dead: bool| -> Result<c_int, SiftError> {
        Ok(merge::pick(index, s_ptr, frc, sel.cast(), dead)? as c_int)
    };

    if force {
        let mut n = merge_pick(snap, true, false)?;
        if n > 0 {
            let kc = env.is_index && env.key_cut;
            #[allow(unused_mut)]
            let mut kb = maint_part_kb.load(Ordering::Relaxed) as u64;
            #[cfg(feature = "testing")]
            {
                let skb = crate::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
                if kb == 0 && kc && skb > 0 && !maint_after_build.load(Ordering::Relaxed) {
                    kb = skb as u64;
                }
            }
            let min_ok = unsafe {
                sift_rs_maint_force_min_ok(
                    index,
                    sel,
                    n,
                    kb * 1024,
                    kc,
                    sift_cpg_mrg_mostly_dead_cb,
                )
            };
            if min_ok {
                let all_p = if !kc {
                    true
                } else {
                    let dc = merge::directory_parts(index, snap)?;
                    unsafe {
                        sift_rs_maint_all_part(
                            sel,
                            n,
                            dc.entries.cast::<SiftSegEntry>(),
                            dc.parts.cast::<SiftDirPartC>(),
                            dc.count as c_int,
                        )
                    }
                };
                if all_p {
                    return Ok(0);
                }
            }
        }
        if n > fan {
            n = unsafe { sift_rs_maint_cheapest_window(sel, n, fan) };
            maint_force_bounded.store(true, Ordering::Relaxed);
        }
        if n > 0 && unsafe { sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) } {
            return Ok(0);
        }
        return Ok(n);
    }

    let mut n;
    if maint_part_kb.load(Ordering::Relaxed) == 0 {
        n = merge_pick(snap, false, false)?;
        if n > 0
            && (unsafe { sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) }
                || clean_apart(index, nsegs, sel, n, env.vac_cap)?)
        {
            n = merge_pick(snap, false, true)?;
        }
    } else {
        let dc = merge::directory_parts(index, snap)?;
        let ents = dc.entries.cast::<SiftSegEntry>();
        let parts = dc.parts.cast::<SiftDirPartC>();
        let np = dc.count as c_int;
        let pol_ptr = dc.policy;
        let nh = if np > 0 { unsafe { (*parts).first } } else { 0 };

        let cc = merge::copy_directory(snap)?;
        let ov = cc.copy;
        let ov_segs = cc.segments.cast::<SiftSegEntry>();
        let ov_nsegs_p = cc.count.cast::<c_int>();
        if np == 0 {
            unsafe { sift_rs_maint_keep_overlays(ov_segs, ov_nsegs_p) };
        } else {
            let mut k: c_int = 0;
            for i in 0..nh {
                let e = unsafe { *ents.add(i as usize) };
                if is_ov_entry(&e) {
                    unsafe { *ov_segs.add(k as usize) = e };
                    k += 1;
                }
            }
            unsafe { *ov_nsegs_p = k };
        }
        let pick_res = merge_pick(ov, false, false);
        dir_free(ov);
        n = pick_res?;
        if n == 0 && np > 0 {
            let last_p = unsafe { &*parts.add((np - 1) as usize) };
            let m = last_p.first + last_p.n - nh;
            n = unsafe {
                sift_rs_maint_pick_ov_runs(
                    ents.add(nh as usize),
                    m as c_int,
                    SIFT_MERGE_FANIN,
                    SIFT_MERGE_ENTRIES_FANIN,
                    pol_ptr,
                    sift_cpg_mrg_same_tier_cb,
                    sel,
                )
            };
        }
        if n == 0
            || unsafe { sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) }
            || clean_apart(index, nsegs, sel, n, env.vac_cap)?
        {
            let nb = pick_big_overlays_impl(index, snap, env, sel)?;
            n = if nb > 0 {
                nb
            } else {
                merge_pick(snap, false, true)?
            };
        }
    }
    Ok(if n > fan {
        unsafe { sift_rs_maint_cheapest_window(sel, n, fan) }
    } else {
        n
    })
}

pub(crate) fn merge_switch_impl(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    out_segs: *const SiftSegEntry,
    nout: c_int,
    start: i64,
    pf: c_int,
    #[allow(unused_mut)] mut pn: c_int,
    lo0: *const SiftBound,
    known: *const [u8; SIFT_BOUND_BYTES],
) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        if !crate::maint::sift_test_col_record_partitions.load(Ordering::Relaxed) {
            pn = 0;
        }
    }
    let mut docs: i64 = 0;
    for i in 0..(nout.max(0) as usize) {
        docs += unsafe { (*out_segs.add(i)).ndocs } as i64;
    }
    let mut lo = vec![[0u8; SIFT_BOUND_BYTES]; (pn.max(1)) as usize];
    if pn > 0 {
        let mcxt = unsafe { sift_cpg_mcxt_current() };
        unsafe {
            sift_rs_maint_switch_bounds(
                index,
                mcxt,
                out_segs,
                pf,
                pn,
                lo0,
                known,
                lo.as_mut_ptr(),
                super::maintenance_hooks::sift_cpg_mnt_seg_bound_cb,
            )
        }?;
    }

    merge::commit_inputs(
        index,
        in_segs.cast_mut().cast(),
        i64::from(n),
        out_segs.cast_mut().cast(),
        i64::from(nout),
        start,
        docs,
        i64::from(pf),
        i64::from(pn),
        lo.as_mut_ptr().cast(),
    )?;
    if nout >= n {
        let env = read_env(index)?;
        unsafe {
            sift_rs_maint_segs_settle(env.relid, (env.maint_mem / 1024) as c_int, out_segs, nout)
        };
    }
    Ok(())
}

fn scope_pick_impl(
    index: *mut HostRel,
    all_snap: *mut c_void,
    s: c_int,
    force: bool,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
) -> Result<c_int, SiftError> {
    let fc = merge::scope_family(index, i64::from(s), all_snap, false)?;
    let fam = fc.family;
    let fam_segs = fc.segments.cast::<SiftSegEntry>();
    let fam_nsegs = fc.count.cast::<c_int>();
    let leaf = fc.leaf as c_int;
    if !force {
        unsafe { sift_rs_maint_keep_overlays(fam_segs, fam_nsegs) };
    }
    let mut n =
        merge::pick(index, fam, force, sel.cast(), false).inspect_err(|_| dir_free(fam))? as c_int;
    let wm_kb = (env.maint_mem / 1024) as c_int;
    if force && n > 1 {
        let settled = unsafe { sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) };
        let mut ap = settled;
        if !ap {
            let (ch, bytes, rows, runs) = scope_chained_impl(index, sel, n, leaf)?;
            if ch {
                let pkb = maint_part_kb.load(Ordering::Relaxed);
                let pb = if pkb > 0 { (pkb as u64) * 1024 } else { 0 };
                ap = !runs || n <= unsafe { sift_rs_maint_merge_parts(bytes, rows, pb, true) };
            }
        }
        if ap {
            n = 0;
        }
    } else if !force && n > 1 && unsafe { sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) } {
        let picked = merge::pick(index, fam, false, sel.cast(), true);
        dir_free(fam);
        return Ok(picked? as c_int);
    }
    dir_free(fam);
    Ok(n)
}

fn scope_chained_impl(
    index: *mut HostRel,
    sel: *const SiftSegEntry,
    n: c_int,
    leaf: c_int,
) -> Result<(bool, u64, u64, bool), SiftError> {
    let c = merge::segment_context()?;
    let scx = c.cast::<HostMemCtx>();
    let (mut bytes, mut rows, mut runs, mut ch) = (0u64, 0u64, false, false);
    let res = unsafe {
        sift_rs_maint_scope_chained(
            index, scx, sel, n, leaf, &mut bytes, &mut rows, &mut runs, &mut ch,
        )
    };
    let _ = unsafe { host_mcxt_delete(scx) };
    res?;
    Ok((ch, bytes, rows, runs))
}

fn scope_merge_due_impl(index: *mut HostRel, force: bool) -> Result<bool, SiftError> {
    let env = read_env(index)?;
    let (all, _, nsegs, _) = dir_read(index, false)?;
    let mut sel = vec![SiftSegEntry::default(); (nsegs.max(1)) as usize];
    let mut due = false;
    for s in 0..env.nscope {
        let r = scope_pick_impl(index, all, s, force, &env, sel.as_mut_ptr());
        match r {
            Ok(n) if n > 0 => {
                due = true;
                break;
            }
            Ok(_) => {}
            Err(e) => {
                dir_free(all);
                return Err(e);
            }
        }
    }
    dir_free(all);
    Ok(due)
}

pub(crate) fn scope_merge_step_impl(index: *mut HostRel, force: bool) -> Result<bool, SiftError> {
    let env = read_env(index)?;
    let (all, _, nsegs, _) = dir_read(index, false)?;
    let mut sel = vec![SiftSegEntry::default(); (nsegs.max(1)) as usize];
    let mut prog = false;
    let res = (|| -> Result<(), SiftError> {
        for s in 0..env.nscope {
            let n = scope_pick_impl(index, all, s, force, &env, sel.as_mut_ptr())?;
            if n == 0 {
                continue;
            }

            let fc = merge::scope_family(index, i64::from(s), all, true)?;
            let leaf = fc.leaf as c_int;
            let (ch, _, _, _) = scope_chained_impl(index, sel.as_mut_ptr(), n, leaf)?;
            prog = !ch;
            #[cfg(feature = "testing")]
            {
                let lim = crate::maint::sift_test_col_scope_merge_limit.load(Ordering::Relaxed);
                let cur = crate::maint::sift_test_col_scope_merges.fetch_add(1, Ordering::Relaxed);
                if lim > 0 && cur >= lim {
                    return Err(SiftError::Limit {
                        msg: format!("sift test: more than {lim} merges of scope segments"),
                        detail: String::new(),
                        hint: "The steps of the merge of the scope segments do not end.".into(),
                    });
                }
            }
            let pkb = maint_part_kb.load(Ordering::Relaxed);
            let nout = merge_segments_simple(
                index,
                sel.as_ptr(),
                n,
                if pkb > 0 { (pkb as u64) * 1024 } else { 0 },
            )?;
            prog |= nout < n;
            break;
        }
        Ok(())
    })();
    dir_free(all);
    res?;
    Ok(prog)
}

/// Rust driver for `maint_wbuf_read_due`.
///
/// # Safety
/// `index`, `out_due`, `eb` must be valid.
pub unsafe extern "C" fn sift_rs_maint_wbuf_read_due_idx(
    index: *mut HostRel,
    out_due: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let env = read_env(index)?;
        let (snap, segs, nsegs, meta) = dir_read(index, false)?;
        let mut due = false;
        let res = unsafe {
            sift_rs_maint_wbuf_read_due(
                index,
                meta,
                segs,
                nsegs,
                f64::from(env.unit_limit) / 4.0,
                sift_cpg_mrg_wbuf_decoded_cb,
                &mut due,
            )
        };
        dir_free(snap);
        res?;
        unsafe { *out_due = due };
        Ok(())
    })
}

/// Rust driver for `maint_wbuf_share_due`.
///
/// # Safety
/// `index`, `out_due`, `eb` must be valid.
pub unsafe fn sift_rs_maint_wbuf_share_due_idx(
    index: *mut HostRel,
    out_due: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let (snap, segs, nsegs, _) = dir_read(index, false)?;
        let mut rows = 0u64;
        for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
            if e.kind == SIFT_SEG_IMMUTABLE {
                rows += e.ndocs;
            }
        }
        let res = buf_share_due(index, segs, nsegs, rows);
        dir_free(snap);
        let due = res?;
        *out_due = due;
        Ok(())
    })
}

/// Rust driver for `sift_col_mostly_dead`.
///
/// # Safety
/// `index`, `e`, `out_dead`, `eb` must be valid.
pub unsafe fn sift_rs_maint_mostly_dead_idx(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    out_dead: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let env = read_env(index)?;
        let mcxt = unsafe { sift_cpg_mcxt_current() };
        unsafe { sift_rs_maint_mostly_dead(index, e, mcxt, env.dead_pct, out_dead) }
    })
}

/// Rust driver for `maint_rewrite_due`.
///
/// # Safety
/// `index`, `out_why`, `eb` must be valid.
pub unsafe fn sift_rs_maint_rewrite_due_idx(
    index: *mut HostRel,
    out_why: *mut *const c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let env = read_env(index)?;
        maint_pass_bytes.store(0, Ordering::Relaxed);
        maint_pass_gen.store(0, Ordering::Relaxed);
        maint_overlay_asked.store(false, Ordering::Relaxed);
        maint_redecided.store(false, Ordering::Relaxed);

        let ac = merge::allocate(
            c"sift_col rewrite due".as_ptr().cast_mut().cast(),
            env.maint_mem as u64,
            1,
            false,
        )?;
        let cx = ac.allocation.cast::<HostMemCtx>();
        let mt = ac.tracker;
        let (snap, segs, nsegs, _) = dir_read(index, true)?;
        use_partitions(segs, nsegs, &env);
        let part = maint_part_kb.load(Ordering::Relaxed) > 0;
        let res = (|| -> Result<*const c_char, SiftError> {
            let vc = merge::open_view(index, snap, cx.cast())?;
            let v = vc.view.cast::<RewriteViewC>();
            let v_n = unsafe { (*v).n }.max(1) as usize;
            let conn_stale = unsafe { (*v).conn_stale };
            let ko = unsafe { (*v).nkover };
            let mut take = vec![false; v_n];
            let mut ev = OverlayEvC::default();
            let mut ov_ok = false;
            unsafe {
                sift_rs_maint_overlay_set(
                    env.is_index && env.key_cut,
                    if env.is_index && env.key_cut {
                        env.cut_leaf
                    } else {
                        0
                    },
                    env.max_wal_mb,
                    v,
                    take.as_mut_ptr(),
                    &mut ev,
                    &mut ov_ok,
                )
            }?;

            let ax = merge::rewrite_stats(index, snap)?;
            let merge::RewriteStatsResult {
                scans_paid,
                covered,
                shared,
                shared_listed,
            } = ax;
            let ov_due = ov_ok
                && unsafe {
                    sift_rs_maint_overlay_worth(
                        scans_paid as f64,
                        ev.forced,
                        ev.n,
                        ev.rows,
                        ev.units,
                        ev.sum,
                        ev.cover,
                    )
                };
            let (mut rows, mut listed, mut dirty, mut over_listed, mut stale) =
                (0u64, 0u64, 0u64, 0u64, false);
            unsafe {
                sift_rs_maint_rewrite_due_tally(
                    v,
                    part,
                    env.key_cut,
                    &mut rows,
                    &mut listed,
                    &mut dirty,
                    &mut over_listed,
                    &mut stale,
                )
            }?;
            let buf_due = buf_share_due(index, segs, nsegs, rows)?;
            let frag = f64::from_bits(sift_col_auto_merge_fragmentation.load(Ordering::Relaxed));
            let after_b = maint_after_build.load(Ordering::Relaxed);
            let why = if dirty > 0 {
                c"dirty units".as_ptr()
            } else if ko >= 2 {
                c"key ranges overlap".as_ptr()
            } else if covered > 0
                && (!part || over_listed > 0)
                && (listed as f64) >= frag * (covered as f64)
            {
                c"fragmented units".as_ptr()
            } else if after_b
                && env.key_cut
                && shared > 1
                && (shared_listed as f64) >= frag * (shared as f64)
            {
                c"fragmented units".as_ptr()
            } else if ov_due {
                maint_overlay_asked.store(true, Ordering::Relaxed);
                c"overlay units".as_ptr()
            } else if conn_stale {
                c"stale connection".as_ptr()
            } else {
                let srd = merge::refill_due(index)?;
                if stale || srd {
                    c"stale scope".as_ptr()
                } else if env.nscope > 0 && scope_merge_due_impl(index, after_b)? {
                    c"scope segments".as_ptr()
                } else if buf_due {
                    c"write buffer rows".as_ptr()
                } else {
                    ptr::null()
                }
            };
            Ok(why)
        })();
        let _ = unsafe { host_mcxt_delete(cx) };
        dir_free(snap);
        let why = res?;

        merge::assert_memory(mt)?;
        unsafe { *out_why = why };
        Ok(())
    })
}
