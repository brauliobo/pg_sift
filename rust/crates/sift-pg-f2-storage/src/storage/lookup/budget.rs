//! What planning a refresh may read before it leaves the rest to a later step.
use core::cell::Cell;

/// The bytes that a plan read, and whether it has to stop. A cap of zero is no cap.
#[derive(Debug, Default)]
pub struct PlanBudget {
    cap: u64,
    spent: Cell<u64>,
    exhausted: Cell<bool>,
}

impl PlanBudget {
    pub const fn new(cap: u64) -> Self {
        Self { cap, spent: Cell::new(0), exhausted: Cell::new(false) }
    }

    pub fn charge(&self, bytes: u64) {
        self.spent.set(self.spent.get().wrapping_add(bytes));
        let capped = self.cap > 0 && self.spent.get() >= self.cap;
        if capped
            || ((crate::host::bindings().maint.sift_maint_step_active)()
                && (crate::host::bindings().maint.sift_maint_step_spent)((crate::host::bindings()
                    .maint
                    .sift_f2_step_budget)()))
        {
            self.exhausted.set(true);
        }
    }

    pub const fn is_exhausted(&self) -> bool {
        self.exhausted.get()
    }
}
