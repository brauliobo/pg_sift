use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
pub(crate) use crate::consts::SIFT_DIR_WIDE_MAX;
use crate::consts::{SIFT_MERGE_FANIN, SIFT_SEG_UNIT};
use crate::maint::inspect_orch::sift_rs_maint_buf_rows;
use crate::maint::merge::exec::merge_segments_simple;
use crate::maint::merge::orch::{
    SiftRsMaintSwitchBoundsArgs, sift_rs_maint_force_min_ok, sift_rs_maint_pick_ov_runs,
    sift_rs_maint_switch_bounds, sift_rs_maint_use_partitions,
};
use crate::maint::orch::{
    SiftRsMaintRewriteDueTallyArgs, SiftRsMaintScopeChainedArgs, sift_rs_maint_clean_apart,
    sift_rs_maint_keep_overlays, sift_rs_maint_rewrite_due_tally, sift_rs_maint_scope_chained,
    sift_rs_maint_wbuf_read_due,
};
use crate::maint::pick::{
    sift_rs_maint_cheapest_window, sift_rs_maint_merge_settled, sift_rs_maint_segs_settle,
};
use crate::maint::pick_orch::{
    OverlayEvC, RewriteViewC, RollStepC, SiftRsMaintPickRewriteViewArgs, sift_rs_maint_all_part,
    sift_rs_maint_mostly_dead, sift_rs_maint_overlay_set, sift_rs_maint_pick_big_overlays_view,
    sift_rs_maint_pick_rewrite_view,
};
use crate::maint::{
    MAINT_FORCE_BOUNDED, MAINT_OVERLAY_ASKED, MAINT_PART_KB, MAINT_PASS_BYTES, MAINT_PASS_GEN,
    MAINT_REDECIDED, SIFT_COL_AUTO_MERGE_BUFFER_PCT, SIFT_COL_AUTO_MERGE_FRAGMENTATION,
    maint_after_build, maint_merge_workers, sift_rs_maint_is_partition, sift_rs_maint_merge_parts,
    sift_rs_maint_overlay_worth,
};
use crate::pg::mcxt::host_mcxt_delete;
use crate::root::verify_orch::SiftDirPartC;
use crate::seg::core::cseg_close_impl;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::root::range::SiftBound;
const SIFT_MERGE_ENTRIES_FANIN: c_int = 32;
pub(crate) const MERGE_GOAL_REWRITE: c_int = 3;
pub(crate) use crate::abi::consts::SIFT_STEP_DONE;
pub(crate) use crate::consts::SIFT_STEP_IDLE;
const MERGE_PER_INPUT_BYTES: usize = 196_608;
pub(crate) use crate::consts::ROLL_PIECES;
use crate::maint::merge::dispatch as merge;
use crate::maint::merge::hooks::{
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
pub(crate) fn dir_free(snap: *mut sift_abi::HostSnap) {
    unsafe { crate::col::pg_prim::sift_cpg_dir_free(snap.cast()) };
}
fn use_partitions(segs: *const SiftSegEntry, nsegs: c_int, env: &MrgEnv) {
    unsafe {
        sift_rs_maint_use_partitions(
            opt_slice(segs, nsegs.max(0) as usize),
            env.vac_cap,
            env.vac_limit_mb,
            env.maint_mem,
        );
    }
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
fn buf_share_due(
    index: *mut HostRel,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    rows: u64,
) -> Result<bool, SiftError> {
    let mut buf = 0u64;
    unsafe { sift_rs_maint_buf_rows(index, opt_slice(segs, nsegs.max(0) as usize), &mut buf) }?;
    let pct = f64::from_bits(SIFT_COL_AUTO_MERGE_BUFFER_PCT.load(Ordering::Relaxed));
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
    unsafe {
        if snap_nsegs > SIFT_MERGE_ENTRIES_FANIN {
            return Ok(false);
        }
        let c = merge::segment_context()?;
        let scx = c.cast::<HostMemCtx>();
        let old = sift_cpg_mcxt_switch(scx);
        let mut apart = false;
        let res = sift_rs_maint_clean_apart(
            index,
            scx,
            sel,
            n,
            vac_cap,
            sift_cpg_mrg_spans_cb,
            &mut apart,
        );
        sift_cpg_mcxt_switch(old);
        let _ = host_mcxt_delete(scx);
        res?;
        Ok(apart)
    }
}
fn close_view_segs(v: &RewriteViewC) -> Result<(), SiftError> {
    unsafe {
        let n = v.n.max(0) as usize;
        for i in 0..n {
            let seg = *v.seg.add(i);
            cseg_close_impl(seg)?;
        }
        Ok(())
    }
}
fn pick_big_overlays_impl(
    index: *mut HostRel,
    snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
) -> Result<c_int, SiftError> {
    unsafe {
        if MAINT_PART_KB.load(Ordering::Relaxed) == 0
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
            let vc = merge::open_view(index, snap.cast(), cx.cast())?;
            let v = vc.view.cast::<RewriteViewC>();
            let n = sift_rs_maint_pick_big_overlays_view(&*v, sel);
            close_view_segs(&*(v))?;
            Ok(n)
        })();
        let _ = host_mcxt_delete(cx);
        res
    }
}
pub(crate) struct PickRewriteImplArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    pub(crate) segs: *const SiftSegEntry,
    pub(crate) nsegs: c_int,
    pub(crate) env: &'a0 MrgEnv,
    pub(crate) sel: *mut SiftSegEntry,
    pub(crate) cut: &'a1 mut bool,
    pub(crate) paced: &'a2 mut bool,
    pub(crate) rs: &'a3 mut RollStepC,
}
pub(crate) fn pick_rewrite_impl(
    PickRewriteImplArgs {
        index,
        snap,
        segs,
        nsegs,
        env,
        sel,
        cut,
        paced,
        rs,
    }: PickRewriteImplArgs<'_, '_, '_, '_>,
) -> Result<c_int, SiftError> {
    unsafe {
        let ac = merge::allocate(
            c"sift_col rewrite pick".as_ptr().cast_mut().cast(),
            0,
            0,
            false,
        )?;
        let cx = ac.allocation.cast::<HostMemCtx>();
        use_partitions(segs, nsegs, env);
        let res = (|| -> Result<c_int, SiftError> {
            let vc = merge::open_view(index, snap.cast(), cx.cast())?;
            let v = vc.view.cast::<RewriteViewC>();
            let dir_units = vc.units;
            let v_n = ((*v).n).max(1) as usize;
            let mut bounded_buf = vec![false; v_n];
            rs.bounded = bounded_buf.as_mut_ptr();
            let mut nsel: c_int = 0;
            let p_res = sift_rs_maint_pick_rewrite_view(SiftRsMaintPickRewriteViewArgs {
                index_oid: env.relid,
                work_mem_kb: (env.maint_mem / 1024) as c_int,
                max_wal_size_mb: env.max_wal_mb,
                keyed: env.is_index && env.key_cut,
                cut_leaf: if env.is_index && env.key_cut {
                    env.cut_leaf
                } else {
                    0
                },
                dir_units: dir_units,
                pass_limit: pass_limit(env),
                par_bytes: par_bytes(),
                v: v,
                sel: sel,
                cut_out: cut,
                paced_out: paced,
                rs: rs,
                nsel_out: &mut nsel,
            });
            let close_res = close_view_segs(&*(v));
            p_res?;
            close_res?;
            if rs.on {
                let bc =
                    merge::allocate(bounded_buf.as_ptr().cast_mut().cast(), v_n as u64, 0, true)?;
                rs.bounded = bc.allocation.cast();
                rs.win.bounded = rs.bounded;
            }
            Ok(nsel)
        })();
        let _ = host_mcxt_delete(cx);
        res
    }
}
pub(crate) fn pick_merge_impl(
    index: *mut HostRel,
    snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    force: bool,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
) -> Result<c_int, SiftError> {
    unsafe {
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
        MAINT_FORCE_BOUNDED.store(false, Ordering::Relaxed);
        let wm_kb = (env.maint_mem / 1024) as c_int;
        let merge_pick = |s_ptr: *mut c_void, frc: bool, dead: bool| -> Result<c_int, SiftError> {
            Ok(merge::pick(index, s_ptr, frc, sel.cast(), dead)? as c_int)
        };
        if force {
            let mut n = merge_pick(snap.cast(), true, false)?;
            if n > 0 {
                let kc = env.is_index && env.key_cut;
                let kb = MAINT_PART_KB.load(Ordering::Relaxed) as u64;
                #[cfg(feature = "testing")]
                let kb = {
                    let skb = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
                    if kb == 0 && kc && skb > 0 && !maint_after_build.load(Ordering::Relaxed) {
                        skb as u64
                    } else {
                        kb
                    }
                };
                let min_ok = sift_rs_maint_force_min_ok(
                    index,
                    opt_slice(sel, n as usize),
                    n,
                    kb * 1024,
                    kc,
                    sift_cpg_mrg_mostly_dead_cb,
                );
                if min_ok {
                    let all_p = if !kc {
                        true
                    } else {
                        let dc = merge::directory_parts(index, snap.cast())?;
                        sift_rs_maint_all_part(
                            sel,
                            n,
                            dc.entries.cast::<SiftSegEntry>(),
                            dc.parts.cast::<SiftDirPartC>(),
                            dc.count as c_int,
                        )
                    };
                    if all_p {
                        return Ok(0);
                    }
                }
            }
            if n > fan {
                n = sift_rs_maint_cheapest_window(sel, n, fan);
                MAINT_FORCE_BOUNDED.store(true, Ordering::Relaxed);
            }
            if n > 0 && sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) {
                return Ok(0);
            }
            return Ok(n);
        }
        let mut n;
        if MAINT_PART_KB.load(Ordering::Relaxed) == 0 {
            n = merge_pick(snap.cast(), false, false)?;
            if n > 0
                && (sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n)
                    || clean_apart(index, nsegs, sel, n, env.vac_cap)?)
            {
                n = merge_pick(snap.cast(), false, true)?;
            }
        } else {
            let dc = merge::directory_parts(index, snap.cast())?;
            let ents = dc.entries.cast::<SiftSegEntry>();
            let parts = dc.parts.cast::<SiftDirPartC>();
            let (np, pol_ptr) = (dc.count as c_int, dc.policy);
            let nh = if np > 0 { (*parts).first } else { 0 };
            let cc = merge::copy_directory(snap.cast())?;
            let ov = cc.copy;
            let ov_segs = cc.segments.cast::<SiftSegEntry>();
            let ov_nsegs_p = cc.count.cast::<c_int>();
            if np == 0 {
                sift_rs_maint_keep_overlays(ov_segs, ov_nsegs_p);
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
            let pick_res = merge_pick(ov, false, false);
            dir_free(ov.cast());
            n = pick_res?;
            if n == 0 && np > 0 {
                let last_p = &*parts.add((np - 1) as usize);
                let m = last_p.first + last_p.n - nh;
                n = sift_rs_maint_pick_ov_runs(
                    ents.add(nh as usize),
                    m as c_int,
                    SIFT_MERGE_FANIN,
                    SIFT_MERGE_ENTRIES_FANIN,
                    pol_ptr,
                    sift_cpg_mrg_same_tier_cb,
                    sel,
                );
            }
            if n == 0
                || { sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) }
                || clean_apart(index, nsegs, sel, n, env.vac_cap)?
            {
                let nb = pick_big_overlays_impl(index, snap, env, sel)?;
                n = if nb > 0 {
                    nb
                } else {
                    merge_pick(snap.cast(), false, true)?
                };
            }
        }
        Ok(if n > fan {
            sift_rs_maint_cheapest_window(sel, n, fan)
        } else {
            n
        })
    }
}
pub(crate) struct MergeSwitchImplArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) in_segs: *const SiftSegEntry,
    pub(crate) n: c_int,
    pub(crate) out_segs: *const SiftSegEntry,
    pub(crate) nout: c_int,
    pub(crate) start: i64,
    pub(crate) pf: c_int,
    pub(crate) pn: c_int,
    pub(crate) lo0: *const SiftBound,
    pub(crate) known: *const [u8; SIFT_BOUND_BYTES],
}
pub(crate) fn merge_switch_impl(
    MergeSwitchImplArgs {
        index,
        in_segs,
        n,
        out_segs,
        nout,
        start,
        pf,
        pn,
        lo0,
        known,
    }: MergeSwitchImplArgs,
) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    let pn = if crate::maint::sift_test_col_record_partitions.load(Ordering::Relaxed) {
        pn
    } else {
        0
    };
    let mut docs: i64 = 0;
    for i in 0..(nout.max(0) as usize) {
        docs += unsafe { (*out_segs.add(i)).ndocs } as i64;
    }
    let mut lo = vec![[0u8; SIFT_BOUND_BYTES]; (pn.max(1)) as usize];
    if pn > 0 {
        let mcxt = unsafe { sift_cpg_mcxt_current() };
        unsafe {
            sift_rs_maint_switch_bounds(SiftRsMaintSwitchBoundsArgs {
                index,
                mcxt,
                out: out_segs,
                pf,
                pn,
                lo0,
                known,
                lo_out: lo.as_mut_ptr(),
                bound_cb: crate::maint::maintenance_hooks::sift_cpg_mnt_seg_bound_cb,
            })
        }?;
    }
    merge::commit_inputs(merge::CommitInputsArgs {
        index,
        inputs: in_segs.cast_mut().cast(),
        input_count: i64::from(n),
        outputs: out_segs.cast_mut().cast(),
        output_count: i64::from(nout),
        start,
        docs,
        first: i64::from(pf),
        parts: i64::from(pn),
        low: lo.as_mut_ptr().cast(),
    })?;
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
    unsafe {
        let fc = merge::scope_family(index, i64::from(s), all_snap, false)?;
        let fam = fc.family;
        let fam_segs = fc.segments.cast::<SiftSegEntry>();
        let fam_nsegs = fc.count.cast::<c_int>();
        let leaf = fc.leaf as c_int;
        if !force {
            sift_rs_maint_keep_overlays(fam_segs, fam_nsegs);
        }
        let mut n = merge::pick(index, fam, force, sel.cast(), false)
            .inspect_err(|_| dir_free(fam.cast()))? as c_int;
        let wm_kb = (env.maint_mem / 1024) as c_int;
        if force && n > 1 {
            let settled = sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n);
            let mut ap = settled;
            if !ap {
                let (ch, bytes, rows, runs) = scope_chained_impl(index, sel, n, leaf)?;
                if ch {
                    let pkb = MAINT_PART_KB.load(Ordering::Relaxed);
                    let pb = if pkb > 0 { (pkb as u64) * 1024 } else { 0 };
                    ap = !runs || n <= sift_rs_maint_merge_parts(bytes, rows, pb, true);
                }
            }
            if ap {
                n = 0;
            }
        } else if !force && n > 1 && sift_rs_maint_merge_settled(env.relid, wm_kb, sel, n) {
            let picked = merge::pick(index, fam, false, sel.cast(), true);
            dir_free(fam.cast());
            return Ok(picked? as c_int);
        }
        dir_free(fam.cast());
        Ok(n)
    }
}
fn scope_chained_impl(
    index: *mut HostRel,
    sel: *const SiftSegEntry,
    n: c_int,
    leaf: c_int,
) -> Result<(bool, u64, u64, bool), SiftError> {
    unsafe {
        let c = merge::segment_context()?;
        let scx = c.cast::<HostMemCtx>();
        let (mut bytes, mut rows, mut runs, mut ch) = (0u64, 0u64, false, false);
        let res = sift_rs_maint_scope_chained(SiftRsMaintScopeChainedArgs {
            index,
            scx,
            sel: opt_slice(sel, n.max(0) as usize),
            n,
            leaf,
            bytes_out: &mut bytes,
            rows_out: &mut rows,
            runs_out: &mut runs,
            ok_out: &mut ch,
        });
        let _ = host_mcxt_delete(scx);
        res?;
        Ok((ch, bytes, rows, runs))
    }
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
                dir_free(all.cast());
                return Err(e);
            }
        }
    }
    dir_free(all.cast());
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
    dir_free(all.cast());
    res?;
    Ok(prog)
}
pub unsafe fn sift_rs_maint_wbuf_read_due_idx(
    index: *mut HostRel,
    out_due: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let env = read_env(index)?;
        let (snap, segs, nsegs, meta) = dir_read(index, false)?;
        let mut due = false;
        let res = sift_rs_maint_wbuf_read_due(
            index,
            meta,
            opt_slice(segs, nsegs.max(0) as usize),
            f64::from(env.unit_limit) / 4.0,
            sift_cpg_mrg_wbuf_decoded_cb,
            &mut due,
        );
        dir_free(snap.cast());
        res?;
        *out_due = due;
        Ok(())
    }
}
pub unsafe fn sift_rs_maint_wbuf_share_due_idx(
    index: *mut HostRel,
    out_due: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (snap, segs, nsegs, _) = dir_read(index, false)?;
    let mut rows = 0u64;
    for e in unsafe { opt_slice(segs, nsegs.max(0) as usize) } {
        if e.kind == SIFT_SEG_IMMUTABLE {
            rows += e.ndocs;
        }
    }
    let res = buf_share_due(index, segs, nsegs, rows);
    dir_free(snap.cast());
    let due = res?;
    *out_due = due;
    Ok(())
}
pub unsafe fn sift_rs_maint_mostly_dead_idx(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    out_dead: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let env = read_env(index)?;
        let mcxt = sift_cpg_mcxt_current();
        sift_rs_maint_mostly_dead(index, e, mcxt, env.dead_pct, out_dead)
    }
}
pub unsafe fn sift_rs_maint_rewrite_due_idx(
    index: *mut HostRel,
    out_why: *mut *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let env = read_env(index)?;
        MAINT_PASS_BYTES.store(0, Ordering::Relaxed);
        MAINT_PASS_GEN.store(0, Ordering::Relaxed);
        MAINT_OVERLAY_ASKED.store(false, Ordering::Relaxed);
        MAINT_REDECIDED.store(false, Ordering::Relaxed);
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
        let part = MAINT_PART_KB.load(Ordering::Relaxed) > 0;
        let res = (|| -> Result<*const c_char, SiftError> {
            let vc = merge::open_view(index, snap, cx.cast())?;
            let v = vc.view.cast::<RewriteViewC>();
            let v_n = (*v).n.max(1) as usize;
            let (conn_stale, ko) = ((*v).conn_stale, (*v).nkover);
            let mut take = vec![false; v_n];
            let (mut ev, mut ov_ok) = (OverlayEvC::default(), false);
            sift_rs_maint_overlay_set(
                env.is_index && env.key_cut,
                if env.is_index && env.key_cut {
                    env.cut_leaf
                } else {
                    0
                },
                env.max_wal_mb,
                &*v,
                take.as_mut_ptr(),
                &mut ev,
                &mut ov_ok,
            )?;
            let ax = merge::rewrite_stats(index, snap)?;
            let merge::RewriteStatsResult {
                scans_paid,
                covered,
                shared,
                shared_listed,
            } = ax;
            let ov_due = ov_ok
                && sift_rs_maint_overlay_worth(
                    scans_paid as f64,
                    ev.forced,
                    ev.n,
                    ev.rows,
                    ev.units,
                    ev.sum,
                    ev.cover,
                );
            let (mut rows, mut listed, mut dirty, mut over_listed, mut stale) =
                (0u64, 0u64, 0u64, 0u64, false);
            sift_rs_maint_rewrite_due_tally(SiftRsMaintRewriteDueTallyArgs {
                vr: &*v,
                part,
                key_cut: env.key_cut,
                rows_out: &mut rows,
                listed_out: &mut listed,
                dirty_out: &mut dirty,
                over_listed_out: &mut over_listed,
                stale_out: &mut stale,
            })?;
            let buf_due = buf_share_due(index, segs, nsegs, rows)?;
            let frag = f64::from_bits(SIFT_COL_AUTO_MERGE_FRAGMENTATION.load(Ordering::Relaxed));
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
                MAINT_OVERLAY_ASKED.store(true, Ordering::Relaxed);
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
        let _ = host_mcxt_delete(cx);
        dir_free(snap.cast());
        let why = res?;
        merge::assert_memory(mt)?;
        *out_why = why;
        Ok(())
    }
}
