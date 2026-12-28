#![forbid(unsafe_code)]

//! Safe Rust orchestration engines for Format 2 VACUUM staging (`vs_stage_body`),
//! partition settling (`sift_r3_vac_settle_try`), full VACUUM lifecycle
//! (`sift_r3_vac_run_try`), granule dead-row selection, oldest-first partition
//! settle loop, and relstats dirty check (`src/table/f2/vac_pg.c`).

use sift_abi::format::SIFT_PART_FLAG_PACKED_SLOT;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::xid::xid_precedes;

pub const SIFT_MAINT_WINDOW: usize = 64;

#[derive(Copy, Clone, Debug, Default)]
pub struct VacStagePartMeta {
    pub level: u8,
    pub flags: u32,
    pub has_dv: bool,
    pub needs_compact: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct VacStageItemMeta {
    pub same_gen: bool,
    pub nbytes: u64,
    pub part_mem: u64,
}

/// Initialization parameters returned by `F2VacFullHost::vac_begin`.
#[derive(Copy, Clone, Debug, Default)]
pub struct VacRunInit {
    pub nparts: i32,
    pub old_fx: u64,
    pub rewrite_budget: u64,
    pub use_window: bool,
    pub skip_indexes: bool,
}

/// Host abstraction for `vs_stage_body`.
pub trait F2VacStageHost {
    type Err;

    fn stage_preflight(&mut self) -> Result<i32, Self::Err>;
    fn stage_classify_next(&mut self, metas: &mut Vec<VacStagePartMeta>)
    -> Result<bool, Self::Err>;
    fn stage_classify_apply(
        &mut self,
        keep_flags: &[bool],
        maint: bool,
        compat: bool,
        finish: bool,
    ) -> Result<u32, Self::Err>;
    fn stage_batch_begin(&mut self) -> Result<(u64, u64), Self::Err>;
    fn stage_ord_next(&mut self) -> Result<Option<VacStageItemMeta>, Self::Err>;
    fn stage_grp_write(&mut self) -> Result<(), Self::Err>;
    fn stage_flush_window(
        &mut self,
        bytes: u64,
        count: i32,
        rem: &mut u64,
        final_win: bool,
    ) -> Result<(), Self::Err>;
    fn stage_batch_publish(
        &mut self,
        left: &mut u64,
        rem: u64,
        plan: &mut bool,
    ) -> Result<(), Self::Err>;
    fn stage_batch_end(&mut self) -> Result<i32, Self::Err>;
}

/// Runs `vs_stage_body` classification, survivor rewrite, and chunk-window
/// batch orchestration in safe Rust.
pub fn run_vac_stage<H: F2VacStageHost>(
    host: &mut H,
    left: &mut u64,
    plan: &mut bool,
    deferred: &mut bool,
) -> Result<bool, H::Err> {
    match host.stage_preflight()? {
        0 => return Ok(true),
        1 => return Ok(false),
        _ => {}
    }
    let mut compat = true;
    let mut maint = false;
    let mut metas = Vec::new();
    let mut keep_flags = Vec::new();
    while host.stage_classify_next(&mut metas)? {
        keep_flags.clear();
        for m in &metas {
            if (m.flags & SIFT_PART_FLAG_PACKED_SLOT) != 0 {
                compat = false;
                break;
            }
            if m.needs_compact {
                keep_flags.push(false);
            } else {
                maint |= m.level > 0 || (m.flags & SIFT_PART_FLAG_UNFROZEN) != 0 || m.has_dv;
                keep_flags.push(true);
            }
        }
        let _ = host.stage_classify_apply(&keep_flags, maint, compat, false)?;
        if !compat {
            let _ = host.stage_classify_apply(&[], maint, false, true)?;
            return Ok(false);
        }
    }
    let runs = host.stage_classify_apply(&[], maint, true, true)?;
    if runs == 0 {
        return Ok(!maint);
    }
    let (obdg, bdg) = host.stage_batch_begin()?;
    let mut rem = *left;
    let body_res: Result<(), H::Err> = (|| {
        let mut by = 0u64;
        let mut mem = 0u64;
        let mut n = 0i32;
        while let Some(it) = host.stage_ord_next()? {
            if stage_window_should_flush(StageWindowShouldFlushArgs {
                n,
                same_gen: it.same_gen,
                cur_bytes: by,
                cur_mem: mem,
                item_bytes: it.nbytes,
                item_mem: it.part_mem,
                out_budget: obdg,
                mem_budget: bdg,
            }) {
                host.stage_flush_window(by, n, &mut rem, false)?;
                n = 0;
                by = 0;
                mem = 0;
            }
            host.stage_grp_write()?;
            n += 1;
            mem = mem.saturating_add(it.part_mem);
            by = by.saturating_add(it.nbytes);
        }
        host.stage_flush_window(by, n, &mut rem, true)?;
        host.stage_batch_publish(left, rem, plan)?;
        Ok(())
    })();
    let end_res = host.stage_batch_end();
    body_res?;
    match end_res? {
        1 => Ok(false),
        2 => {
            *deferred = true;
            Ok(true)
        }
        _ => Ok(true),
    }
}

/// `(has_col_delta, [(part_gen, needs_compact)])` returned by `settle_read_parts`.
pub type SettlePartsList = (bool, Vec<(u64, bool)>);

/// Host abstraction for `sift_r3_vac_settle_try`.
pub trait F2VacSettleHost {
    type Err;

    fn settle_delay(&mut self) -> Result<bool, Self::Err>;
    fn settle_try_stage(
        &mut self,
        left: &mut u64,
        plan: &mut bool,
        def: &mut bool,
    ) -> Result<bool, Self::Err>;
    fn settle_lock(&mut self) -> Result<(), Self::Err>;
    fn settle_unlock(&mut self) -> Result<(), Self::Err>;
    fn settle_cmp_planned(&mut self, left: &mut u64) -> Result<(), Self::Err>;
    fn settle_read_parts(&mut self) -> Result<Option<SettlePartsList>, Self::Err>;
    fn settle_seal_and_compact(
        &mut self,
        noncompact: &[u64],
        compact: &[u64],
        has_col_delta: bool,
        left: &mut u64,
    ) -> Result<(), Self::Err>;
    fn settle_pace_pay(&mut self) -> Result<(), Self::Err>;
}

/// Runs `sift_r3_vac_settle_try` orchestration in safe Rust.
pub fn run_vac_settle<H: F2VacSettleHost>(
    host: &mut H,
    keep_dead: bool,
    left: &mut u64,
) -> Result<bool, H::Err> {
    let held = host.settle_delay()?;
    let mut plan = false;
    let mut def = false;
    let mut need_lock = held;
    if !need_lock {
        let staged =
            *left != 0 && !keep_dead && host.settle_try_stage(left, &mut plan, &mut def)?;
        need_lock = !staged || plan;
    }
    if need_lock {
        host.settle_lock()?;
        let body: Result<(), H::Err> = (|| {
            let mut need_fallback = !held;
            if !need_fallback {
                let staged =
                    *left != 0 && !keep_dead && host.settle_try_stage(left, &mut plan, &mut def)?;
                need_fallback = !staged || plan;
            }
            if need_fallback {
                if plan {
                    host.settle_cmp_planned(left)?;
                } else if let Some((has_cd, parts)) = host.settle_read_parts()? {
                    let mut compact = Vec::new();
                    let mut noncompact = Vec::new();
                    for (part_gen, need) in parts {
                        if need {
                            compact.push(part_gen);
                        } else {
                            noncompact.push(part_gen);
                        }
                    }
                    host.settle_seal_and_compact(&noncompact, &compact, has_cd, left)?;
                }
            }
            Ok(())
        })();
        let unl = host.settle_unlock();
        body?;
        unl?;
    }
    host.settle_pace_pay()?;
    Ok(def)
}

/// Host abstraction for `sift_r3_vac_run_try`.
pub trait F2VacFullHost {
    type Err;

    fn vac_begin(&mut self) -> Result<VacRunInit, Self::Err>;
    fn vac_step_spent(&mut self) -> Result<bool, Self::Err>;
    fn vac_collect_part(&mut self, part_idx: i32) -> Result<(), Self::Err>;
    fn vac_flush_orphans(&mut self) -> Result<(bool, bool), Self::Err>;
    fn vac_part_oldest(&mut self, part_idx: i32) -> Result<u64, Self::Err>;
    fn vac_settle_window(&mut self, part_idxs: &[i32]) -> Result<Option<Vec<bool>>, Self::Err>;
    fn vac_settle_one(&mut self, part_idx: i32, rl: &mut u64) -> Result<bool, Self::Err>;
    fn vac_progress_vacuumed(&mut self, done: i32, total: i32) -> Result<(), Self::Err>;
    fn vac_checkpoint(&mut self, pub_fx: u64) -> Result<(), Self::Err>;
    fn vac_say_deferred(&mut self) -> Result<(), Self::Err>;
    fn vac_post_settle(&mut self, idef: bool, asw: bool) -> Result<bool, Self::Err>;
    fn vac_read_end(&mut self) -> Result<(), Self::Err>;
    fn vac_truncate_report(&mut self, rdef: bool) -> Result<bool, Self::Err>;
    fn vac_fini(&mut self, vok: bool) -> Result<(), Self::Err>;
}

/// Runs the full Format 2 VACUUM lifecycle (`sift_r3_vac_run_try`) in safe Rust.
pub fn run_vac_full<H: F2VacFullHost>(host: &mut H) -> Result<(), H::Err> {
    let init = host.vac_begin()?;
    let mut vok = false;
    let outer: Result<(), H::Err> = (|| {
        let mut rdef = false;
        let inner: Result<(), H::Err> = (|| {
            for i in 0..init.nparts {
                if host.vac_step_spent()? {
                    break;
                }
                host.vac_collect_part(i)?;
            }
            let (idef, asw) = host.vac_flush_orphans()?;
            let mut ord: Vec<(i32, u64)> = Vec::with_capacity(init.nparts.max(0) as usize);
            for i in 0..init.nparts {
                let oldest = host.vac_part_oldest(i)?;
                ord.push((i, oldest));
            }
            sort_parts_by_held(&mut ord);
            let mut set = init.old_fx;
            let mut pub_fx = ord.first().map_or(init.old_fx, |x| x.1);
            let mut rl = init.rewrite_budget;
            let mut win_defs: Option<Vec<bool>> = None;
            for (k, &(part_idx, _)) in ord.iter().enumerate() {
                if host.vac_step_spent()? {
                    break;
                }
                let rest = ord.get(k + 1).map_or(init.old_fx, |x| x.1);
                if init.use_window && k % SIFT_MAINT_WINDOW == 0 {
                    let end = (k + SIFT_MAINT_WINDOW).min(ord.len());
                    let idxs: Vec<i32> = ord[k..end].iter().map(|x| x.0).collect();
                    win_defs = host.vac_settle_window(&idxs)?;
                }
                if let Some(defs) = &win_defs {
                    rdef |= defs.get(k % SIFT_MAINT_WINDOW).copied().unwrap_or(false);
                } else {
                    rdef |= host.vac_settle_one(part_idx, &mut rl)?;
                }
                host.vac_progress_vacuumed((k + 1) as i32, init.nparts)?;
                let af = host.vac_part_oldest(part_idx)?;
                if af < set {
                    set = af;
                }
                let cand_pub = set.min(rest);
                if (k + 1) % 64 == 0 && pub_fx < cand_pub {
                    pub_fx = cand_pub;
                    host.vac_checkpoint(pub_fx)?;
                }
            }
            if rl == 0 {
                host.vac_say_deferred()?;
            }
            rdef |= rl == 0 || host.vac_step_spent()?;
            rdef |= host.vac_post_settle(idef, asw)?;
            Ok(())
        })();
        let rend = host.vac_read_end();
        inner?;
        rend?;
        vok = host.vac_truncate_report(rdef)?;
        Ok(())
    })();
    let fini = host.vac_fini(vok);
    outer?;
    fini
}

#[derive(Debug)]
pub struct StageWindowShouldFlushArgs {
    pub n: i32,
    pub same_gen: bool,
    pub cur_bytes: u64,
    pub cur_mem: u64,
    pub item_bytes: u64,
    pub item_mem: u64,
    pub out_budget: u64,
    pub mem_budget: u64,
}
/// Evaluates whether a chunk window flush is needed before appending `it` (`vs_stage_body`).
#[must_use]
pub const fn stage_window_should_flush(
    StageWindowShouldFlushArgs {
        n,
        same_gen,
        cur_bytes,
        cur_mem,
        item_bytes,
        item_mem,
        out_budget,
        mem_budget,
    }: StageWindowShouldFlushArgs,
) -> bool {
    n > 0
        && same_gen
        && (cur_bytes.saturating_add(item_bytes) > out_budget
            || cur_mem.saturating_add(item_mem) > mem_budget)
}

#[derive(Debug)]
pub struct VacRelstatsDirtyArgs {
    pub relpages: i32,
    pub reltuples: f32,
    pub relallvisible: i32,
    pub relallfrozen: i32,
    pub relfrozenxid: u32,
    pub nb: u32,
    pub live: f64,
    pub av: u32,
    pub af: u32,
    pub check_allfrozen: bool,
    pub fx: u32,
    pub oldest_mxid: u32,
    pub mxid_precedes: bool,
}
/// Decides whether `sift_r3_vac_run_try` needs to call `sift_vac_update_relstats`.
#[must_use]
pub fn vac_relstats_dirty(
    VacRelstatsDirtyArgs {
        relpages,
        reltuples,
        relallvisible,
        relallfrozen,
        relfrozenxid,
        nb,
        live,
        av,
        af,
        check_allfrozen,
        fx,
        oldest_mxid,
        mxid_precedes,
    }: VacRelstatsDirtyArgs,
) -> bool {
    relpages != nb as i32
        || reltuples != live as f32
        || relallvisible != av as i32
        || (check_allfrozen && relallfrozen != af as i32)
        || (fx >= FIRST_NORMAL_XID && xid_precedes(relfrozenxid, fx))
        || (oldest_mxid != 0 && mxid_precedes)
}

/// Evaluates whether a granule DV entry's `xmax` is removable under `old_x`.
#[must_use]
pub fn dv_xmax_removable(xmax: u32, old_x: u32, did_commit: impl FnOnce(u32) -> bool) -> bool {
    xmax < FIRST_NORMAL_XID || (xid_precedes(xmax, old_x) && did_commit(xmax))
}

/// Sorts `(part_idx, oldest_fx)` pairs by `(oldest_fx, part_idx)` (`sift_vac_by_held`).
pub fn sort_parts_by_held(entries: &mut [(i32, u64)]) {
    sift_host::sort::sort_unstable_by(&mut entries[..], &mut |a, b| {
        a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0))
    });
}

/// Selects dead row indices inside one granule (`sift_r3_vac_run_try`).
pub fn select_granule_dead_rows(
    nrows: u16,
    frz: bool,
    sgl: bool,
    sab: bool,
    dv_rows: &[u16],
    dv_xmaxs: &[u32],
    row_xmins: &[u32],
    old_x: u32,
    mut xid_did_commit: impl FnMut(u32) -> bool,
    mut xmin_aborted: impl FnMut(u32) -> bool,
) -> Vec<u16> {
    let mut out = Vec::new();
    if frz || (sgl && !sab) {
        for (&r, &xm) in dv_rows.iter().zip(dv_xmaxs.iter()) {
            if dv_xmax_removable(xm, old_x, &mut xid_did_commit) {
                out.push(r);
            }
        }
        return out;
    }
    let mut dv_pos = 0usize;
    for r in 0..nrows {
        while dv_pos < dv_rows.len() && dv_rows[dv_pos] < r {
            dv_pos += 1;
        }
        let dv_dead = dv_pos < dv_rows.len()
            && dv_rows[dv_pos] == r
            && dv_xmax_removable(dv_xmaxs[dv_pos], old_x, &mut xid_did_commit);
        let ins_aborted = sab || xmin_aborted(row_xmins[usize::from(r)]);
        if ins_aborted || dv_dead {
            out.push(r);
        }
    }
    out
}

/// Evaluates whether an L0 slab should be flushed during VACUUM phase 1.
#[must_use]
pub const fn vac_should_flush_l0(
    has_l0: bool,
    aggressive: bool,
    has_pd: bool,
    slab_old_lt_old_fx: bool,
    slab_old_lt_raw_o: bool,
    slab_rows: u64,
    flush_rows_thresh: u64,
) -> bool {
    if !has_l0 {
        return false;
    }
    if aggressive {
        return true;
    }
    if has_pd {
        slab_old_lt_old_fx
    } else {
        slab_old_lt_raw_o && slab_rows >= flush_rows_thresh
    }
}
