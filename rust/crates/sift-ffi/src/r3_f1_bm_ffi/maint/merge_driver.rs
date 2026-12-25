//! Rust drivers for Format 1 segment merge selection, rewrite-due evaluation, rolling merge,
//! merge-next step orchestration, merge switch, write-buffer read/share checks, and scope merge
//! stepping (eliminating `src/host_pg/f1_pg_merge_ext.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::flip7_core_root::range::SiftBound;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_host_pg_mcxt_delete,
};
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::maint::inspect_orch::sift_rs_maint_buf_rows;
use crate::r3_f1_bm_ffi::maint::merge_exec::merge_segments_simple;
use crate::r3_f1_bm_ffi::maint::merge_orch::{
    sift_rs_maint_force_min_ok, sift_rs_maint_pick_ov_runs, sift_rs_maint_switch_bounds,
    sift_rs_maint_use_partitions,
};
use crate::r3_f1_bm_ffi::maint::orch::{
    sift_rs_maint_clean_apart, sift_rs_maint_keep_overlays, sift_rs_maint_rewrite_due_tally,
    sift_rs_maint_scope_chained, sift_rs_maint_wbuf_read_due,
};
use crate::r3_f1_bm_ffi::maint::pick::{
    SbSpansC, sift_rs_maint_cheapest_window, sift_rs_maint_merge_settled, sift_rs_maint_segs_settle,
};
use crate::r3_f1_bm_ffi::maint::pick_orch::{
    OverlayEvC, RewriteViewC, RollStepC, sift_rs_maint_all_part, sift_rs_maint_mostly_dead,
    sift_rs_maint_overlay_set, sift_rs_maint_pick_big_overlays_view,
    sift_rs_maint_pick_rewrite_view,
};
use crate::r3_f1_bm_ffi::maint::{
    maint_after_build, maint_force_bounded, maint_merge_workers, maint_overlay_asked,
    maint_part_kb, maint_pass_bytes, maint_pass_gen, maint_redecided,
    sift_col_auto_merge_buffer_pct, sift_col_auto_merge_fragmentation, sift_rs_maint_is_partition,
    sift_rs_maint_merge_parts, sift_rs_maint_overlay_worth,
};
use crate::r3_f1_bm_ffi::root::verify_orch::SiftDirPartC;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_close;

pub(crate) const SIFT_DIR_WIDE_MAX: u64 = 32_768;
const SIFT_SEG_SCOPE: u16 = 8;
const SIFT_SEG_UNIT: u16 = 0x8000;
const SIFT_MERGE_FANIN: c_int = 8;
const SIFT_MERGE_ENTRIES_FANIN: c_int = 32;
pub(crate) const SIFT_GOAL_REWRITE: c_int = 3;
pub(crate) const SIFT_STEP_IDLE: c_int = 0;
pub(crate) const SIFT_STEP_DONE: c_int = 1;
const MERGE_PER_INPUT_BYTES: usize = 196_608;
pub(crate) const ROLL_PIECES: usize = 8;

const MRG_OP_ENV: c_int = 1;
const MRG_OP_DIR_READ: c_int = 2;
pub(crate) const MRG_OP_DIR_FREE: c_int = 3;
const MRG_OP_VIEW_OPEN: c_int = 4;
const MRG_OP_REWRITE_AUX: c_int = 5;
const MRG_OP_MEM_ASSERT: c_int = 6;
const MRG_OP_CLEAN_APART_CX: c_int = 7;
const MRG_OP_DIR_PARTS: c_int = 8;
const MRG_OP_MERGE_PICK: c_int = 9;
const MRG_OP_MERGE_PICK_DEAD: c_int = 10;
const MRG_OP_DIR_COPY: c_int = 11;
const MRG_OP_SWITCH_COMMIT: c_int = 12;
pub(crate) const MRG_OP_STEP_BEGIN: c_int = 13;
pub(crate) const MRG_OP_REDECIDE: c_int = 14;
pub(crate) const MRG_OP_AUTO_KEYS: c_int = 15;
pub(crate) const MRG_OP_TRY_PAR_MERGE: c_int = 17;
pub(crate) const MRG_OP_SCOPE_REFILL_DUE: c_int = 18;
const MRG_OP_SCOPE_FAM: c_int = 20;
const MRG_OP_ALLOC_MCXT: c_int = 22;

unsafe extern "C" {
    fn sift_cpg_mrg_op(op: c_int, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_cpg_mrg_wbuf_decoded_cb(idx: *mut c_void, meta: *const c_void, gen_id: u64) -> u64;
    fn sift_cpg_mrg_spans_cb(seg: *mut SiftColSegmentC, out: *mut SbSpansC);
    fn sift_cpg_mrg_same_tier_cb(pol: *const c_void, e: *const SiftSegEntry, k: c_int) -> bool;
    fn sift_cpg_mrg_mostly_dead_cb(idx: *mut c_void, e: *const SiftSegEntry) -> bool;
    fn sift_cpg_mrg_sw_bound_cb(
        seg: *mut SiftColSegmentC,
        hi: bool,
        b: *mut SiftBound,
        ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub(crate) fn mrg_op(op: c_int, c: &mut CpgCall) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_mrg_op(op, c, eb) })
}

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

pub(crate) fn read_env(index: *mut c_void) -> Result<MrgEnv, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    mrg_op(MRG_OP_ENV, &mut c)?;
    let [vac_cap, maint_mem_u, fanin_lim, unit_lim, relid_u, dead_u] = c.u;
    let [cut_leaf, nscope, vac_limit_mb, max_wal_mb, max_par_maint, _] = c.i;
    let [is_index, key_cut, in_parallel, _] = c.b;
    Ok(MrgEnv {
        relid: relid_u as u32,
        is_index,
        key_cut,
        cut_leaf: cut_leaf as c_int,
        nscope: nscope as c_int,
        vac_cap,
        vac_limit_mb: vac_limit_mb as c_int,
        maint_mem: maint_mem_u as usize,
        max_wal_mb: max_wal_mb as c_int,
        max_par_maint: max_par_maint as c_int,
        fanin_limit: fanin_lim as usize,
        dead_pct: dead_u as c_int,
        unit_limit: unit_lim as u32,
        in_parallel,
    })
}

pub(crate) fn dir_read(
    index: *mut c_void,
    col_dir: bool,
) -> Result<(*mut c_void, *mut SiftSegEntry, c_int, *const c_void), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.b[0] = col_dir;
    mrg_op(MRG_OP_DIR_READ, &mut c)?;
    Ok((c.p[0], c.p[1].cast(), c.i[0] as c_int, c.p[2]))
}

pub(crate) fn dir_free(snap: *mut c_void) {
    let mut c = CpgCall::default();
    c.p[0] = snap;
    let _ = mrg_op(MRG_OP_DIR_FREE, &mut c);
}

fn use_partitions(segs: *const SiftSegEntry, nsegs: c_int, env: &MrgEnv) {
    unsafe {
        sift_rs_maint_use_partitions(segs, nsegs, env.vac_cap, env.vac_limit_mb, env.maint_mem);
    }
}

pub(crate) fn par_bytes() -> u64 {
    #[cfg(feature = "testing")]
    {
        (crate::r3_f1_bm_ffi::build::sift_test_col_merge_par_kb.load(Ordering::Relaxed) as u64)
            * 1024
    }
    #[cfg(not(feature = "testing"))]
    {
        12u64 << 20
    }
}

pub(crate) fn pass_limit(env: &MrgEnv) -> u64 {
    #[cfg(feature = "testing")]
    {
        let pkb = crate::r3_f1_bm_ffi::maint::sift_test_col_pass_kb.load(Ordering::Relaxed);
        if pkb > 0 {
            return (pkb as u64) * 1024;
        }
    }
    (env.maint_mem as u64) * 16
}

fn buf_share_due(
    index: *mut c_void,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    rows: u64,
) -> Result<bool, SiftError> {
    let mut buf = 0u64;
    host_try(|eb| unsafe { sift_rs_maint_buf_rows(index, segs, nsegs, &mut buf, eb) })?;
    let pct = f64::from_bits(sift_col_auto_merge_buffer_pct.load(Ordering::Relaxed));
    Ok(buf > 0 && (buf as f64) * 100.0 > pct * ((rows + buf) as f64))
}

fn is_ov_entry(e: &SiftSegEntry) -> bool {
    e.kind == SIFT_SEG_IMMUTABLE
        && (e.flags & (SIFT_SEG_SCOPE | SIFT_SEG_UNIT)) == 0
        && !unsafe { sift_rs_maint_is_partition(e) }
}

fn clean_apart(
    index: *mut c_void,
    snap_nsegs: c_int,
    sel: *const SiftSegEntry,
    n: c_int,
    vac_cap: u64,
) -> Result<bool, SiftError> {
    if snap_nsegs > SIFT_MERGE_ENTRIES_FANIN {
        return Ok(false);
    }
    let mut c = CpgCall::default();
    mrg_op(MRG_OP_CLEAN_APART_CX, &mut c)?;
    let scx = c.p[0].cast::<HostMemCtx>();
    let old = unsafe { sift_cpg_mcxt_switch(scx) };
    let mut apart = false;
    let res = host_try(|eb| unsafe {
        sift_rs_maint_clean_apart(
            index,
            scx,
            sel,
            n,
            vac_cap,
            sift_cpg_mrg_spans_cb,
            &mut apart,
            eb,
        )
    });
    unsafe { sift_cpg_mcxt_switch(old) };
    let _ = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(scx, eb) });
    res?;
    Ok(apart)
}

fn close_view_segs(v: *const RewriteViewC) -> Result<(), SiftError> {
    let n = unsafe { (*v).n }.max(0) as usize;
    for i in 0..n {
        let seg = unsafe { *(*v).seg.add(i) };
        host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) })?;
    }
    Ok(())
}

fn pick_big_overlays_impl(
    index: *mut c_void,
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
    let mut ac = CpgCall::default();
    ac.p[0] = c"sift_col big overlay pick".as_ptr().cast_mut().cast();
    mrg_op(MRG_OP_ALLOC_MCXT, &mut ac)?;
    let cx = ac.p[0].cast::<HostMemCtx>();
    let mut vc = CpgCall::default();
    vc.p[0] = index;
    vc.p[1] = snap;
    vc.p[2] = cx.cast();
    let res = (|| -> Result<c_int, SiftError> {
        mrg_op(MRG_OP_VIEW_OPEN, &mut vc)?;
        let v = vc.p[0].cast::<RewriteViewC>();
        let n = unsafe { sift_rs_maint_pick_big_overlays_view(v, sel) };
        close_view_segs(v)?;
        Ok(n)
    })();
    let _ = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
    res
}

pub(crate) fn pick_rewrite_impl(
    index: *mut c_void,
    snap: *mut c_void,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
    cut: &mut bool,
    paced: &mut bool,
    rs: &mut RollStepC,
) -> Result<c_int, SiftError> {
    let mut ac = CpgCall::default();
    ac.p[0] = c"sift_col rewrite pick".as_ptr().cast_mut().cast();
    mrg_op(MRG_OP_ALLOC_MCXT, &mut ac)?;
    let cx = ac.p[0].cast::<HostMemCtx>();
    use_partitions(segs, nsegs, env);
    let res = (|| -> Result<c_int, SiftError> {
        let mut vc = CpgCall::default();
        vc.p[0] = index;
        vc.p[1] = snap;
        vc.p[2] = cx.cast();
        mrg_op(MRG_OP_VIEW_OPEN, &mut vc)?;
        let v = vc.p[0].cast::<RewriteViewC>();
        let dir_units = vc.u[0];
        let v_n = unsafe { (*v).n }.max(1) as usize;
        let mut bounded_buf = vec![false; v_n];
        rs.bounded = bounded_buf.as_mut_ptr();
        let mut nsel: c_int = 0;
        let p_res = host_try(|eb| unsafe {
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
                eb,
            )
        });
        let close_res = close_view_segs(v);
        p_res?;
        close_res?;
        if rs.on {
            // Persist `bounded` in `CurrentMemoryContext` (step context) if rolling merge will use it.
            let mut bc = CpgCall::default();
            bc.p[0] = bounded_buf.as_ptr().cast_mut().cast();
            bc.u[0] = v_n as u64;
            bc.b[0] = true;
            mrg_op(MRG_OP_ALLOC_MCXT, &mut bc)?;
            rs.bounded = bc.p[0].cast();
            rs.win.bounded = rs.bounded;
        }
        Ok(nsel)
    })();
    let _ = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
    res
}

pub(crate) fn pick_merge_impl(
    index: *mut c_void,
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
    let mut ec = CpgCall::default();
    ec.p[0] = index;
    ec.i[0] = p_workers as i64;
    mrg_op(MRG_OP_ENV, &mut ec)?;
    let par_budget = ec.u[1] as usize;
    let fan = ((par_budget * 2 / 5 / MERGE_PER_INPUT_BYTES)
        .max(2)
        .min(env.fanin_limit)) as c_int;
    use_partitions(segs, nsegs, env);
    maint_force_bounded.store(false, Ordering::Relaxed);
    let wm_kb = (env.maint_mem / 1024) as c_int;

    let merge_pick = |s_ptr: *mut c_void, frc: bool, dead: bool| -> Result<c_int, SiftError> {
        let mut pc = CpgCall::default();
        pc.p[0] = index;
        pc.p[1] = s_ptr;
        pc.p[2] = sel.cast();
        pc.b[0] = frc;
        mrg_op(
            if dead {
                MRG_OP_MERGE_PICK_DEAD
            } else {
                MRG_OP_MERGE_PICK
            },
            &mut pc,
        )?;
        Ok(pc.i[0] as c_int)
    };

    if force {
        let mut n = merge_pick(snap, true, false)?;
        if n > 0 {
            let kc = env.is_index && env.key_cut;
            #[allow(unused_mut)]
            let mut kb = maint_part_kb.load(Ordering::Relaxed) as u64;
            #[cfg(feature = "testing")]
            {
                let skb =
                    crate::r3_f1_bm_ffi::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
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
                    let mut dc = CpgCall::default();
                    dc.p[0] = index;
                    dc.p[1] = snap;
                    mrg_op(MRG_OP_DIR_PARTS, &mut dc)?;
                    unsafe {
                        sift_rs_maint_all_part(
                            sel,
                            n,
                            dc.p[0].cast::<SiftSegEntry>(),
                            dc.p[1].cast::<SiftDirPartC>(),
                            dc.i[0] as c_int,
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
        let mut dc = CpgCall::default();
        dc.p[0] = index;
        dc.p[1] = snap;
        mrg_op(MRG_OP_DIR_PARTS, &mut dc)?;
        let ents = dc.p[0].cast::<SiftSegEntry>();
        let parts = dc.p[1].cast::<SiftDirPartC>();
        let np = dc.i[0] as c_int;
        let pol_ptr = dc.p[2];
        let nh = if np > 0 { unsafe { (*parts).first } } else { 0 };
        let mut cc = CpgCall::default();
        cc.p[0] = snap;
        mrg_op(MRG_OP_DIR_COPY, &mut cc)?;
        let ov = cc.p[0];
        let ov_segs = cc.p[1].cast::<SiftSegEntry>();
        let ov_nsegs_p = cc.p[2].cast::<c_int>();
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
    index: *mut c_void,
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
        if !crate::r3_f1_bm_ffi::maint::sift_test_col_record_partitions.load(Ordering::Relaxed) {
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
        host_try(|eb| unsafe {
            sift_rs_maint_switch_bounds(
                index,
                mcxt,
                out_segs,
                pf,
                pn,
                lo0,
                known,
                lo.as_mut_ptr(),
                sift_cpg_mrg_sw_bound_cb,
                eb,
            )
        })?;
    }
    let mut sc = CpgCall::default();
    sc.p[0] = index;
    sc.p[1] = in_segs.cast_mut().cast();
    sc.p[2] = out_segs.cast_mut().cast();
    sc.p[3] = lo.as_mut_ptr().cast();
    sc.i[0] = i64::from(n);
    sc.i[1] = i64::from(nout);
    sc.i[2] = start;
    sc.i[3] = docs;
    sc.i[4] = i64::from(pf);
    sc.i[5] = i64::from(pn);
    mrg_op(MRG_OP_SWITCH_COMMIT, &mut sc)?;
    if nout >= n {
        let env = read_env(index)?;
        unsafe {
            sift_rs_maint_segs_settle(env.relid, (env.maint_mem / 1024) as c_int, out_segs, nout)
        };
    }
    Ok(())
}

fn scope_pick_impl(
    index: *mut c_void,
    all_snap: *mut c_void,
    s: c_int,
    force: bool,
    env: &MrgEnv,
    sel: *mut SiftSegEntry,
) -> Result<c_int, SiftError> {
    let mut fc = CpgCall::default();
    fc.p[0] = index;
    fc.p[1] = all_snap;
    fc.i[0] = i64::from(s);
    mrg_op(MRG_OP_SCOPE_FAM, &mut fc)?;
    let fam = fc.p[0];
    let fam_segs = fc.p[1].cast::<SiftSegEntry>();
    let fam_nsegs = fc.p[2].cast::<c_int>();
    let leaf = fc.i[0] as c_int;
    if !force {
        unsafe { sift_rs_maint_keep_overlays(fam_segs, fam_nsegs) };
    }
    let mut pc = CpgCall::default();
    pc.p[0] = index;
    pc.p[1] = fam;
    pc.p[2] = sel.cast();
    pc.b[0] = force;
    let pick_res = mrg_op(MRG_OP_MERGE_PICK, &mut pc);
    if pick_res.is_err() {
        dir_free(fam);
        pick_res?;
    }
    let mut n = pc.i[0] as c_int;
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
        let mut dc = CpgCall::default();
        dc.p[0] = index;
        dc.p[1] = fam;
        dc.p[2] = sel.cast();
        let dres = mrg_op(MRG_OP_MERGE_PICK_DEAD, &mut dc);
        dir_free(fam);
        dres?;
        return Ok(dc.i[0] as c_int);
    }
    dir_free(fam);
    Ok(n)
}

fn scope_chained_impl(
    index: *mut c_void,
    sel: *const SiftSegEntry,
    n: c_int,
    leaf: c_int,
) -> Result<(bool, u64, u64, bool), SiftError> {
    let mut c = CpgCall::default();
    mrg_op(MRG_OP_CLEAN_APART_CX, &mut c)?;
    let scx = c.p[0].cast::<HostMemCtx>();
    let (mut bytes, mut rows, mut runs, mut ch) = (0u64, 0u64, false, false);
    let res = host_try(|eb| unsafe {
        sift_rs_maint_scope_chained(
            index, scx, sel, n, leaf, &mut bytes, &mut rows, &mut runs, &mut ch, eb,
        )
    });
    let _ = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(scx, eb) });
    res?;
    Ok((ch, bytes, rows, runs))
}

fn scope_merge_due_impl(index: *mut c_void, force: bool) -> Result<bool, SiftError> {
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

pub(crate) fn scope_merge_step_impl(index: *mut c_void, force: bool) -> Result<bool, SiftError> {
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
            let mut fc = CpgCall::default();
            fc.p[0] = index;
            fc.p[1] = all;
            fc.i[0] = i64::from(s);
            fc.b[0] = true;
            mrg_op(MRG_OP_SCOPE_FAM, &mut fc)?;
            let leaf = fc.i[0] as c_int;
            let (ch, _, _, _) = scope_chained_impl(index, sel.as_mut_ptr(), n, leaf)?;
            prog = !ch;
            #[cfg(feature = "testing")]
            {
                let lim = crate::r3_f1_bm_ffi::maint::sift_test_col_scope_merge_limit
                    .load(Ordering::Relaxed);
                let cur = crate::r3_f1_bm_ffi::maint::sift_test_col_scope_merges
                    .fetch_add(1, Ordering::Relaxed);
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_wbuf_read_due_idx(
    index: *mut c_void,
    out_due: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let env = read_env(index)?;
        let (snap, segs, nsegs, meta) = dir_read(index, false)?;
        let mut due = false;
        let res = host_try(|heb| unsafe {
            sift_rs_maint_wbuf_read_due(
                index,
                meta,
                segs,
                nsegs,
                f64::from(env.unit_limit) / 4.0,
                sift_cpg_mrg_wbuf_decoded_cb,
                &mut due,
                heb,
            )
        });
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_wbuf_share_due_idx(
    index: *mut c_void,
    out_due: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let (snap, segs, nsegs, _) = dir_read(index, false)?;
        let mut rows = 0u64;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_IMMUTABLE {
                rows += e.ndocs;
            }
        }
        let res = buf_share_due(index, segs, nsegs, rows);
        dir_free(snap);
        let due = res?;
        unsafe { *out_due = due };
        Ok(())
    })
}

/// Rust driver for `sift_col_mostly_dead`.
///
/// # Safety
/// `index`, `e`, `out_dead`, `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_mostly_dead_idx(
    index: *mut c_void,
    e: *const SiftSegEntry,
    out_dead: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let env = read_env(index)?;
        let mcxt = unsafe { sift_cpg_mcxt_current() };
        host_try(|heb| unsafe {
            sift_rs_maint_mostly_dead(index, e, mcxt, env.dead_pct, out_dead, heb)
        })
    })
}

/// Rust driver for `maint_rewrite_due`.
///
/// # Safety
/// `index`, `out_why`, `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_rewrite_due_idx(
    index: *mut c_void,
    out_why: *mut *const c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let env = read_env(index)?;
        maint_pass_bytes.store(0, Ordering::Relaxed);
        maint_pass_gen.store(0, Ordering::Relaxed);
        maint_overlay_asked.store(false, Ordering::Relaxed);
        maint_redecided.store(false, Ordering::Relaxed);

        let mut ac = CpgCall::default();
        ac.p[0] = c"sift_col rewrite due".as_ptr().cast_mut().cast();
        ac.i[0] = 1;
        ac.u[0] = env.maint_mem as u64;
        mrg_op(MRG_OP_ALLOC_MCXT, &mut ac)?;
        let cx = ac.p[0].cast::<HostMemCtx>();
        let mt = ac.p[1];
        let (snap, segs, nsegs, _) = dir_read(index, true)?;
        use_partitions(segs, nsegs, &env);
        let part = maint_part_kb.load(Ordering::Relaxed) > 0;
        let res = (|| -> Result<*const c_char, SiftError> {
            let mut vc = CpgCall::default();
            vc.p[0] = index;
            vc.p[1] = snap;
            vc.p[2] = cx.cast();
            mrg_op(MRG_OP_VIEW_OPEN, &mut vc)?;
            let v = vc.p[0].cast::<RewriteViewC>();
            let v_n = unsafe { (*v).n }.max(1) as usize;
            let conn_stale = unsafe { (*v).conn_stale };
            let ko = unsafe { (*v).nkover };
            let mut take = vec![false; v_n];
            let mut ev = OverlayEvC::default();
            let mut ov_ok = false;
            host_try(|heb| unsafe {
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
                    heb,
                )
            })?;
            let mut ax = CpgCall::default();
            ax.p[0] = index;
            ax.p[1] = snap;
            mrg_op(MRG_OP_REWRITE_AUX, &mut ax)?;
            let [scans_paid, covered, shared, shared_listed, ..] = ax.u;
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
            host_try(|heb| unsafe {
                sift_rs_maint_rewrite_due_tally(
                    v,
                    part,
                    env.key_cut,
                    &mut rows,
                    &mut listed,
                    &mut dirty,
                    &mut over_listed,
                    &mut stale,
                    heb,
                )
            })?;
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
                let mut srd = CpgCall::default();
                srd.p[0] = index;
                mrg_op(MRG_OP_SCOPE_REFILL_DUE, &mut srd)?;
                if stale || srd.b[0] {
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
        let _ = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(cx, heb) });
        dir_free(snap);
        let why = res?;
        let mut ma = CpgCall::default();
        ma.p[0] = mt;
        mrg_op(MRG_OP_MEM_ASSERT, &mut ma)?;
        unsafe { *out_why = why };
        Ok(())
    })
}
