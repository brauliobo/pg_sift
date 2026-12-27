#![forbid(unsafe_code)]

//! Pure-Rust `ProcessUtility` planner & validator (`ALTER TABLE`, `SET SCHEMA`,
//! `ATTACH PARTITION`, `VACUUM FULL`/`CLUSTER`/`REPACK`, `DISCARD ALL`,
//! `sift_tbl_rewrite_source`, and `REINDEX CONCURRENTLY` rebind of
//! `sift.tier_policies`) mirroring `src/table/utility.c` and `src/table/utility/*`.

use sift_col_api::HostRelId;

// ---------------------------------------------------------------------------
// `sift_tbl_rewrite_source` & rewrite nesting tracker (`table/utility.c`)
// ---------------------------------------------------------------------------

/// Identifies the source `sift_table` OID being rewritten into a `pg_temp_<oid>` heap
/// created by PostgreSQL `make_new_heap` (`sift_tbl_rewrite_source` in `src/table/utility.c`).
///
/// `lookup_source(candidate_oid)` returns `Some((namespace_oid, is_sift_table))` when the
/// candidate relation exists in `pg_class`.
pub fn resolve_rewrite_source<F>(
    rewriting: bool,
    temp_relname: &str,
    temp_namespace: u32,
    lookup_source: F,
) -> Option<HostRelId>
where
    F: FnOnce(HostRelId) -> Option<(u32, bool)>,
{
    if !rewriting {
        return None;
    }
    let digits = temp_relname.strip_prefix("pg_temp_")?;
    let oid: u32 = digits.parse().ok()?;
    if oid == 0 || format!("pg_temp_{oid}") != temp_relname {
        return None;
    }
    let candidate = HostRelId(oid);
    let (src_ns, is_sift_table) = lookup_source(candidate)?;
    if src_ns == temp_namespace && is_sift_table {
        Some(candidate)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// `REINDEX CONCURRENTLY` rebind of `sift.tier_policies` (`table/utility/rebind.c`)
// ---------------------------------------------------------------------------

/// Tracks deferred derived-index rebuilds during table-rebuilding DDL (`table/utility/build.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeferredDerivedQueue {
    active: bool,
    indexes: Vec<HostRelId>,
}

impl DeferredDerivedQueue {
    pub fn begin(&mut self) -> bool {
        if self.active {
            return false;
        }
        self.active = true;
        self.indexes.clear();
        true
    }

    pub fn defer(&mut self, index_oid: HostRelId) -> bool {
        if !self.active {
            return false;
        }
        if !self.indexes.contains(&index_oid) {
            self.indexes.push(index_oid);
        }
        true
    }

    pub fn len(&self) -> usize {
        self.indexes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.indexes.is_empty()
    }

    pub fn finish(&mut self) -> Vec<HostRelId> {
        self.active = false;
        std::mem::take(&mut self.indexes)
    }
}
