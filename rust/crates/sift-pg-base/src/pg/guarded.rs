//! The functions of `sift-pg-sys/bindings/guarded.txt` under their PostgreSQL names. An error they raise is returned.

use super::{PgError, guard};

/// PostgreSQL only asserts that a transaction runs, and a release build has no assertions.
fn in_transaction<T>(call: impl FnOnce() -> T) -> Result<T, PgError> {
    if !sift_pg_sys::pg::IsTransactionState() {
        return Err(sift_host::SiftError::invariant("a catalog lookup ran outside a transaction").into());
    }
    guard(call)
}

macro_rules! guarded {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => { $(
        #[allow(non_snake_case)]
        pub fn $name($($arg: $ty),*) -> Result<$ret, PgError> {
            // SAFETY: a transaction runs, and the list names only functions that are then fine with every value.
            in_transaction(|| unsafe { sift_pg_sys::pg::$name($($arg),*) })
        }
    )* };
}
sift_pg_sys::guarded_functions!(guarded);
