#![forbid(unsafe_code)]

use sift_f2_wire::tail_pass::rehome::{self, Collected, Counters, Host, Lock, Meta, Space, Stats};

const TOP: u32 = 900;
const CUT: u32 = 700;

/// A file whose slabs from `TOP` hold `used` pages that one window moves out.
#[derive(Default)]
struct Fake {
    used: u32,
    reader: bool,
    busy: bool,
    moves_under_window: bool,
    split_list: bool,
    pinned_events: u32,
    collect_lineage_on_resume: bool,
    version: u64,
    log: Vec<&'static str>,
    open: i32,
}

impl Fake {
    fn file() -> Self {
        Self {
            used: 3,
            version: 1,
            ..Self::default()
        }
    }
}

impl Host for Fake {
    type Error = ();

    fn standby_blocks_tail(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn standby_streams(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn vacuum_reading(&mut self) -> Result<bool, ()> {
        Ok(self.reader)
    }
    fn scanned_here(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn nblocks(&mut self) -> Result<u32, ()> {
        Ok(1000)
    }
    fn check_interrupts(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn mark_io(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn account_io(&mut self) -> Result<(), ()> {
        self.log.push("io");
        Ok(())
    }
    fn meta(&mut self) -> Result<Meta, ()> {
        Ok(Meta {
            high_water: 1000,
            manifest_version: self.version,
            nscopes: i32::from(self.pinned_events > 0 || self.collect_lineage_on_resume),
        })
    }
    fn same_file(&mut self) -> Result<bool, ()> {
        Ok(true)
    }
    fn slab_rehome_start(&mut self, _: u32) -> Result<u32, ()> {
        Ok(TOP)
    }
    fn rehome_cut(&mut self, _: u32, _: u32) -> Result<u32, ()> {
        Ok(CUT)
    }
    fn rehome_ready(&mut self, _: u32, _: u32) -> Result<bool, ()> {
        Ok(true)
    }
    fn slab_room_below(&mut self, _: u32) -> Result<bool, ()> {
        self.log.push("slab_room");
        Ok(true)
    }
    fn meta_short_below(&mut self, _: u32) -> Result<u32, ()> {
        Ok(0)
    }
    fn meta_used_from(&mut self, _: u32) -> Result<u32, ()> {
        Ok(self.used)
    }
    fn reusable_blocks(&mut self) -> Result<u64, ()> {
        Ok(500)
    }
    fn space(&mut self) -> Result<Space, ()> {
        Ok(Space {
            nblocks: 1000,
            reusable: 500,
            meta_free: 16,
            ..Space::default()
        })
    }
    fn suffix_matured(&mut self, _: u32) -> Result<u64, ()> {
        Ok(0)
    }
    fn drain_pool_and_reclaim(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn reclaim_exclusive(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn meta_move(&mut self, _: bool) -> Result<(), ()> {
        Ok(())
    }
    fn rehome_lists(&mut self, _: u32) -> Result<u64, ()> {
        Ok(0)
    }
    fn tail_shrink(&mut self) -> Result<(), ()> {
        self.log.push("shrink");
        Ok(())
    }
    fn rehome_owners(&mut self, _: u32, _: &mut u64) -> Result<(bool, i32), ()> {
        self.log.push("owners");
        Ok((true, 0))
    }
    fn collect(&mut self, _: u32) -> Result<Collected, ()> {
        self.log.push("collect");
        let checkpoint = core::mem::take(&mut self.split_list);
        let has_scope = self.pinned_events > 0 || self.collect_lineage_on_resume;
        let scope_done = !self.collect_lineage_on_resume || self.pinned_events <= 1;
        Ok(Collected {
            holders: if self.pinned_events > 0 && self.collect_lineage_on_resume {
                1
            } else {
                2
            },
            lists: 1,
            scope: i32::from(has_scope && scope_done),
            checkpoint,
            directory_done: true,
            ..Collected::default()
        })
    }
    fn rehome_manifest(&mut self, _: u32) -> Result<bool, ()> {
        Ok(!self.moves_under_window)
    }
    fn rehome_holders(&mut self, _: u32) -> Result<(), ()> {
        if self.pinned_events > 0 {
            if self.collect_lineage_on_resume {
                self.pinned_events -= 1;
                self.used = self.used.saturating_sub(1);
            }
        } else {
            self.used = 0;
        }
        Ok(())
    }
    fn open_window(&mut self) -> Result<Lock, ()> {
        self.open += i32::from(!self.busy);
        Ok(Lock {
            lock_skipped: self.busy,
            standby_skipped: false,
        })
    }
    fn note_lock_yield(&mut self, _: bool) -> Result<(), ()> {
        Ok(())
    }
    fn close_window(&mut self) -> Result<(), ()> {
        self.open -= 1;
        Ok(())
    }
    fn counters(&mut self) -> Result<Counters, ()> {
        Ok(Counters::default())
    }
    fn reset_window(&mut self) -> Result<u64, ()> {
        Ok(4096)
    }
    fn relist_checkpoint(&mut self, _: u64) -> Result<bool, ()> {
        self.log.push("relist");
        self.version += 1;
        Ok(true)
    }
    fn report(&mut self, _: u64, _: u64) -> Result<(), ()> {
        Ok(())
    }
    fn gate(&mut self, _: bool) -> Result<(), ()> {
        Ok(())
    }
}

struct Outcome {
    done: bool,
    skipped: bool,
    stats: Stats,
    host: Fake,
}

fn run(mut host: Fake) -> Outcome {
    let (mut stats, mut skipped) = (Stats::default(), false);
    let done = rehome::run(&mut host, &mut stats, &mut skipped).expect("the fake never fails");
    assert_eq!(host.open, 0, "every locked window is closed");
    Outcome {
        done,
        skipped,
        stats,
        host,
    }
}

#[test]
fn a_run_moves_the_holders_then_the_owners_and_cuts_the_file() {
    let out = run(Fake::file());
    assert!(out.done && !out.skipped);
    assert_eq!(
        out.host.log,
        ["collect", "owners", "shrink", "shrink", "io"]
    );
    assert_eq!(
        (out.stats.windows, out.stats.holders, out.stats.moved),
        (2, 2, 3)
    );
    assert_eq!(out.stats.before, 1000);
    assert_eq!(out.stats.reason, rehome::COMPLETE.as_ptr());
}

#[test]
fn a_split_list_is_relisted_between_two_windows() {
    let out = run(Fake {
        split_list: true,
        ..Fake::file()
    });
    assert!(out.done);
    assert_eq!(out.host.log[..3], ["collect", "relist", "collect"]);
    assert_eq!(out.stats.checkpoints, 1);
}

#[test]
fn a_reader_a_busy_lock_and_a_changed_directory_defer_the_run() {
    let reader = run(Fake {
        reader: true,
        ..Fake::file()
    });
    assert!(reader.done && reader.host.log.is_empty());
    assert_eq!(reader.stats.reason, rehome::READER.as_ptr());

    let busy = run(Fake {
        busy: true,
        ..Fake::file()
    });
    assert!(!busy.done && busy.skipped);
    assert_eq!(busy.stats.requests, 1);
    assert_eq!(busy.stats.reason, rehome::BUSY.as_ptr());

    let changed = run(Fake {
        moves_under_window: true,
        ..Fake::file()
    });
    assert!(!changed.done);
    assert_eq!(changed.stats.changes, 1);
    assert_eq!(changed.stats.reason, rehome::CHANGED.as_ptr());
}

#[test]
fn resumed_lineage_events_unpin_trailing_slab_across_windows() {
    // When lineage events are skipped during resuming collection, the trailing
    // slab remains permanently pinned (`reason = PINNED`).
    let pinned = run(Fake {
        used: 2,
        pinned_events: 2,
        collect_lineage_on_resume: false,
        ..Fake::file()
    });
    assert!(pinned.done);
    assert_eq!(pinned.stats.reason, rehome::PINNED.as_ptr());
    assert_eq!(pinned.host.used, 2);

    // When lineage events are collected across resumed windows, every pinning
    // event header is rehomed and the run completes (`reason = COMPLETE`).
    let unpinned = run(Fake {
        used: 2,
        pinned_events: 2,
        collect_lineage_on_resume: true,
        ..Fake::file()
    });
    assert!(unpinned.done && !unpinned.skipped);
    assert_eq!(unpinned.stats.reason, rehome::COMPLETE.as_ptr());
    assert_eq!(unpinned.host.used, 0);
}
