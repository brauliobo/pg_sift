use sift_f2_tier::step::{
    SweepEnd, SweepListing, TierMove, TierPartitions, TtlPartitions, sweep_listing, tier_out,
    ttl_step,
};
use sift_host::SiftError;

type Res<T> = Result<T, SiftError>;

#[derive(Default)]
struct Log(Vec<String>);

impl Log {
    fn add(&mut self, what: &str, i: usize) -> Res<()> {
        self.0.push(format!("{what}{i}"));
        Ok(())
    }
}

impl TtlPartitions for Log {
    fn count(&mut self) -> Res<usize> {
        Ok(2)
    }
    fn cut(&mut self, p: usize) -> Res<()> {
        self.add("cut", p)
    }
    fn lock(&mut self, p: usize) -> Res<bool> {
        Ok(p == 1)
    }
    fn expire(&mut self, p: usize) -> Res<()> {
        self.add("expire", p)
    }
    fn unlock(&mut self, p: usize) -> Res<()> {
        self.add("unlock", p)
    }
    fn leave(&mut self) -> Res<()> {
        self.add("leave", 0)
    }
}

#[test]
fn ttl_expires_only_the_partitions_it_locks() {
    let mut log = Log::default();
    ttl_step(&mut log).unwrap();
    assert_eq!(
        log.0,
        ["cut0", "leave0", "cut1", "expire1", "unlock1", "leave0"]
    );
}

struct Tier {
    moves: Vec<TierMove>,
    log: Log,
}

impl TierPartitions for Tier {
    fn count(&mut self) -> Res<usize> {
        Ok(3)
    }
    fn enter(&mut self, p: usize, _: usize) -> Res<Option<usize>> {
        Ok((p != 0).then_some(self.moves.len()))
    }
    fn eligible(&mut self, i: usize) -> Res<bool> {
        Ok(i != 0)
    }
    fn upload(&mut self, i: usize) -> Res<TierMove> {
        self.log.add("up", i)?;
        Ok(self.moves[i])
    }
    fn commit(&mut self) -> Res<()> {
        self.log.add("commit", 0)
    }
    fn leave(&mut self) -> Res<()> {
        self.log.add("leave", 0)
    }
}

#[test]
fn tier_batch_stops_when_spent_or_the_store_fails() {
    use TierMove::{Skipped, StoreFailed, Uploaded};
    let cases: [(Vec<TierMove>, usize, bool, &[&str]); 2] = [
        (
            vec![Uploaded, Skipped, Uploaded, Uploaded],
            1,
            true,
            &["leave0", "up1", "up2", "commit0", "leave0"],
        ),
        (
            vec![Uploaded, StoreFailed, Uploaded],
            9,
            false,
            &["leave0", "up1", "commit0", "leave0"],
        ),
    ];
    for (moves, budget, reached, log) in cases {
        let mut host = Tier {
            moves,
            log: Log::default(),
        };
        assert_eq!(tier_out(&mut host, budget).unwrap(), reached);
        assert_eq!(host.log.0, log);
    }
}

struct Listing {
    pages: usize,
    free: bool,
    log: Log,
}

impl SweepListing for Listing {
    fn page(&mut self) -> Res<Option<usize>> {
        self.pages -= 1;
        Ok(Some(3))
    }
    fn named(&mut self, k: usize) -> Res<bool> {
        Ok(k == 0)
    }
    fn marked(&mut self, k: usize) -> Res<Option<bool>> {
        Ok(Some(k == 1))
    }
    fn try_lock(&mut self) -> Res<bool> {
        Ok(self.free)
    }
    fn sweep(&mut self, k: usize) -> Res<bool> {
        self.log.add("sweep", k)?;
        Ok(true)
    }
    fn unlock(&mut self) -> Res<()> {
        self.log.add("unlock", 0)
    }
    fn has_more(&mut self) -> Res<bool> {
        Ok(self.pages > 0)
    }
}

#[test]
fn sweep_takes_the_lock_per_unmarked_orphan() {
    for (free, end, log) in [
        (
            true,
            SweepEnd::Done,
            &["sweep2", "unlock0", "sweep2", "unlock0"][..],
        ),
        (false, SweepEnd::Busy, &[][..]),
    ] {
        let mut host = Listing {
            pages: 2,
            free,
            log: Log::default(),
        };
        assert_eq!(sweep_listing(&mut host).unwrap(), end);
        assert_eq!(host.log.0, log);
    }
}
