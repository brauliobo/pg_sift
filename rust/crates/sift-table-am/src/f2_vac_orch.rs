#![forbid(unsafe_code)]

//! The order of the steps of a VACUUM of a Format 2 table: staging the parts of a partition,
//! settling a partition, the whole VACUUM, and which granule rows and `pg_class` numbers it changes.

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

/// What one VACUUM of a table starts with.
#[derive(Copy, Clone, Debug, Default)]
pub struct VacRunInit {
    pub nparts: i32,
    pub old_fx: u64,
    pub rewrite_budget: u64,
    pub use_window: bool,
}

/// Whether the parts of a partition can be settled without its lock.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StageStart {
    NothingToDo,
    NotPossible,
    Go,
}

/// What became of the rewrites of one partition.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StageEnd {
    Published,
    Refused,
    Deferred,
}

/// Host abstraction for `vs_stage_body`.
pub trait F2VacStageHost {
    type Err;

    fn stage_preflight(&mut self) -> Result<StageStart, Self::Err>;
    fn stage_classify_next(&mut self, metas: &mut Vec<VacStagePartMeta>) -> Result<bool, Self::Err>;
    /// Sets the parts of the current page aside: `keep[i]` is false for a part to rewrite.
    fn stage_classify_apply(&mut self, keep: &[bool]) -> Result<(), Self::Err>;
    /// Forgets the parts seen so far.
    fn stage_classify_drop(&mut self) -> Result<(), Self::Err>;
    /// The sorted runs of parts to rewrite.
    fn stage_classify_finish(&mut self) -> Result<u32, Self::Err>;
    /// Begins the batch and returns how many bytes and how much memory one rewrite may take.
    fn stage_batch_begin(&mut self) -> Result<(u64, u64), Self::Err>;
    /// Adds the parts that were set aside to the batch, sealed and with settled delete marks where possible.
    fn stage_keep_parts(&mut self) -> Result<(), Self::Err>;
    fn stage_ord_next(&mut self) -> Result<Option<VacStageItemMeta>, Self::Err>;
    fn stage_grp_write(&mut self) -> Result<(), Self::Err>;
    fn stage_flush_window(&mut self, bytes: u64, count: i32, rem: &mut u64, final_win: bool) -> Result<(), Self::Err>;
    fn stage_batch_publish(&mut self, left: &mut u64, rem: u64, plan: &mut bool) -> Result<(), Self::Err>;
    /// Frees the batch. Runs after an error, too.
    fn stage_batch_end(&mut self) -> Result<(), Self::Err>;
    fn stage_result(&mut self) -> Result<StageEnd, Self::Err>;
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
        StageStart::NothingToDo => return Ok(true),
        StageStart::NotPossible => return Ok(false),
        StageStart::Go => {}
    }
    let mut maint = false;
    let mut metas = Vec::new();
    let mut keep = Vec::new();
    while host.stage_classify_next(&mut metas)? {
        if metas.iter().any(|m| m.flags & SIFT_PART_FLAG_PACKED_SLOT != 0) {
            host.stage_classify_drop()?;
            return Ok(false);
        }
        keep.clear();
        keep.extend(metas.iter().map(|m| !m.needs_compact));
        maint |= metas
            .iter()
            .any(|m| !m.needs_compact && (m.level > 0 || m.flags & SIFT_PART_FLAG_UNFROZEN != 0 || m.has_dv));
        host.stage_classify_apply(&keep)?;
    }
    if host.stage_classify_finish()? == 0 {
        return Ok(!maint);
    }
    let (obdg, bdg) = host.stage_batch_begin()?;
    let mut rem = *left;
    let body_res: Result<(), H::Err> = (|| {
        host.stage_keep_parts()?;
        let mut by = 0u64;
        let mut mem = 0u64;
        let mut n = 0i32;
        while let Some(it) = host.stage_ord_next()? {
            if stage_window_should_flush(n, it.same_gen, (by, mem), (it.nbytes, it.part_mem), (obdg, bdg)) {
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
    end_res?;
    let end = host.stage_result()?;
    *deferred |= end == StageEnd::Deferred;
    Ok(end != StageEnd::Refused)
}

/// `(has_col_delta, [(part_gen, needs_compact)])` returned by `settle_read_parts`.
pub type SettlePartsList = (bool, Vec<(u64, bool)>);

/// What settling a partition needs from its host.
pub trait F2VacSettleHost {
    type Err;

    fn settle_delay(&mut self) -> Result<bool, Self::Err>;
    fn settle_try_stage(&mut self, left: &mut u64, plan: &mut bool, def: &mut bool) -> Result<bool, Self::Err>;
    fn settle_lock(&mut self) -> Result<(), Self::Err>;
    /// After an error the lock goes with the transaction.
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

/// Rewrites the old parts of a partition and freezes them. Returns whether some of it had to wait.
pub fn run_vac_settle<H: F2VacSettleHost>(host: &mut H, keep_dead: bool, left: &mut u64) -> Result<bool, H::Err> {
    let held = host.settle_delay()?;
    let mut plan = false;
    let mut def = false;
    let mut need_lock = held;
    if !need_lock {
        let staged = *left != 0 && !keep_dead && host.settle_try_stage(left, &mut plan, &mut def)?;
        need_lock = !staged || plan;
    }
    if need_lock {
        host.settle_lock()?;
        let mut need_fallback = !held;
        if !need_fallback {
            let staged = *left != 0 && !keep_dead && host.settle_try_stage(left, &mut plan, &mut def)?;
            need_fallback = !staged || plan;
        }
        if need_fallback {
            if plan {
                host.settle_cmp_planned(left)?;
            } else if let Some((has_cd, parts)) = host.settle_read_parts()? {
                let (compact, noncompact): (Vec<_>, Vec<_>) = parts.into_iter().partition(|&(_, need)| need);
                let gens =
                    |parts: Vec<(u64, bool)>| parts.into_iter().map(|(part_gen, _)| part_gen).collect::<Vec<_>>();
                host.settle_seal_and_compact(&gens(noncompact), &gens(compact), has_cd, left)?;
            }
        }
        host.settle_unlock()?;
    }
    host.settle_pace_pay()?;
    Ok(def)
}

/// What a whole VACUUM needs from its host.
pub trait F2VacFullHost {
    type Err;

    fn vac_step_spent(&self) -> bool;
    fn vac_collect_part(&mut self, part_idx: i32) -> Result<(), Self::Err>;
    /// Removes the index entries of the dead rows found so far.
    fn vac_flush_dead_rows(&mut self) -> Result<(), Self::Err>;
    fn vac_part_oldest(&mut self, part_idx: i32) -> Result<u64, Self::Err>;
    fn vac_settle_window(&mut self, part_idxs: &[i32]) -> Result<Option<Vec<bool>>, Self::Err>;
    fn vac_settle_one(&mut self, part_idx: i32, rl: &mut u64) -> Result<bool, Self::Err>;
    fn vac_progress_vacuumed(&mut self, done: i32, total: i32);
    fn vac_checkpoint(&mut self, pub_fx: u64) -> Result<(), Self::Err>;
    fn vac_say_deferred(&mut self) -> Result<(), Self::Err>;
    /// Whether every index entry of a dead row is gone.
    fn vac_post_settle(&mut self) -> Result<bool, Self::Err>;
    fn vac_truncate_report(&mut self, rdef: bool) -> Result<bool, Self::Err>;
}

/// Runs one VACUUM of a Format 2 table. Returns whether it left nothing for later.
pub fn run_vac_full<H: F2VacFullHost>(host: &mut H, init: VacRunInit) -> Result<bool, H::Err> {
    for i in 0..init.nparts {
        if host.vac_step_spent() {
            break;
        }
        host.vac_collect_part(i)?;
    }
    host.vac_flush_dead_rows()?;
    let mut ord: Vec<(i32, u64)> =
        (0..init.nparts).map(|i| Ok((i, host.vac_part_oldest(i)?))).collect::<Result<_, H::Err>>()?;
    sort_parts_by_held(&mut ord);
    let mut set = init.old_fx;
    let mut pub_fx = ord.first().map_or(init.old_fx, |x| x.1);
    let mut rl = init.rewrite_budget;
    let mut rdef = false;
    let mut win_defs: Option<Vec<bool>> = None;
    for (k, &(part_idx, _)) in ord.iter().enumerate() {
        if host.vac_step_spent() {
            break;
        }
        let rest = ord.get(k + 1).map_or(init.old_fx, |x| x.1);
        if init.use_window && k % SIFT_MAINT_WINDOW == 0 {
            let end = (k + SIFT_MAINT_WINDOW).min(ord.len());
            let idxs: Vec<i32> = ord[k..end].iter().map(|x| x.0).collect();
            win_defs = host.vac_settle_window(&idxs)?;
        }
        rdef |= match &win_defs {
            Some(defs) => defs.get(k % SIFT_MAINT_WINDOW).copied().unwrap_or(false),
            None => host.vac_settle_one(part_idx, &mut rl)?,
        };
        host.vac_progress_vacuumed((k + 1) as i32, init.nparts);
        set = set.min(host.vac_part_oldest(part_idx)?);
        let cand_pub = set.min(rest);
        if (k + 1) % 64 == 0 && pub_fx < cand_pub {
            pub_fx = cand_pub;
            host.vac_checkpoint(pub_fx)?;
        }
    }
    if rl == 0 {
        host.vac_say_deferred()?;
    }
    rdef |= rl == 0 || host.vac_step_spent();
    rdef |= !host.vac_post_settle()?;
    host.vac_truncate_report(rdef)
}

/// Evaluates whether a chunk window flush is needed before appending `it` (`vs_stage_body`).
#[must_use]
pub const fn stage_window_should_flush(
    n: i32,
    same_gen: bool,
    cur: (u64, u64),
    item: (u64, u64),
    budget: (u64, u64),
) -> bool {
    n > 0 && same_gen && (cur.0.saturating_add(item.0) > budget.0 || cur.1.saturating_add(item.1) > budget.1)
}

#[derive(Copy, Clone, Debug)]
pub struct VacRelstatsCurrent {
    pub relpages: i32,
    pub reltuples: f32,
    pub relallvisible: i32,
    pub relallfrozen: i32,
    pub relfrozenxid: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct VacRelstatsNew {
    pub nb: u32,
    pub live: f64,
    pub av: u32,
    pub af: u32,
    pub check_allfrozen: bool,
    pub fx: u32,
    pub oldest_mxid: u32,
    pub mxid_precedes: bool,
}
/// Tells whether `pg_class` differs from the numbers this VACUUM found.
#[must_use]
pub fn vac_relstats_dirty(cur: VacRelstatsCurrent, next: VacRelstatsNew) -> bool {
    cur.relpages != next.nb as i32
        || cur.reltuples != next.live as f32
        || cur.relallvisible != next.av as i32
        || (next.check_allfrozen && cur.relallfrozen != next.af as i32)
        || (next.fx >= FIRST_NORMAL_XID && xid_precedes(cur.relfrozenxid, next.fx))
        || (next.oldest_mxid != 0 && next.mxid_precedes)
}

/// Evaluates whether a granule DV entry's `xmax` is removable under `old_x`.
#[must_use]
pub fn dv_xmax_removable(xmax: u32, old_x: u32, did_commit: impl FnOnce(u32) -> bool) -> bool {
    xmax < FIRST_NORMAL_XID || (xid_precedes(xmax, old_x) && did_commit(xmax))
}

/// Sorts `(part_idx, oldest_fx)` pairs by `(oldest_fx, part_idx)` (`sift_vac_by_held`).
pub fn sort_parts_by_held(entries: &mut [(i32, u64)]) {
    sift_host::sort::sort_unstable_by(&mut entries[..], &mut |a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
}

/// What the transactions that inserted the rows of a granule tell about them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GranuleInserts {
    /// Every row was inserted by a transaction that did not abort.
    Kept,
    Aborted,
    PerRow,
}

/// Calls `found` for each dead row of one granule, in order.
///
/// `marked` are the rows with a delete mark, in order. `mark_final` tells whether everyone sees the delete of
/// the mark at that position, `aborted` whether the insert of a row was aborted.
pub fn select_granule_dead_rows(
    rows: u16,
    inserts: GranuleInserts,
    marked: &[u16],
    mut mark_final: impl FnMut(usize) -> bool,
    mut aborted: impl FnMut(u16) -> bool,
    mut found: impl FnMut(u16),
) {
    if inserts == GranuleInserts::Kept {
        (0..marked.len()).filter(|&mark| mark_final(mark)).for_each(|mark| found(marked[mark]));
        return;
    }
    let mut mark = 0;
    for row in 0..rows {
        while marked.get(mark).is_some_and(|&m| m < row) {
            mark += 1;
        }
        if inserts == GranuleInserts::Aborted || aborted(row) || (marked.get(mark) == Some(&row) && mark_final(mark)) {
            found(row);
        }
    }
}

/// Evaluates whether an L0 slab should be flushed during VACUUM phase 1.
#[must_use]
pub const fn vac_should_flush_l0(
    has_l0: bool,
    must_freeze: bool,
    has_pd: bool,
    slab_old_lt_old_fx: bool,
    slab_old_lt_raw_o: bool,
    slab_rows: u64,
    flush_rows_thresh: u64,
) -> bool {
    if !has_l0 {
        return false;
    }
    if must_freeze {
        return true;
    }
    if has_pd { slab_old_lt_old_fx } else { slab_old_lt_raw_o && slab_rows >= flush_rows_thresh }
}
