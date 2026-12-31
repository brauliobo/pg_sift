//! Moving the holders at the end of a file into the free space below them
//! (`src/col/f2/tail.c`): cycles of directory windows, each a run of moves
//! picked by [`crate::tail_plan`].

use std::collections::BTreeSet;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

use crate::tail_plan::{self, Part, Pick, Span};

const MOVE_HOLDERS: i32 = 32;
const MOVE_BLOCKS: u64 = (64 << 20) / BLCKSZ as u64;
const SHRINK_MIN_BLOCKS: u32 = 4;
const PIN_MIN_BLOCKS: u64 = 32;
const STEP_IDLE_WINDOWS: i32 = 2;
const MAX_STALL_SWEEPS: u16 = 128;
/// A cut no piece of a stream reaches: only the header and extent list move.
pub(crate) const HEADER_ONLY: u32 = INVALID_BLOCK_NUMBER - 1;

const KIND_PART: u32 = 0;
const KIND_SCOPE: u32 = 1;
const KIND_SCOPE_CHUNK: u32 = 2;

/// `SiftTailCursor`: where the next window starts and how the cycle goes.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct Cursor {
    pub key: [u8; SIFT_BOUND_BYTES],
    pub cycle_hw: u32,
    pub stalls: u16,
    pub progress: bool,
}

impl Default for Cursor {
    fn default() -> Self {
        Self { key: [0; SIFT_BOUND_BYTES], cycle_hw: 0, stalls: 0, progress: false }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Item {
    pub generation: u64,
    pub level: u16,
    pub packed: bool,
}

/// The holders one window found (`Tail`).
#[derive(Clone, Debug, Default)]
pub struct Holders<'t> {
    pub high_water: u32,
    pub span: Vec<Span>,
    pub part: Vec<Part<'t>>,
    pub item: Vec<Item>,
    pub slab_pins: bool,
    pub complete: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PiecesMove {
    Moved,
    NoRoom,
    Skipped,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Rewrite {
    pub moved: bool,
    pub rewritten: bool,
}

/// What a pass is allowed to move: generations from `skip_gen_from` on are the
/// current pass's own, and a pass that names one also leaves the L0 parts.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Policy {
    pub skip_scope: bool,
    pub keep_dead: bool,
    pub skip_gen_from: u64,
}

/// The server's side of a relocation pass.
pub trait Host<'t> {
    type Error;

    fn step_active(&mut self) -> Result<bool, Self::Error>;
    fn step_spent(&mut self) -> Result<bool, Self::Error>;
    fn check_interrupts(&mut self) -> Result<(), Self::Error>;
    /// The delay and pacing owed after a move.
    fn pace(&mut self) -> Result<(), Self::Error>;
    fn standby_blocks_tail(&mut self) -> Result<bool, Self::Error>;
    /// Wait for transient standby WAL lag to clear; returns `true` if cleared.
    fn wait_standby_lag(&mut self) -> Result<bool, Self::Error> {
        Ok(!self.standby_blocks_tail()?)
    }
    fn standby_streams(&mut self) -> Result<bool, Self::Error>;
    fn xid_unassignable(&mut self) -> Result<bool, Self::Error>;
    fn paced_keeps_dead(&mut self) -> Result<bool, Self::Error>;

    fn high_water(&mut self) -> Result<u32, Self::Error>;
    /// The generation below which a pass may move what it finds.
    fn gen_floor(&mut self) -> Result<u64, Self::Error>;
    fn nblocks(&mut self) -> Result<u32, Self::Error>;
    fn reusable_blocks(&mut self) -> Result<u64, Self::Error>;
    fn slab_rehome_start(&mut self, high_water: u32) -> Result<u32, Self::Error>;
    fn meta_used_from(&mut self, block: u32) -> Result<u32, Self::Error>;
    fn tail_shrink(&mut self, relocated: bool) -> Result<(), Self::Error>;
    fn reclaim(&mut self) -> Result<(), Self::Error>;
    /// Whether the slabs are rehomed, and whether the tail lock was skipped.
    fn rehome(&mut self) -> Result<(bool, bool), Self::Error>;

    fn open_pass(&mut self) -> Result<(), Self::Error>;
    fn reset_pass(&mut self) -> Result<(), Self::Error>;
    fn close_pass(&mut self, release: bool) -> Result<(), Self::Error>;
    fn open_run(&mut self) -> Result<(), Self::Error>;
    /// Always follows [`Host::open_run`].
    fn close_run(&mut self) -> Result<(), Self::Error>;
    fn collect(&mut self, key: &mut [u8; SIFT_BOUND_BYTES]) -> Result<Holders<'t>, Self::Error>;
    fn reset_move(&mut self) -> Result<(), Self::Error>;
    fn move_pieces(&mut self, at: usize, cut: u32, whole: Option<&Pick>) -> Result<PiecesMove, Self::Error>;
    fn move_below(&mut self, at: usize, pick: &Pick, keep_dead: bool) -> Result<Rewrite, Self::Error>;
    fn refresh_scopes(&mut self) -> Result<(), Self::Error>;
}

fn is_scope(kind: u32) -> bool {
    kind == KIND_SCOPE || kind == KIND_SCOPE_CHUNK
}

fn stream_hi(part: &Part<'_>) -> u32 {
    part.stream.iter().map(|e| e.start.wrapping_add(e.nblocks)).max().unwrap_or(0)
}

fn moved_out(part: &mut Part<'_>) {
    part.stream = &[];
    part.dv_hi = 0;
}

/// Packed slots move with their pack, so they do not hold the mark of a
/// partial survey.
fn skip_packed(t: &mut Holders<'_>, high_water: u32) -> u32 {
    let (mut next_hi, mut skipped_top) = (0, false);
    for (span, item) in t.span.iter_mut().zip(&t.item) {
        if item.packed {
            skipped_top |= span.hi == high_water;
            span.hi = 0;
        } else {
            next_hi = next_hi.max(span.hi);
        }
    }
    if skipped_top { next_hi } else { high_water }
}

struct Pass<'a, H> {
    host: &'a mut H,
    skip_scope: bool,
    keep_dead: bool,
    /// `keep_dead`, or a paced worker's window on an indexed heap.
    window_keeps_dead: bool,
    gen_floor: u64,
    moved_gens: Option<BTreeSet<u64>>,
}

impl<'t, H: Host<'t>> Pass<'_, H> {
    fn skips(&self, t: &Holders<'_>, at: usize) -> bool {
        let item = t.item[at];
        if self.gen_floor != 0 && item.generation >= self.gen_floor {
            return true;
        }
        self.moved_gens.as_ref().is_some_and(|gens| {
            (t.span[at].kind == KIND_PART && item.level == 0)
                || (item.generation != 0 && gens.contains(&item.generation))
        })
    }

    fn keeps_scope(&self, t: &Holders<'_>, at: usize, free: u64) -> bool {
        self.skip_scope && is_scope(t.span[at].kind) && free * 2 < u64::from(t.high_water)
    }

    fn note_moved(&mut self, t: &mut Holders<'_>, at: usize) {
        let generation = t.item[at].generation;
        if let Some(gens) = self.moved_gens.as_mut()
            && generation != 0
        {
            gens.insert(generation);
        }
        moved_out(&mut t.part[at]);
    }

    fn top_above(&self, t: &Holders<'_>, cut: u32) -> Option<usize> {
        let (mut top, mut hi) = (None, cut);
        for (at, part) in t.part.iter().enumerate() {
            let end = stream_hi(part).max(part.dv_hi);
            if !self.skips(t, at) && end > hi && part.move_blocks(cut) > 0 {
                (top, hi) = (Some(at), end);
            }
        }
        top
    }

    /// Moves the pieces above one cut; the moves made and how the last ended.
    fn move_cut(&mut self, t: &mut Holders<'t>, cut: u32, free: u64) -> Result<(i32, PiecesMove), H::Error> {
        let mut result = PiecesMove::Skipped;
        for moved in 0..MOVE_HOLDERS {
            let Some(top) = self.top_above(t, cut) else {
                return Ok((moved, result));
            };
            if self.keeps_scope(t, top, free) {
                return Ok((moved, result));
            }
            result = self.host.move_pieces(top, cut, None)?;
            self.host.reset_move()?;
            if result != PiecesMove::Moved {
                return Ok((moved, result));
            }
            self.note_moved(t, top);
            self.host.pace()?;
        }
        Ok((MOVE_HOLDERS, result))
    }

    fn relocate_pieces(&mut self, t: &mut Holders<'t>, free: u64) -> Result<bool, H::Error> {
        let hw = t.high_water;
        if !tail_plan::worth_shrinking(hw, free) {
            return Ok(false);
        }
        let room = u32::try_from(free.min(u64::from(hw))).unwrap_or(hw);
        let mut from = hw - room;
        let min_gap = u32::try_from(free.min(u64::from(SHRINK_MIN_BLOCKS))).unwrap_or(0);
        while let Some((cut, true)) =
            tail_plan::pick_cut(&t.span, &t.part, hw, t.slab_pins, free.min(MOVE_BLOCKS), min_gap, from)
        {
            let (moved, result) = self.move_cut(t, cut, free)?;
            if moved > 0 || result != PiecesMove::NoRoom {
                return Ok(moved > 0);
            }
            from = cut + (hw - cut).div_ceil(2);
        }
        Ok(false)
    }

    fn move_holder(&mut self, t: &Holders<'t>, pick: &Pick) -> Result<Rewrite, H::Error> {
        let top = pick.top as usize;
        let part = &t.part[top];
        let pieces = !part.stream.is_empty() || part.dv_blocks > 0;
        if pieces || t.span[top].kind == KIND_SCOPE_CHUNK {
            let cut = if pieces { 0 } else { HEADER_ONLY };
            let moved = self.host.move_pieces(top, cut, Some(pick))? == PiecesMove::Moved;
            return Ok(Rewrite { moved, rewritten: false });
        }
        self.host.move_below(top, pick, self.window_keeps_dead)
    }

    fn standby_blocked(&mut self) -> Result<bool, H::Error> {
        if !self.host.standby_blocks_tail()? {
            return Ok(false);
        }
        if !self.host.step_active()? && self.host.wait_standby_lag()? {
            return Ok(false);
        }
        Ok(true)
    }

    /// The moves of one window; whether anything moved and whether standby lag
    /// deferred the rest.
    fn moves(&mut self, t: &mut Holders<'t>) -> Result<(bool, bool, bool), H::Error> {
        let background = self.host.step_active()?;
        let (mut left, mut budget) = (None, MOVE_BLOCKS);
        let (mut pieces, mut changed, mut rewritten) = (false, false, false);
        let mut standby_deferred = false;
        while !self.host.step_spent()? {
            if self.standby_blocked()? {
                standby_deferred = true;
                break;
            }
            let free = self.host.reusable_blocks()?;
            if left.is_none() {
                pieces = self.relocate_pieces(t, free)?;
                if pieces {
                    break;
                }
                if !t.complete {
                    t.high_water = skip_packed(t, t.high_water);
                }
            }
            let (pick, found) = tail_plan::pick(&t.span, t.high_water, free, SHRINK_MIN_BLOCKS);
            if !found {
                break;
            }
            let todo = *left.get_or_insert(pick.run.min(MOVE_HOLDERS));
            let top = pick.top as usize;
            let over_budget = t.span[top].blocks > budget && (background || changed || t.span[top].blocks > free);
            if self.skips(t, top) || self.keeps_scope(t, top, free) || over_budget {
                break;
            }
            let step = self.move_holder(t, &pick)?;
            rewritten |= step.rewritten;
            if !step.moved {
                break;
            }
            self.note_moved(t, top);
            changed = true;
            budget = budget.saturating_sub(t.span[top].blocks);
            t.span[top].hi = 0;
            self.host.reset_move()?;
            left = Some(todo - 1);
            if todo == 1 {
                break;
            }
            t.high_water = t.span.iter().map(|s| s.hi).max().unwrap_or(t.high_water);
            self.host.pace()?;
        }
        if rewritten {
            self.host.refresh_scopes()?;
        }
        Ok((pieces, changed, standby_deferred))
    }

    fn run(&mut self, key: &mut [u8; SIFT_BOUND_BYTES]) -> Result<(bool, bool), H::Error> {
        self.host.open_run()?;
        let moved = self.host.collect(key).and_then(|mut t| self.moves(&mut t));
        self.host.close_run()?;
        let (pieces, changed, standby_deferred) = moved?;
        if changed || pieces {
            self.host.tail_shrink(true)?;
        }
        Ok((changed || pieces, standby_deferred))
    }

    /// One window from `key`: whether it made progress, and whether the rehome
    /// or standby lag it left to later stops the cycle.
    fn window(
        &mut self,
        key: &mut [u8; SIFT_BOUND_BYTES],
        lock_skipped: &mut bool,
        prev_moved: &mut bool,
    ) -> Result<(bool, bool), H::Error> {
        let paced = self.host.paced_keeps_dead()?;
        self.window_keeps_dead = self.keep_dead || paced;
        if self.host.xid_unassignable()? {
            key.fill(0);
            return Ok((false, false));
        }
        if self.standby_blocked()? {
            key.fill(0);
            return Ok((false, true));
        }
        let at_start = key[0] == 0;
        let hw_before = self.host.high_water()?;
        if at_start {
            self.host.tail_shrink(false)?;
        }
        let hw = self.host.high_water()?;
        let reusable = self.host.reusable_blocks()?;
        let top = self.host.slab_rehome_start(hw)?;
        if reusable == 0 && self.host.nblocks()? <= hw && top == INVALID_BLOCK_NUMBER {
            key.fill(0);
            return Ok((false, false));
        }
        let pinned = if top == INVALID_BLOCK_NUMBER { 0 } else { self.host.meta_used_from(top)? };
        self.host.open_pass()?;
        let ran_rehome = top != INVALID_BLOCK_NUMBER && (at_start || reusable == 0);
        let (done, skipped) = if ran_rehome { self.host.rehome()? } else { (true, false) };
        *lock_skipped |= skipped;
        let goes_on = done || (skipped && self.host.standby_streams()? && self.host.reusable_blocks()? > 0);
        if !goes_on {
            self.host.close_pass(false)?;
            key.fill(0);
            return Ok((false, true));
        }
        self.host.reset_pass()?;
        if at_start || ran_rehome || *prev_moved || reusable == 0 {
            self.host.reclaim()?;
        }
        let (did_move, standby_deferred) = if self.host.reusable_blocks()? != 0 {
            self.run(key)?
        } else {
            key.fill(0);
            (false, false)
        };
        *prev_moved = did_move;
        self.host.close_pass(true)?;
        let progress = self.host.high_water()? < hw_before
            || self.host.reusable_blocks()? > reusable
            || (pinned > 0 && self.host.meta_used_from(top)? < pinned);
        Ok((progress, standby_deferred || (!done && !progress)))
    }

    /// Windows from the cursor until a budget, an idle step or a stalled cycle
    /// ends them; whether cycles are left.
    fn cycles(&mut self, c: &mut Cursor, lock_skipped: &mut bool) -> Result<bool, H::Error> {
        let step = self.host.step_active()?;
        let mut idle = 0;
        let mut prev_moved = false;
        while !self.host.step_spent()? && (!step || idle < STEP_IDLE_WINDOWS) {
            self.host.check_interrupts()?;
            if c.key[0] == 0 {
                c.cycle_hw = self.host.high_water()?;
            }
            let (moved, deferred) = self.window(&mut c.key, lock_skipped, &mut prev_moved)?;
            if deferred {
                *c = Cursor::default();
                return Ok(true);
            }
            c.progress |= moved;
            idle = if moved { 0 } else { idle + 1 };
            if c.key[0] != 0 {
                continue;
            }
            c.stalls = if self.host.high_water()? < c.cycle_hw { 0 } else { c.stalls + 1 };
            if !c.progress || c.stalls >= MAX_STALL_SWEEPS {
                *c = Cursor::default();
                return Ok(false);
            }
            c.progress = false;
        }
        Ok(true)
    }
}

fn cycle_pass<'t, H: Host<'t>>(
    host: &mut H,
    policy: Policy,
    cursor: &mut Cursor,
    lock_skipped: &mut bool,
) -> Result<bool, H::Error> {
    let gen_floor = match policy.skip_gen_from {
        0 => host.gen_floor()?,
        from => from,
    };
    let mut pass = Pass {
        host,
        skip_scope: policy.skip_scope,
        keep_dead: policy.keep_dead,
        window_keeps_dead: policy.keep_dead,
        gen_floor,
        moved_gens: (policy.skip_gen_from != 0).then(BTreeSet::new),
    };
    pass.cycles(cursor, lock_skipped)
}

/// `sift_f2_tail_relocate_ex`: a maintenance step resumes `shared`, a
/// foreground pass runs its cycles to the end; whether cycles are left.
pub fn relocate<'t, H: Host<'t>>(
    host: &mut H,
    policy: Policy,
    shared: &mut Cursor,
    lock_skipped: &mut bool,
) -> Result<bool, H::Error> {
    if host.step_active()? {
        return cycle_pass(host, policy, shared, lock_skipped);
    }
    let more = cycle_pass(host, policy, &mut Cursor::default(), lock_skipped)?;
    if more || policy.skip_gen_from == 0 {
        return Ok(more);
    }
    // Free space of 1.5x the live blocks is worth packing in the same pass.
    let hw = u64::from(host.high_water()?);
    let reusable = host.reusable_blocks()?;
    if reusable < PIN_MIN_BLOCKS || reusable * 5 < hw * 3 {
        return Ok(more);
    }
    let every = Policy { skip_gen_from: 0, ..policy };
    cycle_pass(host, every, &mut Cursor::default(), lock_skipped)
}
