//! The maintenance step of the tier and the TTL of a `sift_table`
//! (`src/col/f2/tier/maint.c`): which partition is locked when, which parts move
//! while the batch lasts, and which objects the sweep looks at.

use sift_host::SiftError;

pub trait TtlPartitions {
    fn count(&mut self) -> Result<usize, SiftError>;
    /// Cuts the settled parts that straddle the cutoff.
    fn cut(&mut self, partition: usize) -> Result<(), SiftError>;
    /// False when a compaction holds the partition.
    fn lock(&mut self, partition: usize) -> Result<bool, SiftError>;
    fn expire(&mut self, partition: usize) -> Result<(), SiftError>;
    fn unlock(&mut self, partition: usize) -> Result<(), SiftError>;
    fn leave(&mut self) -> Result<(), SiftError>;
}

/// `ttl_step`.
pub fn ttl_step(host: &mut impl TtlPartitions) -> Result<(), SiftError> {
    for p in 0..host.count()? {
        host.cut(p)?;
        if host.lock(p)? {
            host.expire(p)?;
            host.unlock(p)?;
        }
        host.leave()?;
    }
    Ok(())
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TierMove {
    Skipped,
    Uploaded,
    StoreFailed,
}

pub trait TierPartitions {
    fn count(&mut self) -> Result<usize, SiftError>;
    /// Reads the parts of the partition for a batch of at most `cap`; their
    /// number, or `None` when the partition keeps its parts.
    fn enter(&mut self, partition: usize, budget: usize) -> Result<Option<usize>, SiftError>;
    fn eligible(&mut self, part: usize) -> Result<bool, SiftError>;
    fn upload(&mut self, part: usize) -> Result<TierMove, SiftError>;
    /// Makes the uploaded parts remote.
    fn commit(&mut self) -> Result<(), SiftError>;
    fn leave(&mut self) -> Result<(), SiftError>;
}

/// Moves the eligible parts of one partition while `budget` lasts; false when
/// the store failed.
fn tier_partition(
    host: &mut impl TierPartitions,
    partition: usize,
    budget: &mut usize,
) -> Result<bool, SiftError> {
    let Some(nparts) = host.enter(partition, *budget)? else {
        return Ok(true);
    };
    let mut reached = true;
    for i in 0..nparts {
        if !reached || *budget == 0 {
            break;
        }
        if !host.eligible(i)? {
            continue;
        }
        match host.upload(i)? {
            TierMove::Uploaded => *budget -= 1,
            TierMove::StoreFailed => reached = false,
            TierMove::Skipped => {}
        }
    }
    host.commit()?;
    Ok(reached)
}

/// `tier_step` past its setup: true when the store answered every upload.
pub fn tier_out(host: &mut impl TierPartitions, mut budget: usize) -> Result<bool, SiftError> {
    for p in 0..host.count()? {
        let reached = tier_partition(host, p, &mut budget)?;
        host.leave()?;
        if !reached {
            return Ok(false);
        }
        if budget == 0 {
            break;
        }
    }
    Ok(true)
}

pub trait SweepListing {
    /// The number of keys of the next page; `None` when the store failed.
    fn page(&mut self) -> Result<Option<usize>, SiftError>;
    fn named(&mut self, key: usize) -> Result<bool, SiftError>;
    /// Whether the key already has a retirement mark; `None` when the store failed.
    fn marked(&mut self, key: usize) -> Result<Option<bool>, SiftError>;
    fn try_lock(&mut self) -> Result<bool, SiftError>;
    /// Marks or deletes the key under the lock; false when the store failed.
    fn sweep(&mut self, key: usize) -> Result<bool, SiftError>;
    fn unlock(&mut self) -> Result<(), SiftError>;
    fn has_more(&mut self) -> Result<bool, SiftError>;
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SweepEnd {
    Done,
    /// Maintenance of the table is held elsewhere.
    Busy,
    StoreFailed,
}

fn sweep_page(host: &mut impl SweepListing, nkeys: usize) -> Result<SweepEnd, SiftError> {
    for k in 0..nkeys {
        if host.named(k)? {
            continue;
        }
        match host.marked(k)? {
            None => return Ok(SweepEnd::StoreFailed),
            Some(true) => continue,
            Some(false) => {}
        }
        if !host.try_lock()? {
            return Ok(SweepEnd::Busy);
        }
        let swept = host.sweep(k)?;
        host.unlock()?;
        if !swept {
            return Ok(SweepEnd::StoreFailed);
        }
    }
    Ok(SweepEnd::Done)
}

/// `sweep_store`.
pub fn sweep_listing(host: &mut impl SweepListing) -> Result<SweepEnd, SiftError> {
    loop {
        let Some(nkeys) = host.page()? else {
            return Ok(SweepEnd::StoreFailed);
        };
        let end = sweep_page(host, nkeys)?;
        if end != SweepEnd::Done || !host.has_more()? {
            return Ok(end);
        }
    }
}
