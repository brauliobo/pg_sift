//! Safe `#![forbid(unsafe_code)]` compaction fold & GC state machines
//! drained from `src/table/f2/col_delta/maint_pg.c` and `gc.h`.

use sift_host::SiftError;

use crate::col_delta::chain_ops::{all_gens_present_sorted, trail_should_shrink};

/// Per-part density accumulator matching `CFoldDensity` (`maint_pg.c` / `r3_tbl2_ffi::cd_fold`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FoldDensityItem {
    pub part_gen: u64,
    pub bytes: u64,
    pub patches: u64,
    pub remaps: u64,
}

/// Builds sorted `live` generations and initializes per-part density slots
/// (`sift_r3_cdfo_fold_gens_collect_try`).
pub fn init_fold_density(parts: &[(u64, u64, bool)]) -> (Vec<u64>, Vec<FoldDensityItem>) {
    let mut live: Vec<u64> = parts.iter().map(|&(pg, _, _)| pg).collect();
    live.sort_unstable();
    let mut rank = vec![FoldDensityItem::default(); live.len().max(1)];
    for &(pg, nbytes, is_remote) in parts {
        if let Ok(k) = live.binary_search(&pg) {
            rank[k].part_gen = pg;
            rank[k].bytes = if is_remote { 0 } else { nbytes.max(1) };
        }
    }
    (live, rank)
}

/// Records one folded delta record into `rank` indexed by sorted `live`.
#[inline]
pub fn record_fold_density(
    live: &[u64],
    rank: &mut [FoldDensityItem],
    part_gen: u64,
    is_remap_only: bool,
    rec_bytes: u64,
) {
    if let Ok(k) = live.binary_search(&part_gen) {
        let d = &mut rank[k];
        if d.bytes == 0 {
            return;
        }
        if is_remap_only {
            d.remaps += rec_bytes;
        } else {
            d.patches += rec_bytes;
        }
    }
}

/// Pure safe compaction fold session state (`Fold` in `maint_pg.c`).
#[derive(Clone, Debug, Default)]
pub struct FoldSession {
    pub gens: Vec<u64>,
    pub folded_leaf: Vec<bool>,
    pub has_folds: bool,
    pub delta_cut: u64,
    pub nrecords: u32,
    pub pre_live: Vec<u64>,
    pub stripped: u64,
    pub remap_gen: u64,
}

impl FoldSession {
    pub fn new(gens: &[u64], ncols: usize) -> Self {
        let mut sorted = gens.to_vec();
        sorted.sort_unstable();
        Self {
            gens: sorted,
            folded_leaf: vec![false; ncols.max(1)],
            has_folds: false,
            delta_cut: 0,
            nrecords: 0,
            pre_live: Vec::new(),
            stripped: 0,
            remap_gen: 0,
        }
    }

    #[inline]
    pub fn gen_index(&self, part_gen: u64) -> usize {
        self.gens.partition_point(|&g| g < part_gen)
    }

    #[inline]
    pub fn mark_leaf(&mut self, leaf: usize) {
        if let Some(slot) = self.folded_leaf.get_mut(leaf) {
            *slot = true;
        }
    }

    #[inline]
    pub fn note_fold_cut(&mut self, cut: u64) {
        self.has_folds = true;
        if cut > self.delta_cut {
            self.delta_cut = cut;
        }
    }

    pub fn finalize_open(
        &mut self,
        npages: usize,
        total_records: u32,
        head_gen: u64,
        last_page_nrec: u32,
    ) {
        self.nrecords = total_records;
        if self.delta_cut == 0 && npages > 0 {
            self.delta_cut = (head_gen << 16) | u64::from(last_page_nrec as u16);
        }
    }

    #[inline]
    pub fn can_reuse_prepared(&self, prefix_held: bool, live: &[u64]) -> bool {
        prefix_held && all_gens_present_sorted(&self.pre_live, live)
    }

    #[inline]
    pub fn note_stripped(&mut self, stripped: u64) {
        if stripped > self.stripped {
            self.stripped = stripped;
        }
    }
}

/// Decision for a `sift_col_delta_gc` pass (`maint_pg.c` + `gc.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GcAction {
    /// No records carried: drop the entire chain and release all data & dir blocks.
    DropChain,
    /// Records had XIDs stripped: rewrite full chain onto fresh anchor.
    ReplaceFull,
    /// Some records dropped: try segment shrink if >= 1/8 of pages saved.
    ShrinkSegment,
    /// Nothing to do.
    Noop,
}

#[inline]
pub const fn decide_gc_action(ncarry: u32, stripped: u64, ndropped: u32) -> GcAction {
    if ncarry == 0 {
        GcAction::DropChain
    } else if stripped != 0 {
        GcAction::ReplaceFull
    } else if ndropped > 0 {
        GcAction::ShrinkSegment
    } else {
        GcAction::Noop
    }
}

/// Host callbacks for [`run_gc_pass`].
pub trait GcPassHost {
    fn try_lock_compact(&mut self) -> Result<bool, SiftError>;
    fn lock_change(&mut self) -> Result<(), SiftError>;
    fn unlock_both(&mut self);
    fn open_trail(&mut self) -> Result<bool, SiftError>;
    fn close_trail(&mut self);
    fn build_plan(&mut self) -> Result<(u32, u64, u32), SiftError>;
    fn free_plan(&mut self);
    fn commit_drop_chain(&mut self) -> Result<(), SiftError>;
    fn replace_full(&mut self) -> Result<(), SiftError>;
    fn prepare_shrink_segment(&mut self) -> Result<Option<(i32, i32)>, SiftError>;
    fn replace_shrunk(&mut self) -> Result<(), SiftError>;
    fn xlog_pages_written(&self) -> u64;
}

/// Executes the full `sift_col_delta_gc` + `shrink_chain` state machine under `#![forbid(unsafe_code)]`.
pub fn run_gc_pass<H: GcPassHost>(host: &mut H) -> Result<(bool, u64), SiftError> {
    let bef = host.xlog_pages_written();
    if !host.try_lock_compact()? {
        return Ok((false, 0));
    }
    host.lock_change()?;
    let mut gone = false;
    let res: Result<(), SiftError> = (|| {
        if host.open_trail()? {
            let plan_res: Result<(), SiftError> = (|| {
                let (ncarry, stripped, ndropped) = host.build_plan()?;
                match decide_gc_action(ncarry, stripped, ndropped) {
                    GcAction::DropChain => {
                        gone = true;
                        host.commit_drop_chain()?;
                    }
                    GcAction::ReplaceFull => {
                        host.replace_full()?;
                    }
                    GcAction::ShrinkSegment => {
                        if let Some((src_npages, carry_pages)) = host.prepare_shrink_segment()?
                            && trail_should_shrink(src_npages, carry_pages)
                        {
                            host.replace_shrunk()?;
                        }
                    }
                    GcAction::Noop => {}
                }
                host.free_plan();
                Ok(())
            })();
            host.close_trail();
            plan_res?;
        }
        Ok(())
    })();
    host.unlock_both();
    res?;
    let written_pages = host.xlog_pages_written().saturating_sub(bef);
    Ok((
        gone,
        written_pages.saturating_mul(sift_abi::SIFT_RS_BLCKSZ as u64),
    ))
}
