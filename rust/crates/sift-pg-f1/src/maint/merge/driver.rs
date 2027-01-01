use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mcxt_current;
pub(crate) use crate::consts::SIFT_DIR_WIDE_MAX;
use crate::consts::{SIFT_MERGE_FANIN, SIFT_SEG_UNIT};
use crate::maint::inspect_orch::sift_rs_maint_buf_rows;
use crate::maint::merge::exec::merge_segments_simple;
use crate::maint::merge::orch::{
    sift_rs_maint_force_min_ok, sift_rs_maint_pick_ov_runs, sift_rs_maint_switch_bounds, sift_rs_maint_use_partitions,
};
use crate::maint::orch::{self, RewriteTally, ScopeChain, keep_overlays, rewrite_tally, wbuf_read_due};
use crate::maint::pick::{sift_rs_maint_cheapest_window, sift_rs_maint_merge_settled, sift_rs_maint_segs_settle};
use crate::maint::pick_orch::{
    OverlayEvC, RewriteViewC, RollStepC, sift_rs_maint_all_part, sift_rs_maint_mostly_dead, sift_rs_maint_overlay_set,
    sift_rs_maint_pick_big_overlays_view, sift_rs_maint_pick_rewrite_view,
};
use crate::maint::{
    MAINT_FORCE_BOUNDED, MAINT_OVERLAY_ASKED, MAINT_PART_KB, MAINT_PASS_BYTES, MAINT_PASS_GEN, MAINT_REDECIDED,
    SIFT_COL_AUTO_MERGE_BUFFER_PCT, SIFT_COL_AUTO_MERGE_FRAGMENTATION, maint_after_build, maint_merge_workers,
    sift_rs_maint_is_partition, sift_rs_maint_merge_parts, sift_rs_maint_overlay_worth,
};
use crate::pg::mcxt::host_mcxt_delete;
use crate::seg::core::cseg_close_impl;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_core::sys::root::range::SiftBound;
const SIFT_MERGE_ENTRIES_FANIN: c_int = 32;
pub(crate) const MERGE_GOAL_REWRITE: c_int = 3;
pub(crate) use crate::abi::consts::SIFT_STEP_DONE;
pub(crate) use crate::consts::SIFT_STEP_IDLE;
const MERGE_PER_INPUT_BYTES: usize = 196_608;
pub(crate) use crate::consts::ROLL_PIECES;
use crate::maint::merge::dispatch as merge;
use crate::maint::merge::hooks::{sift_cpg_mrg_mostly_dead_cb, sift_cpg_mrg_same_tier_cb};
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
pub(crate) fn read_env(index: &HostRel) -> Result<MrgEnv, SiftError> {
    merge::environment(index, 1)
}
pub(crate) fn dir_read(
    index: &HostRel,
    col_dir: bool,
) -> Result<(*mut c_void, *mut SiftSegEntry, c_int, *const c_void), SiftError> {
    let c = merge::directory(index, col_dir)?;
    Ok((c.snapshot, c.segments.cast(), c.count as c_int, c.snapshot))
}
pub(crate) fn dir_free(snap: Option<PgRef<'_, sift_abi::HostSnap>>) {
    if let Some(snap) = snap {
        unsafe { crate::col::pg_prim::sift_cpg_dir_free(snap.as_ptr().cast()) };
    }
}
fn use_partitions(segs: &[SiftSegEntry], env: &MrgEnv) {
    sift_rs_maint_use_partitions(segs, env.vac_cap, env.vac_limit_mb, env.maint_mem);
}
pub(crate) fn par_bytes() -> u64 {
    #[cfg(feature = "testing")]
    {
        (crate::build::SIFT_TEST_COL_MERGE_PAR_KB.load(Ordering::Relaxed) as u64) * 1024
    }
    #[cfg(not(feature = "testing"))]
    {
        12u64 << 20
    }
}
pub(crate) fn pass_limit(env: &MrgEnv) -> u64 {
    #[cfg(feature = "testing")]
    {
        let pkb = crate::maint::SIFT_TEST_COL_PASS_KB.load(Ordering::Relaxed);
        if pkb > 0 {
            return (pkb as u64) * 1024;
        }
    }
    (env.maint_mem as u64) * 16
}
fn buf_share_due(index: &HostRel, segs: &[SiftSegEntry], rows: u64) -> Result<bool, SiftError> {
    let mut buf = 0u64;
    unsafe { sift_rs_maint_buf_rows(index, segs, &mut buf) }?;
    let pct = f64::from_bits(SIFT_COL_AUTO_MERGE_BUFFER_PCT.load(Ordering::Relaxed));
    Ok(buf > 0 && (buf as f64) * 100.0 > pct * ((rows + buf) as f64))
}
fn is_ov_entry(e: &SiftSegEntry) -> bool {
    e.kind == SIFT_SEG_IMMUTABLE && (e.flags & (SIFT_SEG_SCOPE | SIFT_SEG_UNIT)) == 0 && !sift_rs_maint_is_partition(e)
}
fn clean_apart(index: &HostRel, snap_nsegs: c_int, sel: &[SiftSegEntry], vac_cap: u64) -> Result<bool, SiftError> {
    unsafe {
        if snap_nsegs > SIFT_MERGE_ENTRIES_FANIN {
            return Ok(false);
        }
        let c = merge::segment_context()?;
        let scx = c.cast::<HostMemCtx>();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx);
        let apart = orch::clean_apart(index, &*scx, sel, vac_cap);
        drop(_old_mcxt);
        let _ = host_mcxt_delete(scx);
        apart
    }
}
fn close_view_segs(v: &RewriteViewC) -> Result<(), SiftError> {
    unsafe {
        let n = v.n.max(0) as usize;
        for i in 0..n {
            let seg = *v.seg.add(i);
            cseg_close_impl(crate::seg::segment::Segment::from_ref(&*seg))?;
        }
        Ok(())
    }
}
fn pick_big_overlays_impl(
    index: &HostRel,
    snap: PgRef<'_, CSiftDirSnapshot>,
    env: &MrgEnv,
    sel: &mut [SiftSegEntry],
) -> Result<c_int, SiftError> {
    unsafe {
        if MAINT_PART_KB.load(Ordering::Relaxed) == 0
            || maint_after_build.load(Ordering::Relaxed)
            || !env.is_index
            || !env.key_cut
        {
            return Ok(0);
        }
        let ac = merge::allocate_context(c"sift_col big overlay pick", 0, false)?;
        let cx = ac.allocation.cast::<HostMemCtx>();
        let res = (|| -> Result<c_int, SiftError> {
            let vc = merge::open_view(index, snap, &*cx)?;
            let v = vc.view.cast::<RewriteViewC>();
            let n = sift_rs_maint_pick_big_overlays_view(&*v, sel);
            close_view_segs(&*(v))?;
            Ok(n)
        })();
        let _ = host_mcxt_delete(cx);
        res
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_rewrite_impl(
    index: &HostRel,
    snap: PgRef<'_, CSiftDirSnapshot>,
    segs: &[SiftSegEntry],
    env: &MrgEnv,
    sel: &mut [SiftSegEntry],
    cut: &mut bool,
    paced: &mut bool,
    rs: &mut RollStepC,
) -> Result<c_int, SiftError> {
    unsafe {
        let ac = merge::allocate_context(c"sift_col rewrite pick", 0, false)?;
        let cx = ac.allocation.cast::<HostMemCtx>();
        use_partitions(segs, env);
        let res = (|| -> Result<c_int, SiftError> {
            let vc = merge::open_view(index, snap, &*cx)?;
            let v = vc.view.cast::<RewriteViewC>();
            let dir_units = vc.units;
            let v_n = ((*v).n).max(1) as usize;
            let mut bounded_buf = vec![false; v_n];
            rs.bounded = bounded_buf.as_mut_ptr();
            let mut nsel: c_int = 0;
            let p_res = sift_rs_maint_pick_rewrite_view(
                env.relid,
                (env.maint_mem / 1024) as c_int,
                env.max_wal_mb,
                env.is_index && env.key_cut,
                if env.is_index && env.key_cut { env.cut_leaf } else { 0 },
                dir_units,
                pass_limit(env),
                par_bytes(),
                &*v,
                sel,
                cut,
                paced,
                rs,
                &mut nsel,
            );
            let close_res = close_view_segs(&*(v));
            p_res?;
            close_res?;
            if rs.on {
                let bc = merge::allocate_copy(opt_slice(bounded_buf.as_ptr().cast::<u8>(), v_n))?;
                rs.bounded = bc.cast();
                rs.win.bounded = rs.bounded;
            }
            Ok(nsel)
        })();
        let _ = host_mcxt_delete(cx);
        res
    }
}
pub(crate) fn pick_merge_impl(
    index: &HostRel,
    snap: PgRef<'_, CSiftDirSnapshot>,
    segs: &[SiftSegEntry],
    force: bool,
    env: &MrgEnv,
    sel: &mut [SiftSegEntry],
) -> Result<c_int, SiftError> {
    let nsegs = segs.len() as c_int;
    unsafe {
        let p_workers = 1 + if maint_after_build.load(Ordering::Relaxed) {
            maint_merge_workers.load(Ordering::Relaxed)
        } else {
            env.max_par_maint
        }
        .max(0) as usize;
        let par_budget = merge::environment(index, p_workers as i64)?.maint_mem;
        let fan = ((par_budget * 2 / 5 / MERGE_PER_INPUT_BYTES).max(2).min(env.fanin_limit)) as c_int;
        use_partitions(segs, env);
        MAINT_FORCE_BOUNDED.store(false, Ordering::Relaxed);
        let wm_kb = (env.maint_mem / 1024) as c_int;
        if force {
            let mut n = merge::pick(index, snap, true, sel, false)? as c_int;
            if n > 0 {
                let kc = env.is_index && env.key_cut;
                let kb = MAINT_PART_KB.load(Ordering::Relaxed) as u64;
                #[cfg(feature = "testing")]
                let kb = {
                    let skb = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
                    if kb == 0 && kc && skb > 0 && !maint_after_build.load(Ordering::Relaxed) { skb as u64 } else { kb }
                };
                let min_ok = sift_rs_maint_force_min_ok(
                    index,
                    &sel[..n.max(0) as usize],
                    kb * 1024,
                    kc,
                    sift_cpg_mrg_mostly_dead_cb,
                );
                if min_ok {
                    let all_p = if !kc {
                        true
                    } else {
                        let dc = merge::directory_parts(index, snap)?;
                        let parts_sl = opt_slice(dc.parts, dc.count.max(0) as usize);
                        let max_e = parts_sl.iter().map(|pk| (pk.first + pk.n) as usize).max().unwrap_or(0);
                        let ents = opt_slice(dc.entries.cast::<SiftSegEntry>(), max_e);
                        sift_rs_maint_all_part(&sel[..n.max(0) as usize], ents, parts_sl)
                    };
                    if all_p {
                        return Ok(0);
                    }
                }
            }
            if n > fan {
                n = sift_rs_maint_cheapest_window(&mut sel[..n.max(0) as usize], fan);
                MAINT_FORCE_BOUNDED.store(true, Ordering::Relaxed);
            }
            if n > 0 && sift_rs_maint_merge_settled(env.relid, wm_kb, &sel[..n.max(0) as usize]) {
                return Ok(0);
            }
            return Ok(n);
        }
        let mut n;
        if MAINT_PART_KB.load(Ordering::Relaxed) == 0 {
            n = merge::pick(index, snap, false, sel, false)? as c_int;
            if n > 0
                && (sift_rs_maint_merge_settled(env.relid, wm_kb, &sel[..n.max(0) as usize])
                    || clean_apart(index, nsegs, &sel[..n.max(0) as usize], env.vac_cap)?)
            {
                n = merge::pick(index, snap, false, sel, true)? as c_int;
            }
        } else {
            let dc = merge::directory_parts(index, snap)?;
            let ents = dc.entries.cast::<SiftSegEntry>();
            let parts = dc.parts;
            let (np, pol_ptr) = (dc.count as c_int, dc.policy);
            let nh = if np > 0 { (*parts).first } else { 0 };
            let cc = merge::copy_directory(snap)?;
            let ov = cc.copy;
            let ov_segs = cc.segments.cast::<SiftSegEntry>();
            let ov_nsegs_p = cc.count.cast::<c_int>();
            if np == 0 {
                *ov_nsegs_p = keep_overlays(opt_slice_mut(ov_segs, (*ov_nsegs_p).max(0) as usize)) as c_int;
            } else {
                let mut k: c_int = 0;
                for &e in opt_slice(ents, nh.max(0) as usize) {
                    if is_ov_entry(&e) {
                        *ov_segs.add(k as usize) = e;
                        k += 1;
                    }
                }
                *ov_nsegs_p = k;
            }
            let ov_ref = PgRef::from_raw(ov.cast()).ok_or_else(|| SiftError::invariant("missing overlay dir"))?;
            let pick_res = merge::pick(index, ov_ref, false, sel, false);
            dir_free(PgRef::from_raw(ov.cast()));
            n = pick_res? as c_int;
            if n == 0 && np > 0 {
                let last_p = &*parts.add((np - 1) as usize);
                let m = (last_p.first + last_p.n - nh) as usize;
                n = sift_rs_maint_pick_ov_runs(
                    opt_slice(ents.add(nh as usize), m),
                    SIFT_MERGE_FANIN,
                    SIFT_MERGE_ENTRIES_FANIN,
                    &*pol_ptr.cast(),
                    sift_cpg_mrg_same_tier_cb,
                    sel,
                );
            }
            if n == 0
                || sift_rs_maint_merge_settled(env.relid, wm_kb, &sel[..n.max(0) as usize])
                || clean_apart(index, nsegs, &sel[..n.max(0) as usize], env.vac_cap)?
            {
                let nb = pick_big_overlays_impl(index, snap, env, sel)?;
                n = if nb > 0 { nb } else { merge::pick(index, snap, false, sel, true)? as c_int };
            }
        }
        Ok(if n > fan { sift_rs_maint_cheapest_window(&mut sel[..n.max(0) as usize], fan) } else { n })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_switch_impl(
    index: &HostRel,
    in_segs: &[SiftSegEntry],
    out_segs: &[SiftSegEntry],
    start: i64,
    pf: c_int,
    pn: c_int,
    lo0: Option<&SiftBound>,
    known: Option<&[[u8; SIFT_BOUND_BYTES]]>,
) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    let pn = if crate::maint::sift_test_col_record_partitions.load(Ordering::Relaxed) { pn } else { 0 };
    let docs: i64 = out_segs.iter().map(|e| e.ndocs as i64).sum();
    let mut lo = vec![[0u8; SIFT_BOUND_BYTES]; (pn.max(1)) as usize];
    if pn > 0 {
        let mcxt = unsafe { sift_cpg_mcxt_current() };
        unsafe {
            sift_rs_maint_switch_bounds(
                &*index.as_ptr(),
                sift_pg_base::pg::context(mcxt),
                out_segs.as_ptr(),
                pf,
                pn,
                lo0.map_or(ptr::null(), ptr::from_ref),
                known.map_or(ptr::null(), <[[u8; SIFT_BOUND_BYTES]]>::as_ptr),
                lo.as_mut_ptr(),
            )
        }?;
    }
    merge::commit_inputs(index, in_segs, out_segs, start, docs, i64::from(pf), i64::from(pn), &lo)?;
    if out_segs.len() >= in_segs.len() {
        let env = read_env(index)?;
        sift_rs_maint_segs_settle(env.relid, (env.maint_mem / 1024) as c_int, out_segs);
    }
    Ok(())
}
fn scope_pick_impl(
    index: &HostRel,
    all_snap: PgRef<'_, CSiftDirSnapshot>,
    s: c_int,
    force: bool,
    env: &MrgEnv,
    sel: &mut [SiftSegEntry],
) -> Result<c_int, SiftError> {
    unsafe {
        let fc = merge::scope_family(index, i64::from(s), all_snap, false)?;
        let fam = fc.family;
        let fam_segs = fc.segments.cast::<SiftSegEntry>();
        let fam_nsegs = fc.count.cast::<c_int>();
        let leaf = fc.leaf as c_int;
        if !force {
            *fam_nsegs = keep_overlays(opt_slice_mut(fam_segs, (*fam_nsegs).max(0) as usize)) as c_int;
        }
        let fam_ref = PgRef::from_raw(fam.cast()).ok_or_else(|| SiftError::invariant("missing scope family"))?;
        let mut n = merge::pick(index, fam_ref, force, sel, false)
            .inspect_err(|_| dir_free(PgRef::from_raw(fam.cast())))? as c_int;
        let wm_kb = (env.maint_mem / 1024) as c_int;
        if force && n > 1 {
            let settled = sift_rs_maint_merge_settled(env.relid, wm_kb, &sel[..n.max(0) as usize]);
            let mut ap = settled;
            if !ap {
                let ScopeChain { bytes, rows, runs, chained } = scope_chain(index, &sel[..n as usize], leaf)?;
                if chained {
                    let pkb = MAINT_PART_KB.load(Ordering::Relaxed);
                    let pb = if pkb > 0 { (pkb as u64) * 1024 } else { 0 };
                    ap = !runs || n <= sift_rs_maint_merge_parts(bytes, rows, pb, true);
                }
            }
            if ap {
                n = 0;
            }
        } else if !force && n > 1 && sift_rs_maint_merge_settled(env.relid, wm_kb, &sel[..n.max(0) as usize]) {
            let picked = merge::pick(index, fam_ref, false, sel, true);
            dir_free(PgRef::from_raw(fam.cast()));
            return Ok(picked? as c_int);
        }
        dir_free(PgRef::from_raw(fam.cast()));
        Ok(n)
    }
}
fn scope_chain(index: &HostRel, sel: &[SiftSegEntry], leaf: c_int) -> Result<ScopeChain, SiftError> {
    let scx = merge::segment_context()?.cast::<HostMemCtx>();
    unsafe {
        let chain = orch::scope_chain(index, &*scx, sel, leaf);
        let _ = host_mcxt_delete(scx);
        chain
    }
}
fn scope_merge_due_impl(index: &HostRel, force: bool) -> Result<bool, SiftError> {
    let env = read_env(index)?;
    let (all, _, nsegs, _) = dir_read(index, false)?;
    let all_ref = unsafe { PgRef::from_raw(all.cast()) }.ok_or_else(|| SiftError::invariant("missing dir snapshot"))?;
    let mut sel = vec![SiftSegEntry::default(); (nsegs.max(1)) as usize];
    let mut due = false;
    for s in 0..env.nscope {
        let r = scope_pick_impl(index, all_ref, s, force, &env, &mut sel);
        match r {
            Ok(n) if n > 0 => {
                due = true;
                break;
            }
            Ok(_) => {}
            Err(e) => {
                dir_free(unsafe { PgRef::from_raw(all.cast()) });
                return Err(e);
            }
        }
    }
    dir_free(unsafe { PgRef::from_raw(all.cast()) });
    Ok(due)
}
pub(crate) fn scope_merge_step_impl(index: &HostRel, force: bool) -> Result<bool, SiftError> {
    let env = read_env(index)?;
    let (all, _, nsegs, _) = dir_read(index, false)?;
    let all_ref = unsafe { PgRef::from_raw(all.cast()) }.ok_or_else(|| SiftError::invariant("missing dir snapshot"))?;
    let mut sel = vec![SiftSegEntry::default(); (nsegs.max(1)) as usize];
    let mut prog = false;
    let res = (|| -> Result<(), SiftError> {
        for s in 0..env.nscope {
            let n = scope_pick_impl(index, all_ref, s, force, &env, &mut sel)?;
            if n == 0 {
                continue;
            }
            let fc = merge::scope_family(index, i64::from(s), all_ref, true)?;
            let leaf = fc.leaf as c_int;
            prog = !scope_chain(index, &sel[..n as usize], leaf)?.chained;
            #[cfg(feature = "testing")]
            {
                let lim = crate::maint::SIFT_TEST_COL_SCOPE_MERGE_LIMIT.load(Ordering::Relaxed);
                let cur = crate::maint::SIFT_TEST_COL_SCOPE_MERGES.fetch_add(1, Ordering::Relaxed);
                if lim > 0 && cur >= lim {
                    return Err(SiftError::limit(
                        format!("sift test: more than {lim} merges of scope segments"),
                        "The steps of the merge of the scope segments do not end.",
                    ));
                }
            }
            let pkb = MAINT_PART_KB.load(Ordering::Relaxed);
            let nout = merge_segments_simple(index, &sel[..n.max(0) as usize], if pkb > 0 { (pkb as u64) * 1024 } else { 0 })?;
            prog |= nout < n;
            break;
        }
        Ok(())
    })();
    dir_free(unsafe { PgRef::from_raw(all.cast()) });
    res?;
    Ok(prog)
}
pub unsafe fn sift_rs_maint_wbuf_read_due_idx(index: *mut HostRel, out_due: *mut bool) -> Result<(), SiftError> {
    unsafe {
        let idx = &*index;
        let env = read_env(idx)?;
        let (snap, segs, nsegs, meta) = dir_read(idx, false)?;
        let due = wbuf_read_due(
            idx,
            PgRef::from_raw(meta.cast_mut()),
            opt_slice(segs, nsegs.max(0) as usize),
            f64::from(env.unit_limit) / 4.0,
        );
        dir_free(PgRef::from_raw(snap.cast()));
        *out_due = due?;
        Ok(())
    }
}
pub unsafe fn sift_rs_maint_wbuf_share_due_idx(
    index: &HostRel,
    out_due: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let idx = unsafe { &*index.as_ptr() };
    let (snap, segs, nsegs, _) = dir_read(idx, false)?;
    let segs_sl = unsafe { opt_slice(segs, nsegs.max(0) as usize) };
    let mut rows = 0u64;
    for e in segs_sl {
        if e.kind == SIFT_SEG_IMMUTABLE {
            rows += e.ndocs;
        }
    }
    let res = buf_share_due(idx, segs_sl, rows);
    dir_free(unsafe { PgRef::from_raw(snap.cast()) });
    let due = res?;
    *out_due = due;
    Ok(())
}
pub unsafe fn sift_rs_maint_mostly_dead_idx(index: &HostRel, e: &SiftSegEntry) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let env = read_env(index)?;
        let mcxt = sift_cpg_mcxt_current();
        let mut dead = false;
        sift_rs_maint_mostly_dead(index, e, &*mcxt, env.dead_pct, &mut dead)?;
        Ok(dead)
    }
}
pub unsafe fn sift_rs_maint_rewrite_due_idx(idx: &HostRel) -> Result<*const c_char, SiftError> {
    unsafe {
        let env = read_env(idx)?;
        MAINT_PASS_BYTES.store(0, Ordering::Relaxed);
        MAINT_PASS_GEN.store(0, Ordering::Relaxed);
        MAINT_OVERLAY_ASKED.store(false, Ordering::Relaxed);
        MAINT_REDECIDED.store(false, Ordering::Relaxed);
        let ac = merge::allocate_context(c"sift_col rewrite due", env.maint_mem as u64, true)?;
        let cx = ac.allocation.cast::<HostMemCtx>();
        let mt = ac.tracker;
        let (snap, segs, nsegs, _) = dir_read(idx, true)?;
        let snap_ref = PgRef::from_raw(snap.cast()).ok_or_else(|| SiftError::invariant("missing dir snapshot"))?;
        let segs_sl = opt_slice(segs, nsegs.max(0) as usize);
        use_partitions(segs_sl, &env);
        let part = MAINT_PART_KB.load(Ordering::Relaxed) > 0;
        let res = (|| -> Result<*const c_char, SiftError> {
            let vc = merge::open_view(idx, snap_ref, &*cx)?;
            let v = vc.view.cast::<RewriteViewC>();
            let v_n = (*v).n.max(1) as usize;
            let (conn_stale, ko) = ((*v).conn_stale, (*v).nkover);
            let mut take = vec![false; v_n];
            let (mut ev, mut ov_ok) = (OverlayEvC::default(), false);
            sift_rs_maint_overlay_set(
                env.is_index && env.key_cut,
                if env.is_index && env.key_cut { env.cut_leaf } else { 0 },
                env.max_wal_mb,
                &*v,
                &mut take,
                &mut ev,
                &mut ov_ok,
            )?;
            let ax = merge::rewrite_stats(idx, snap_ref)?;
            let merge::RewriteStatsResult { scans_paid, covered, shared, shared_listed } = ax;
            let ov_due = ov_ok
                && sift_rs_maint_overlay_worth(scans_paid as f64, ev.forced, ev.n, ev.rows, ev.units, ev.sum, ev.cover);
            let RewriteTally { rows, listed, dirty, over_listed, stale } = rewrite_tally(&*v, part && env.key_cut)?;
            let buf_due = buf_share_due(idx, segs_sl, rows)?;
            let frag = f64::from_bits(SIFT_COL_AUTO_MERGE_FRAGMENTATION.load(Ordering::Relaxed));
            let after_b = maint_after_build.load(Ordering::Relaxed);
            let why = if dirty > 0 {
                c"dirty units".as_ptr()
            } else if ko >= 2 {
                c"key ranges overlap".as_ptr()
            } else if covered > 0 && (!part || over_listed > 0) && (listed as f64) >= frag * (covered as f64) {
                c"fragmented units".as_ptr()
            } else if after_b && env.key_cut && shared > 1 && (shared_listed as f64) >= frag * (shared as f64) {
                c"fragmented units".as_ptr()
            } else if ov_due {
                MAINT_OVERLAY_ASKED.store(true, Ordering::Relaxed);
                c"overlay units".as_ptr()
            } else if conn_stale {
                c"stale connection".as_ptr()
            } else {
                let srd = merge::refill_due(idx)?;
                if stale || srd {
                    c"stale scope".as_ptr()
                } else if env.nscope > 0 && scope_merge_due_impl(idx, after_b)? {
                    c"scope segments".as_ptr()
                } else if buf_due {
                    c"write buffer rows".as_ptr()
                } else {
                    ptr::null()
                }
            };
            Ok(why)
        })();
        let _ = host_mcxt_delete(cx);
        dir_free(PgRef::from_raw(snap.cast()));
        let why = res?;
        if let Some(mt_ref) = PgRef::from_raw(mt.cast()) {
            merge::assert_memory(mt_ref)?;
        }
        Ok(why)
    }
}
