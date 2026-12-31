use sift_pg_base::pg::{PgError, guard};
use sift_pg_sys::pg;

unsafe extern "C-unwind" {
    fn sift_test_wait(gate: i32);
    static sift_test_merge_gate: bool;
    static sift_test_worker_gate: bool;
}

/// Where a test can stop a background worker.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Gate {
    Merge,
    RowTexts,
}

impl Gate {
    pub(crate) fn wait(self) -> Result<(), PgError> {
        // SAFETY: reads flags of this backend, and the guard catches a canceled wait.
        guard(|| unsafe {
            let (held, key) = match self {
                Self::Merge => (sift_test_merge_gate, 4),
                Self::RowTexts => (sift_test_worker_gate, 7),
            };
            if held && pg::MyBackendType == pg::BackendType::B_BG_WORKER {
                sift_test_wait(key);
            }
        })
    }
}
