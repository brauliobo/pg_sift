#![forbid(unsafe_code)]

use sift_f2_wire::tail_pass::relocate::{self, Cursor, Holders, Host, Item, PiecesMove, Policy, Rewrite};
use sift_f2_wire::tail_plan::{Extent, Part, Pick, Span};

/// One part of 100 blocks ending a 1000-block file that has 600 free blocks.
struct Fake {
    hw: u32,
    free: u64,
    stream: Vec<Extent>,
    generation: u64,
    log: Vec<String>,
    open: i32,
}

impl Fake {
    fn new(stream: &'static [Extent], generation: u64) -> Self {
        Self { hw: 1000, free: 600, stream: stream.to_vec(), generation, log: Vec::new(), open: 0 }
    }
}

const ONE: &[Extent] = &[Extent { start: 900, nblocks: 100 }];

impl<'t> Host<'t> for Fake {
    type Error = ();

    fn step_active(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn step_spent(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn check_interrupts(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn pace(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn standby_blocks_tail(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn standby_streams(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn xid_unassignable(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn paced_keeps_dead(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn high_water(&mut self) -> Result<u32, ()> {
        Ok(self.hw)
    }
    fn gen_floor(&mut self) -> Result<u64, ()> {
        Ok(50)
    }
    fn nblocks(&mut self) -> Result<u32, ()> {
        Ok(self.hw)
    }
    fn reusable_blocks(&mut self) -> Result<u64, ()> {
        Ok(self.free)
    }
    fn slab_rehome_start(&mut self, _: u32) -> Result<u32, ()> {
        Ok(u32::MAX)
    }
    fn meta_used_from(&mut self, _: u32) -> Result<u32, ()> {
        Ok(0)
    }
    fn tail_shrink(&mut self, relocated: bool) -> Result<(), ()> {
        self.log.push(format!("shrink {relocated}"));
        Ok(())
    }
    fn reclaim(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn rehome(&mut self) -> Result<(bool, bool), ()> {
        Ok((true, false))
    }
    fn open_pass(&mut self) -> Result<(), ()> {
        self.open += 1;
        Ok(())
    }
    fn reset_pass(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn close_pass(&mut self, _: bool) -> Result<(), ()> {
        self.open -= 1;
        Ok(())
    }
    fn open_run(&mut self) -> Result<(), ()> {
        self.open += 1;
        Ok(())
    }
    fn close_run(&mut self) -> Result<(), ()> {
        self.open -= 1;
        Ok(())
    }
    fn collect(&mut self, key: &mut [u8; 40]) -> Result<Holders<'t>, ()> {
        key.fill(0);
        let holds = self.hw == 1000;
        let stream: &'static [Extent] = self.stream.clone().leak();
        Ok(Holders {
            high_water: self.hw,
            span: vec![Span { kind: 0, lo: 900, hi: if holds { 1000 } else { 0 }, blocks: 100 }],
            part: vec![Part { stream: if holds { stream } else { &[] }, ..Part::default() }],
            item: vec![Item { generation: self.generation, level: 1, packed: false }],
            slab_pins: false,
            complete: true,
        })
    }
    fn reset_move(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn move_pieces(&mut self, at: usize, cut: u32, _: Option<&Pick>) -> Result<PiecesMove, ()> {
        self.log.push(format!("pieces {at} below {cut}"));
        self.hw = cut;
        self.free = 0;
        Ok(PiecesMove::Moved)
    }
    fn move_below(&mut self, at: usize, _: &Pick, _: bool) -> Result<Rewrite, ()> {
        self.log.push(format!("rewrite {at}"));
        self.hw = 500;
        self.free = 0;
        Ok(Rewrite { moved: true, rewritten: true })
    }
    fn refresh_scopes(&mut self) -> Result<(), ()> {
        self.log.push("scopes".into());
        Ok(())
    }
}

fn relocate_once(mut host: Fake, policy: Policy) -> Vec<String> {
    let mut lock_skipped = false;
    relocate::relocate(&mut host, policy, &mut Cursor::default(), &mut lock_skipped).expect("the fake never fails");
    assert_eq!(host.open, 0, "every pass and run is closed");
    host.log
}

fn moves(log: &[String]) -> Vec<&str> {
    log.iter().filter(|l| !l.starts_with("shrink")).map(String::as_str).collect()
}

#[test]
fn a_part_with_a_stream_moves_in_pieces() {
    let log = relocate_once(Fake::new(ONE, 1), Policy::default());
    assert_eq!(moves(&log).len(), 1);
    assert!(moves(&log)[0].starts_with("pieces 0 below "));
}

#[test]
fn a_holder_without_a_stream_is_rewritten_and_its_scopes_refreshed() {
    let log = relocate_once(Fake::new(&[], 1), Policy::default());
    assert_eq!(moves(&log), ["rewrite 0", "scopes"]);
}

#[test]
fn parts_of_the_running_pass_stay_where_they_are() {
    let log = relocate_once(Fake::new(ONE, 60), Policy::default());
    assert!(moves(&log).is_empty(), "{log:?}");
}

/// Synthetic large-file host with many parts spread across `[0, hw)` at ~56%
/// live density, where the trailing 5% of `high_water` holds far more live
/// blocks than `MOVE_BLOCKS` (64 MiB = 8,192 blocks).
struct LargeFile {
    hw: u32,
    live_blocks: u64,
    parts: Vec<Vec<Extent>>,
    as_stream: bool,
    step_active: bool,
    standby_blocked: bool,
    block_after_move: Option<u64>,
    wait_clears_lag: bool,
    waits: u32,
    moves: u64,
    rewrites: u64,
    open: i32,
}

impl LargeFile {
    fn new(hw: u32, reusable: u64, nparts: usize) -> Self {
        let target_live = u64::from(hw) - reusable;
        let stride = hw / nparts as u32;
        let mut parts = Vec::with_capacity(nparts);
        let mut placed = 0u64;
        for i in 0..nparts {
            let base = (i as u32) * stride;
            let end = if i + 1 == nparts { hw } else { base + stride };
            let span_len = end - base;
            let rem_parts = (nparts - i) as u64;
            let want = ((target_live - placed) / rem_parts).min(u64::from(span_len)) as u32;
            // Place live extent at the top of each part's slice so the last
            // part touches `hw` and trailing density matches overall density.
            let start = end - want;
            parts.push(vec![Extent { start, nblocks: want }]);
            placed += u64::from(want);
        }
        Self {
            hw,
            live_blocks: placed,
            parts,
            as_stream: true,
            step_active: false,
            standby_blocked: false,
            block_after_move: None,
            wait_clears_lag: false,
            waits: 0,
            moves: 0,
            rewrites: 0,
            open: 0,
        }
    }

    fn single_oversized_holder(hw: u32, blocks: u32, step_active: bool) -> Self {
        Self {
            hw,
            live_blocks: u64::from(blocks),
            parts: vec![vec![Extent { start: hw - blocks, nblocks: blocks }]],
            as_stream: false,
            step_active,
            standby_blocked: false,
            block_after_move: None,
            wait_clears_lag: false,
            waits: 0,
            moves: 0,
            rewrites: 0,
            open: 0,
        }
    }

    fn reusable(&self) -> u64 {
        u64::from(self.hw).saturating_sub(self.live_blocks)
    }
}

impl<'t> Host<'t> for LargeFile {
    type Error = ();

    fn step_active(&mut self) -> Result<bool, ()> {
        Ok(self.step_active)
    }
    fn step_spent(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn check_interrupts(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn pace(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn standby_blocks_tail(&mut self) -> Result<bool, ()> {
        Ok(self.standby_blocked)
    }
    fn wait_standby_lag(&mut self) -> Result<bool, ()> {
        self.waits += 1;
        if self.wait_clears_lag {
            self.standby_blocked = false;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn standby_streams(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn xid_unassignable(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn paced_keeps_dead(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn high_water(&mut self) -> Result<u32, ()> {
        Ok(self.hw)
    }
    fn gen_floor(&mut self) -> Result<u64, ()> {
        Ok(0)
    }
    fn nblocks(&mut self) -> Result<u32, ()> {
        Ok(self.hw)
    }
    fn reusable_blocks(&mut self) -> Result<u64, ()> {
        Ok(self.reusable())
    }
    fn slab_rehome_start(&mut self, _: u32) -> Result<u32, ()> {
        Ok(u32::MAX)
    }
    fn meta_used_from(&mut self, _: u32) -> Result<u32, ()> {
        Ok(0)
    }
    fn tail_shrink(&mut self, _: bool) -> Result<(), ()> {
        self.hw = self.parts.iter().flat_map(|exts| exts.iter()).map(|e| e.start + e.nblocks).max().unwrap_or(0);
        Ok(())
    }
    fn reclaim(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn rehome(&mut self) -> Result<(bool, bool), ()> {
        Ok((true, false))
    }
    fn open_pass(&mut self) -> Result<(), ()> {
        self.open += 1;
        Ok(())
    }
    fn reset_pass(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn close_pass(&mut self, _: bool) -> Result<(), ()> {
        self.open -= 1;
        Ok(())
    }
    fn open_run(&mut self) -> Result<(), ()> {
        self.open += 1;
        Ok(())
    }
    fn close_run(&mut self) -> Result<(), ()> {
        self.open -= 1;
        Ok(())
    }
    fn collect(&mut self, key: &mut [u8; 40]) -> Result<Holders<'t>, ()> {
        key.fill(0);
        let mut span = Vec::with_capacity(self.parts.len());
        let mut part = Vec::with_capacity(self.parts.len());
        let mut item = Vec::with_capacity(self.parts.len());
        for (i, exts) in self.parts.iter().enumerate() {
            let lo = exts.iter().map(|e| e.start).min().unwrap_or(0);
            let hi = exts.iter().map(|e| e.start + e.nblocks).max().unwrap_or(0);
            let blocks: u64 = exts.iter().map(|e| u64::from(e.nblocks)).sum();
            let leaked: &'static [Extent] = if self.as_stream { exts.clone().leak() } else { &[] };
            span.push(Span { kind: 0, lo, hi, blocks });
            part.push(Part { stream: leaked, ..Part::default() });
            item.push(Item { generation: (i + 1) as u64, level: 1, packed: false });
        }
        Ok(Holders { high_water: self.hw, span, part, item, slab_pins: false, complete: true })
    }
    fn reset_move(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn move_pieces(&mut self, at: usize, cut: u32, _: Option<&Pick>) -> Result<PiecesMove, ()> {
        let mut moved_blocks = 0u32;
        let mut next = Vec::new();
        for e in &self.parts[at] {
            let end = e.start + e.nblocks;
            if end <= cut {
                next.push(*e);
            } else if e.start < cut {
                let keep = cut - e.start;
                next.push(Extent { start: e.start, nblocks: keep });
                moved_blocks += end - cut;
            } else {
                moved_blocks += e.nblocks;
            }
        }
        if moved_blocks == 0 {
            return Ok(PiecesMove::Skipped);
        }
        // Relocate moved blocks into free space below `cut`.
        next.push(Extent { start: 0, nblocks: moved_blocks });
        self.parts[at] = next;
        self.moves += 1;
        if self.block_after_move == Some(self.moves + self.rewrites) {
            self.standby_blocked = true;
        }
        Ok(PiecesMove::Moved)
    }
    fn move_below(&mut self, at: usize, _: &Pick, _: bool) -> Result<Rewrite, ()> {
        let blocks: u32 = self.parts[at].iter().map(|e| e.nblocks).sum();
        self.parts[at] = vec![Extent { start: 0, nblocks: blocks }];
        self.rewrites += 1;
        if self.block_after_move == Some(self.moves + self.rewrites) {
            self.standby_blocked = true;
        }
        Ok(Rewrite { moved: true, rewritten: true })
    }
    fn refresh_scopes(&mut self) -> Result<(), ()> {
        Ok(())
    }
}

#[test]
fn large_file_shrinks_incrementally_past_move_blocks_vs_pieces_pct() {
    let hw_start = 3_323_030;
    let reusable_start = 1_455_844;
    let mut host = LargeFile::new(hw_start, reusable_start, 200);
    let mut lock_skipped = false;
    relocate::relocate(&mut host, Policy::default(), &mut Cursor::default(), &mut lock_skipped)
        .expect("large file relocate never fails");
    assert_eq!(host.open, 0);
    assert!(
        host.hw < 2_000_000,
        "expected hw < 2_000_000 after incremental compaction, got {} (moves={})",
        host.hw,
        host.moves
    );
    let reclaimed = u64::from(hw_start - host.hw);
    assert!(
        reclaimed * 10 > reusable_start * 9,
        "expected >90% of free space reclaimed, got {reclaimed} / {reusable_start}"
    );
}

#[test]
fn foreground_relocate_moves_single_holder_larger_than_move_blocks() {
    let mut fg = LargeFile::single_oversized_holder(100_000, 12_000, false);
    let mut lock_skipped = false;
    relocate::relocate(&mut fg, Policy::default(), &mut Cursor::default(), &mut lock_skipped).unwrap();
    assert_eq!(fg.rewrites, 1, "foreground must move oversized single holder");
    assert_eq!(fg.hw, 12_000);

    let mut bg = LargeFile::single_oversized_holder(100_000, 12_000, true);
    relocate::relocate(&mut bg, Policy::default(), &mut Cursor::default(), &mut lock_skipped).unwrap();
    assert_eq!(bg.rewrites, 0, "background must respect MOVE_BLOCKS budget");
    assert_eq!(bg.hw, 100_000);
}

#[test]
fn foreground_relocate_waits_through_transient_standby_lag_and_finishes() {
    for as_stream in [true, false] {
        let mut host = LargeFile::new(100_000, 60_000, 20);
        host.as_stream = as_stream;
        host.block_after_move = Some(1);
        host.wait_clears_lag = true;
        let mut lock_skipped = false;
        let more = relocate::relocate(&mut host, Policy::default(), &mut Cursor::default(), &mut lock_skipped).unwrap();
        assert_eq!(host.open, 0);
        assert!(!more, "foreground pass must finish after transient lag clears (as_stream={as_stream})");
        assert_eq!(host.waits, 1, "expected one wait_standby_lag call (as_stream={as_stream})");
        assert!(
            host.hw < 50_000,
            "expected hw < 50_000 after waiting through lag, got {} (as_stream={as_stream})",
            host.hw
        );
    }
}

#[test]
fn step_relocate_defers_cleanly_on_sustained_standby_lag() {
    let mut host = LargeFile::new(100_000, 60_000, 20);
    host.step_active = true;
    host.standby_blocked = true;
    let mut lock_skipped = false;
    let more = relocate::relocate(&mut host, Policy::default(), &mut Cursor::default(), &mut lock_skipped).unwrap();
    assert_eq!(host.open, 0);
    assert!(more, "step relocate must return Ok(true) (deferred) on sustained standby lag");
    assert_eq!(host.waits, 0, "step relocate must not sleep on standby lag");
}

#[test]
fn rehome_runs_once_per_cycle_across_multi_window_sweep() {
    struct MultiWindow {
        windows_left: usize,
        rehome_calls: usize,
        shrink_calls: usize,
        open: i32,
    }
    impl<'t> Host<'t> for MultiWindow {
        type Error = ();
        fn step_active(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn step_spent(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn check_interrupts(&mut self) -> Result<(), ()> {
            Ok(())
        }
        fn pace(&mut self) -> Result<(), ()> {
            Ok(())
        }
        fn standby_blocks_tail(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn standby_streams(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn xid_unassignable(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn paced_keeps_dead(&mut self) -> Result<bool, ()> {
            Ok(false)
        }
        fn high_water(&mut self) -> Result<u32, ()> {
            Ok(1000)
        }
        fn gen_floor(&mut self) -> Result<u64, ()> {
            Ok(0)
        }
        fn nblocks(&mut self) -> Result<u32, ()> {
            Ok(1000)
        }
        fn reusable_blocks(&mut self) -> Result<u64, ()> {
            Ok(500)
        }
        fn slab_rehome_start(&mut self, _: u32) -> Result<u32, ()> {
            Ok(900)
        }
        fn meta_used_from(&mut self, _: u32) -> Result<u32, ()> {
            Ok(10)
        }
        fn tail_shrink(&mut self, _: bool) -> Result<(), ()> {
            self.shrink_calls += 1;
            Ok(())
        }
        fn reclaim(&mut self) -> Result<(), ()> {
            Ok(())
        }
        fn rehome(&mut self) -> Result<(bool, bool), ()> {
            self.rehome_calls += 1;
            Ok((true, false))
        }
        fn open_pass(&mut self) -> Result<(), ()> {
            self.open += 1;
            Ok(())
        }
        fn reset_pass(&mut self) -> Result<(), ()> {
            Ok(())
        }
        fn close_pass(&mut self, _: bool) -> Result<(), ()> {
            self.open -= 1;
            Ok(())
        }
        fn open_run(&mut self) -> Result<(), ()> {
            self.open += 1;
            Ok(())
        }
        fn close_run(&mut self) -> Result<(), ()> {
            self.open -= 1;
            Ok(())
        }
        fn collect(&mut self, key: &mut [u8; 40]) -> Result<Holders<'t>, ()> {
            self.windows_left -= 1;
            key.fill(0);
            if self.windows_left > 0 {
                key[0] = self.windows_left as u8;
            }
            Ok(Holders { high_water: 1000, complete: false, ..Holders::default() })
        }
        fn reset_move(&mut self) -> Result<(), ()> {
            Ok(())
        }
        fn move_pieces(&mut self, _: usize, _: u32, _: Option<&Pick>) -> Result<PiecesMove, ()> {
            Ok(PiecesMove::Skipped)
        }
        fn move_below(&mut self, _: usize, _: &Pick, _: bool) -> Result<Rewrite, ()> {
            Ok(Rewrite::default())
        }
        fn refresh_scopes(&mut self) -> Result<(), ()> {
            Ok(())
        }
    }
    let mut host = MultiWindow { windows_left: 16, rehome_calls: 0, shrink_calls: 0, open: 0 };
    let mut lock_skipped = false;
    relocate::relocate(&mut host, Policy::default(), &mut Cursor::default(), &mut lock_skipped).unwrap();
    assert_eq!(host.open, 0);
    assert_eq!(host.windows_left, 0);
    assert_eq!(host.rehome_calls, 1, "rehome must run once per cycle, not once per window");
    assert_eq!(host.shrink_calls, 1, "idle mid-cycle windows must not call tail_shrink");
}
