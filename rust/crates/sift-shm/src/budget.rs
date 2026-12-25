//! Cluster-wide memory admission ledger (80% spill / 100% deny) and multiplexed
//! LIFO exit hook registry (`src/core/shm/budget.c`).

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Soft watermark percentage triggering spill/backpressure.
pub const ADMIT_SOFT_PCT: u64 = 80;
/// Maximum non-DSA before-exit callbacks per backend.
pub const SHM_BEFORE_EXIT_CBS_MAX: usize = 128;
/// Maximum DSA detach exit callbacks per backend.
pub const SHM_DSA_EXIT_CBS_MAX: usize = 32;

/// Cluster-wide server memory admission pressure state.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AdmitState {
    /// Below 80% soft watermark (or admission cap disabled `limit == 0`).
    Ok = 0,
    /// `>= 80%` soft watermark and `< 100%` hard limit: spill aggressively.
    Spill = 1,
    /// `>= 100%` hard limit: refuse/backpressure before OOM.
    Deny = 2,
}

/// Cache-line-aligned cluster-wide memory admission tracker (`SiftShmAdmitLedger`).
#[repr(C, align(64))]
#[derive(Debug)]
pub struct MemAdmission {
    limit_bytes: AtomicU64,
    committed: AtomicU64,
    admit_spills: AtomicU64,
    admit_denials: AtomicU64,
}

impl MemAdmission {
    /// Create a new admission ledger with `limit_bytes` (`0` = unbounded).
    pub const fn new(limit_bytes: u64) -> Self {
        Self {
            limit_bytes: AtomicU64::new(limit_bytes),
            committed: AtomicU64::new(0),
            admit_spills: AtomicU64::new(0),
            admit_denials: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn set_limit(&self, limit_bytes: u64) {
        self.limit_bytes.store(limit_bytes, Ordering::Release);
    }

    #[inline]
    pub fn limit(&self) -> u64 {
        self.limit_bytes.load(Ordering::Acquire)
    }

    #[inline]
    pub fn used(&self) -> u64 {
        self.committed.load(Ordering::Acquire)
    }

    #[inline]
    pub fn spills(&self) -> u64 {
        self.admit_spills.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn denials(&self) -> u64 {
        self.admit_denials.load(Ordering::Relaxed)
    }

    /// Evaluate cluster memory pressure if `extra` additional bytes were requested.
    pub fn pressure(&self, extra: u64) -> AdmitState {
        let limit = self.limit();
        if limit == 0 {
            return AdmitState::Ok;
        }
        let used = self.used();
        let projected = used.saturating_add(extra);
        if projected >= limit {
            return AdmitState::Deny;
        }
        let soft = limit / 100 * ADMIT_SOFT_PCT + (limit % 100) * ADMIT_SOFT_PCT / 100;
        if projected >= soft {
            AdmitState::Spill
        } else {
            AdmitState::Ok
        }
    }

    /// Atomically admit `bytes` against the hard limit.
    ///
    /// Returns `true` if admitted (updating `admit_spills` if post-admission usage
    /// crosses the 80% soft watermark), or `false` if admitting would exceed 100%
    /// (incrementing `admit_denials`).
    pub fn admit(&self, bytes: u64) -> bool {
        if bytes == 0 {
            return true;
        }
        let limit = self.limit();
        if limit == 0 {
            self.committed.fetch_add(bytes, Ordering::AcqRel);
            return true;
        }
        let mut used = self.committed.load(Ordering::Acquire);
        loop {
            if bytes > limit || used > limit - bytes {
                self.admit_denials.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            let after = used + bytes;
            match self.committed.compare_exchange_weak(
                used,
                after,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    let soft = limit / 100 * ADMIT_SOFT_PCT + (limit % 100) * ADMIT_SOFT_PCT / 100;
                    if after >= soft {
                        self.admit_spills.fetch_add(1, Ordering::Relaxed);
                    }
                    return true;
                }
                Err(actual) => used = actual,
            }
        }
    }

    /// Saturating atomic release of `bytes` back to the cluster ledger.
    pub fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut cur = self.committed.load(Ordering::Acquire);
        while let Err(actual) = self.committed.compare_exchange_weak(
            cur,
            cur.saturating_sub(bytes),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            cur = actual;
        }
    }
}

impl Default for MemAdmission {
    fn default() -> Self {
        Self::new(0)
    }
}

type ExitHookFn = Box<dyn FnOnce(i32) + Send>;

struct ExitHookEntry {
    tag: u64,
    cb: ExitHookFn,
}

/// Multiplexed LIFO SHM/DSA exit hook dispatcher (`src/core/shm/budget.c`).
///
/// Guarantees exact teardown order:
/// 1. Non-DSA callbacks in LIFO order.
/// 2. `exiting` flips to `true` (blocking late DSA re-attaches).
/// 3. DSA detach callbacks in LIFO order.
/// 4. Final credit-return callback.
pub struct ExitHookRegistry {
    before_exit: Mutex<Vec<ExitHookEntry>>,
    dsa_exit: Mutex<Vec<ExitHookEntry>>,
    credit_return: Mutex<Option<ExitHookFn>>,
    exiting: AtomicBool,
}

impl ExitHookRegistry {
    pub fn new() -> Self {
        Self {
            before_exit: Mutex::new(Vec::new()),
            dsa_exit: Mutex::new(Vec::new()),
            credit_return: Mutex::new(None),
            exiting: AtomicBool::new(false),
        }
    }

    /// True once non-DSA callbacks finished and DSA detach phase began.
    #[inline]
    pub fn is_exiting(&self) -> bool {
        self.exiting.load(Ordering::Acquire)
    }

    fn register_into(
        slot: &Mutex<Vec<ExitHookEntry>>,
        cap: usize,
        tag: u64,
        cb: ExitHookFn,
    ) -> bool {
        let Ok(mut list) = slot.lock() else {
            return false;
        };
        if (tag != 0 && list.iter().any(|e| e.tag == tag)) || list.len() >= cap {
            return false;
        }
        list.push(ExitHookEntry { tag, cb });
        true
    }

    /// Register a deduplicated non-DSA exit hook (runs LIFO before DSA detach).
    /// Returns `false` if duplicate `tag` or capacity reached.
    pub fn register_before_exit(&self, tag: u64, cb: impl FnOnce(i32) + Send + 'static) -> bool {
        Self::register_into(
            &self.before_exit,
            SHM_BEFORE_EXIT_CBS_MAX,
            tag,
            Box::new(cb),
        )
    }

    /// Register a deduplicated DSA detach hook (runs LIFO after non-DSA hooks).
    /// Returns `false` if duplicate `tag` or capacity reached.
    pub fn register_dsa_exit(&self, tag: u64, cb: impl FnOnce(i32) + Send + 'static) -> bool {
        Self::register_into(&self.dsa_exit, SHM_DSA_EXIT_CBS_MAX, tag, Box::new(cb))
    }

    /// Set the final credit-return callback invoked after all DSA hooks complete.
    pub fn set_credit_return(&self, cb: impl FnOnce(i32) + Send + 'static) {
        if let Ok(mut slot) = self.credit_return.lock() {
            *slot = Some(Box::new(cb));
        }
    }

    /// Run all registered exit hooks in strict LIFO phase order.
    pub fn dispatch(&self, exit_code: i32) {
        loop {
            let next = self.before_exit.lock().ok().and_then(|mut l| l.pop());
            let Some(entry) = next else {
                break;
            };
            (entry.cb)(exit_code);
        }
        self.exiting.store(true, Ordering::SeqCst);
        loop {
            let next = self.dsa_exit.lock().ok().and_then(|mut l| l.pop());
            let Some(entry) = next else {
                break;
            };
            (entry.cb)(exit_code);
        }
        if let Some(cb) = self.credit_return.lock().ok().and_then(|mut s| s.take()) {
            cb(exit_code);
        }
    }
}

impl Default for ExitHookRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ExitHookRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExitHookRegistry")
            .field(
                "before_exit_len",
                &self.before_exit.lock().map_or(0, |l| l.len()),
            )
            .field("dsa_exit_len", &self.dsa_exit.lock().map_or(0, |l| l.len()))
            .field("exiting", &self.is_exiting())
            .finish()
    }
}
