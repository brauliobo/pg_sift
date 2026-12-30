//! The budget of an operation of this backend, within the memory limit of the server.

use std::sync::{Arc, OnceLock};

use sift_alloc::{Budget, Full, Source};

/// Makes room for so many bytes in the limit of the server and returns it, or `None` while no limit is set.
pub type ServerMemory = fn(usize) -> Option<Arc<dyn Source>>;

static SERVER: OnceLock<ServerMemory> = OnceLock::new();

/// Names the limit of the server, once for each library load.
pub fn register_server(memory: ServerMemory) {
    SERVER.get_or_init(|| memory);
}

/// A budget of `limit` bytes that also counts in `sift.max_server_memory_usage`. It holds `minimum` bytes from the start.
///
/// Take `limit` from `sift_mem_budget_bytes`, which reads `work_mem`, `hash_mem_multiplier` or `maintenance_work_mem`.
/// Keep the budget where an error of PostgreSQL drops it: in a [`PgOwned`](super::PgOwned), or a local with every call in
/// [`guard`](super::guard()).
pub fn backend_budget(limit: usize, minimum: usize) -> Result<Budget, Full> {
    match SERVER.get().and_then(|memory| memory(minimum)) {
        Some(server) => Budget::drawing(limit, minimum, server),
        None => Ok(Budget::new(limit)),
    }
}
