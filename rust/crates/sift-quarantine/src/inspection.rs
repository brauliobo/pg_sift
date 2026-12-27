//! Pure-Rust quarantine SQL inspection & reaping helpers (`src/core/quarantine/sql.c`).

/// Summary of active confirmed entries in the shared quarantine registry.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct QuarActiveCount {
    pub here: i32,
    pub all: u32,
    pub matches_atomic: bool,
}

/// Evaluates whether the shared atomic `active_count` matches the scanned confirmed entry count.
pub const fn summarize_active(here: i32, all: u32, atomic_active: u32) -> QuarActiveCount {
    QuarActiveCount {
        here,
        all,
        matches_atomic: atomic_active == all,
    }
}

/// Computes whether a `pg_class` tuple matches a quarantined `QuarKey`.
pub const fn rel_file_matches(
    tup_relfilenode: u32,
    tup_reltablespace: u32,
    my_db_tablespace: u32,
    key_rel: u32,
    key_spc: u32,
) -> bool {
    let spc = if tup_reltablespace != 0 {
        tup_reltablespace
    } else {
        my_db_tablespace
    };
    tup_relfilenode == key_rel && spc == key_spc
}
