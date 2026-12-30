//! Memory budgets: bytes are charged before a buffer grows and given back when it is freed.
//!
//! ```text
//! SharedBudget (shared memory of a query) <- Budget (a process) <- Budget (a share) <- Charge, BudgetVec
//! ```
//!
//! A budget draws from its source in steps, so growing a buffer rarely reaches memory that other processes use.
//! [`Full`] is an answer, not an error: the caller spills, works in smaller slices, or reports it.
//!
//! Dropping a budget gives back all it drew, also for charges whose destructor never ran because an error jumped over them.

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const MAX_STEP: usize = 64 * 1024;
const STEPS: usize = 64;

/// The bytes asked for do not fit in what the budget has left.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Full {
    pub needed: usize,
    pub free: usize,
}

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "memory budget is full ({} bytes needed, {} free)", self.needed, self.free)
    }
}

impl core::error::Error for Full {}

/// Where a [`Budget`] draws its bytes from. Called with the lock of the budget held: it must return without unwinding.
pub trait Source: Send + Sync + fmt::Debug {
    fn take(&self, bytes: usize) -> Result<(), Full>;
    fn give(&self, bytes: usize);
}

#[derive(Debug)]
struct Level {
    limit: usize,
    used: usize,
    drawn: usize,
    peak: usize,
}

#[derive(Debug)]
struct Inner {
    limit: usize,
    minimum: usize,
    step: usize,
    source: Option<Arc<dyn Source>>,
    level: Mutex<Level>,
}

/// A limit in bytes and what is charged against it. It outlives its charges and shares: once it is dropped they are full.
#[derive(Debug)]
pub struct Budget(Arc<Inner>);

impl Budget {
    /// A budget of its own.
    pub fn new(limit: usize) -> Self {
        Self::build(limit, limit, None)
    }

    /// A budget of at most `limit` bytes that draws from `source`. It holds `minimum` bytes until it is dropped.
    pub fn drawing(limit: usize, minimum: usize, source: Arc<dyn Source>) -> Result<Self, Full> {
        let minimum = minimum.min(limit);
        source.take(minimum)?;
        Ok(Self::build(limit, minimum, Some(source)))
    }

    /// A share of this budget: `minimum` bytes are its own, further ones come from what the other shares leave free.
    pub fn share(&self, minimum: usize) -> Result<Self, Full> {
        Self::drawing(self.limit(), minimum, self.0.clone())
    }

    fn build(limit: usize, minimum: usize, source: Option<Arc<dyn Source>>) -> Self {
        let level = Mutex::new(Level { limit, used: 0, drawn: minimum, peak: 0 });
        Self(Arc::new(Inner { limit, minimum, step: (limit / STEPS).min(MAX_STEP), source, level }))
    }

    /// Charges `bytes` until the charge is dropped.
    pub fn charge(&self, bytes: usize) -> Result<Charge, Full> {
        let mut charge = Charge { budget: self.0.clone(), bytes: 0 };
        charge.grow(bytes)?;
        Ok(charge)
    }

    pub fn limit(&self) -> usize {
        self.0.limit
    }

    pub fn used(&self) -> usize {
        self.0.level().used
    }

    /// The most that was charged at one time.
    pub fn peak(&self) -> usize {
        self.0.level().peak
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        let mut level = self.0.level();
        level.limit = 0;
        let drawn = core::mem::take(&mut level.drawn);
        if let Some(source) = &self.0.source {
            source.give(drawn);
        }
    }
}

impl Inner {
    fn level(&self) -> MutexGuard<'_, Level> {
        self.level.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn draw(&self, level: &mut Level, short: usize) -> Result<(), Full> {
        let Some(source) = &self.source else { return Ok(()) };
        let step = short.max(self.step).min(self.limit - level.drawn);
        let drawn = match source.take(step) {
            Ok(()) => step,
            Err(_) => source.take(short).map(|()| short)?,
        };
        level.drawn += drawn;
        Ok(())
    }
}

impl Source for Inner {
    fn take(&self, bytes: usize) -> Result<(), Full> {
        let mut level = self.level();
        let free = level.limit.saturating_sub(level.used);
        if bytes > free {
            return Err(Full { needed: bytes, free });
        }
        let used = level.used + bytes;
        if used > level.drawn {
            let short = used - level.drawn;
            self.draw(&mut level, short)?;
        }
        level.used = used;
        level.peak = level.peak.max(used);
        Ok(())
    }

    fn give(&self, bytes: usize) {
        let mut level = self.level();
        debug_assert!(bytes <= level.used, "a budget gets back what was charged");
        level.used = level.used.saturating_sub(bytes);
        let keep = (level.used + self.step).max(self.minimum);
        if let Some(source) = &self.source
            && level.drawn >= keep + self.step
        {
            source.give(level.drawn - keep);
            level.drawn = keep;
        }
    }
}

/// The budget of a query in shared memory. Each worker draws from it through a [`Budget`] of its own.
#[repr(C)]
#[derive(Debug)]
pub struct SharedBudget {
    limit: AtomicU64,
    used: AtomicU64,
    peak: AtomicU64,
}

impl SharedBudget {
    pub const fn new(limit: usize) -> Self {
        Self { limit: AtomicU64::new(limit as u64), used: AtomicU64::new(0), peak: AtomicU64::new(0) }
    }

    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed) as usize
    }

    /// The most that all workers had drawn at one time.
    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed) as usize
    }
}

impl Source for SharedBudget {
    fn take(&self, bytes: usize) -> Result<(), Full> {
        let (limit, more) = (self.limit.load(Ordering::Relaxed), bytes as u64);
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let free = limit.saturating_sub(used);
            if more > free {
                return Err(Full { needed: bytes, free: free as usize });
            }
            match self.used.compare_exchange_weak(used, used + more, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => used = now,
            }
        }
        self.peak.fetch_max(used + more, Ordering::Relaxed);
        Ok(())
    }

    fn give(&self, bytes: usize) {
        let before = self.used.fetch_sub(bytes as u64, Ordering::Relaxed);
        debug_assert!(before >= bytes as u64, "a budget gets back what was drawn");
    }
}

/// Bytes charged to a budget. Dropping it gives them back.
#[derive(Debug)]
pub struct Charge {
    budget: Arc<Inner>,
    bytes: usize,
}

impl Charge {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// An empty charge to the same budget.
    pub(crate) fn beside(&self) -> Self {
        Self { budget: self.budget.clone(), bytes: 0 }
    }

    /// Charges `more` bytes, or leaves the charge as it is.
    pub fn grow(&mut self, more: usize) -> Result<(), Full> {
        self.budget.take(more)?;
        self.bytes += more;
        Ok(())
    }

    /// Gives back what is charged above `bytes`.
    pub fn shrink_to(&mut self, bytes: usize) {
        let less = self.bytes.saturating_sub(bytes);
        self.budget.give(less);
        self.bytes -= less;
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.shrink_to(0);
    }
}
