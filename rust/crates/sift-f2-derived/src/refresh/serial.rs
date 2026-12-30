//! The serial refresh loop over the planned parts of a derived index.

use crate::orchestrate::SiftDerivedRun;
use crate::parallel::{DEFER_BUDGET, DEFER_LOCK_WAITER, PartDisp, PartPlanFlags, part_disp};

/// What a refresh step did so far, what it leaves for the next one, and why.
#[derive(Copy, Clone, Debug, Default)]
pub struct SerialRefresh {
    pub run: SiftDerivedRun,
    pub defer_reasons: u16,
    /// The step ends without publishing.
    pub busy: bool,
    /// Parts rebuilt or merged.
    pub parts_done: u64,
    yielded: bool,
}

impl SerialRefresh {
    /// Gives the relation up to a session that waits for its lock.
    pub fn stop_for_waiter(&mut self, waiting: bool) -> bool {
        self.busy = waiting;
        if waiting {
            self.defer_reasons |= DEFER_LOCK_WAITER;
        }
        waiting
    }

    /// Whether the next part may be looked at. A step told to yield before any work ends busy; one
    /// that worked enough to pay for its publication defers the rest.
    pub fn enter_part(&mut self, worked_enough: bool, yield_asked: impl FnOnce() -> bool) -> bool {
        if !self.yielded && (!self.run.did_work || worked_enough) && yield_asked() {
            self.busy = !self.run.did_work;
            self.yielded = self.run.did_work;
        }
        !self.busy
    }

    /// Decides what happens to a part, and accounts it when it is carried.
    pub fn place(&mut self, part: PartPlanFlags, budget_hit: impl FnOnce() -> bool) -> PartDisp {
        let spent = self.yielded || (self.run.did_work && budget_hit());
        let (disp, reason) = part_disp(part, spent);
        self.defer_reasons |= reason;
        self.run.carried(disp, part.before_cursor || part.after_target);
        disp
    }

    /// Accounts a part that was rebuilt or merged; `cut_short` when the budget ended inside it.
    pub const fn built(&mut self, cut_short: bool, more: bool) {
        self.yielded |= cut_short;
        self.run.more |= more;
        self.run.did_work = true;
        self.parts_done += 1;
        if self.yielded {
            self.defer_reasons |= DEFER_BUDGET;
        }
    }

    /// Defers the parts after a built one when the step is asked to yield.
    pub fn leave_part(&mut self, worked_enough: bool, yield_asked: impl FnOnce() -> bool) {
        self.yielded |= worked_enough && yield_asked();
    }
}
