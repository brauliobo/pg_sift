#![forbid(unsafe_code)]

//! Deterministic OID-ordered scope key store dependency lifecycle and deferred
//! drop queue (`src/col/keystore/rel.c`).

use std::collections::{BTreeMap, BTreeSet};

use crate::SIFT_KEYSTORE_LABEL;

/// A `(heap_oid, attno)` requirement collected prior to locking (`KeystoreNeed`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct KeystoreNeed {
    pub heap_oid: u32,
    pub attno: i16,
}

/// Canonical relation name for a column's scope key store (`store_name`).
pub fn keystore_relation_name(table: &str, column: &str, pass: u32) -> String {
    if pass == 0 {
        format!("{table}_{column}_{SIFT_KEYSTORE_LABEL}")
    } else {
        format!("{table}_{column}_{SIFT_KEYSTORE_LABEL}{pass}")
    }
}

/// Catalog record for a managed `sift_values` store relation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeystoreRelRecord {
    pub store_oid: u32,
    pub schema_oid: u32,
    pub name: String,
    pub column: String,
    pub owner_oid: u32,
    /// `DEPENDENCY_AUTO` on owning heap table (`None` before adoption on restored dump).
    pub heap_oid: Option<u32>,
    /// `DEPENDENCY_NORMAL` indexes referencing this store.
    pub dependent_indexes: BTreeSet<u32>,
}

/// Pure-Rust catalog state model mirroring `col/keystore/rel.c` discovery,
/// adoption, deterministic OID-ordered creation, owner/name sync, and cleanup.
#[derive(Clone, Debug, Default)]
pub struct KeystoreCatalog {
    next_oid: u32,
    /// Table metadata: `heap_oid -> (schema_oid, table_name, owner_oid, attno -> col_name)`.
    tables: BTreeMap<u32, TableMeta>,
    stores: BTreeMap<u32, KeystoreRelRecord>,
    /// Observed lock acquisition order (for deadlock-freedom assertions).
    lock_log: Vec<u32>,
}

#[derive(Clone, Debug)]
struct TableMeta {
    schema_oid: u32,
    name: String,
    owner_oid: u32,
    columns: BTreeMap<i16, String>,
}

impl KeystoreCatalog {
    pub fn new(first_oid: u32) -> Self {
        Self {
            next_oid: first_oid.max(1000),
            tables: BTreeMap::new(),
            stores: BTreeMap::new(),
            lock_log: Vec::new(),
        }
    }

    pub fn register_table(
        &mut self,
        heap_oid: u32,
        schema_oid: u32,
        name: impl Into<String>,
        owner_oid: u32,
        columns: &[(i16, &str)],
    ) {
        let mut cols = BTreeMap::new();
        for &(attno, cname) in columns {
            cols.insert(attno, cname.to_owned());
        }
        self.tables.insert(
            heap_oid,
            TableMeta {
                schema_oid,
                name: name.into(),
                owner_oid,
                columns: cols,
            },
        );
    }

    /// Inserts an orphan restored-dump `sift_values` relation with no table dependency yet.
    pub fn register_unadopted_store(
        &mut self,
        store_oid: u32,
        schema_oid: u32,
        name: impl Into<String>,
        column: impl Into<String>,
        owner_oid: u32,
    ) {
        self.stores.insert(
            store_oid,
            KeystoreRelRecord {
                store_oid,
                schema_oid,
                name: name.into(),
                column: column.into(),
                owner_oid,
                heap_oid: None,
                dependent_indexes: BTreeSet::new(),
            },
        );
    }

    pub fn is_store(&self, relid: u32) -> bool {
        self.stores.contains_key(&relid)
    }

    pub fn get(&self, store_oid: u32) -> Option<&KeystoreRelRecord> {
        self.stores.get(&store_oid)
    }

    pub fn lock_order_log(&self) -> &[u32] {
        &self.lock_log
    }

    /// Finds an existing store bound via `DEPENDENCY_AUTO` to `(heap_oid, attno)`.
    pub fn find(&self, heap_oid: u32, attno: i16) -> Option<u32> {
        let col = self.tables.get(&heap_oid)?.columns.get(&attno)?;
        self.stores
            .values()
            .find(|s| s.heap_oid == Some(heap_oid) && s.column == *col)
            .map(|s| s.store_oid)
    }

    /// Ensures every store in `needs` exists and is depended on by `index_oid`,
    /// acquiring table locks strictly in ascending `(heap_oid, attno)` order
    /// to prevent ABBA deadlocks (`sift_keystore_ensure_all`).
    pub fn ensure_all(&mut self, mut needs: Vec<KeystoreNeed>, index_oid: u32) -> Vec<u32> {
        needs.sort_unstable();
        needs.dedup();
        let mut ensured = Vec::with_capacity(needs.len());
        for need in needs {
            self.lock_log.push(need.heap_oid);
            if let Some(store_oid) = self.ensure_one(need.heap_oid, need.attno, index_oid) {
                ensured.push(store_oid);
            }
        }
        ensured
    }

    fn ensure_one(&mut self, heap_oid: u32, attno: i16, index_oid: u32) -> Option<u32> {
        let tmeta = self.tables.get(&heap_oid)?.clone();
        let col = tmeta.columns.get(&attno)?.clone();

        // 1. Existing auto-dependent store.
        let store_oid = if let Some(existing) = self.find(heap_oid, attno) {
            existing
        } else if let Some(adopted) = self.adopt_by_name(heap_oid, &tmeta, &col) {
            // 2. Adopted restored-dump relation by canonical name.
            adopted
        } else {
            // 3. Create new store relation.
            let mut pass = 0u32;
            let name = loop {
                let cand = keystore_relation_name(&tmeta.name, &col, pass);
                let taken = self
                    .stores
                    .values()
                    .any(|s| s.schema_oid == tmeta.schema_oid && s.name == cand);
                if !taken {
                    break cand;
                }
                pass += 1;
            };
            let oid = self.next_oid;
            self.next_oid += 1;
            self.stores.insert(
                oid,
                KeystoreRelRecord {
                    store_oid: oid,
                    schema_oid: tmeta.schema_oid,
                    name,
                    column: col,
                    owner_oid: tmeta.owner_oid,
                    heap_oid: Some(heap_oid),
                    dependent_indexes: BTreeSet::new(),
                },
            );
            oid
        };

        if let Some(rec) = self.stores.get_mut(&store_oid) {
            rec.dependent_indexes.insert(index_oid);
        }
        Some(store_oid)
    }

    fn adopt_by_name(&mut self, heap_oid: u32, tmeta: &TableMeta, col: &str) -> Option<u32> {
        for pass in 0u32..64 {
            let cand = keystore_relation_name(&tmeta.name, col, pass);
            if let Some(rec) = self
                .stores
                .values_mut()
                .find(|s| s.schema_oid == tmeta.schema_oid && s.name == cand && s.column == col)
            {
                rec.heap_oid = Some(heap_oid);
                return Some(rec.store_oid);
            }
        }
        None
    }

    /// Removes `index_oid`'s dependency from every store (called on `DROP INDEX`).
    pub fn detach_index(&mut self, index_oid: u32) {
        for rec in self.stores.values_mut() {
            rec.dependent_indexes.remove(&index_oid);
        }
    }

    /// Drops every store belonging to `heap_oid` with zero remaining dependent indexes.
    pub fn drop_unused(&mut self, heap_oid: u32) -> Vec<u32> {
        let unused: Vec<u32> = self
            .stores
            .values()
            .filter(|s| s.heap_oid == Some(heap_oid) && s.dependent_indexes.is_empty())
            .map(|s| s.store_oid)
            .collect();
        for &oid in &unused {
            self.stores.remove(&oid);
        }
        unused
    }

    /// Syncs owner of all stores of `heap_oid` after `ALTER TABLE ... OWNER TO` (`sift_keystore_follow_owner`).
    pub fn follow_owner(&mut self, heap_oid: u32, new_owner: u32) {
        if let Some(t) = self.tables.get_mut(&heap_oid) {
            t.owner_oid = new_owner;
        }
        for rec in self.stores.values_mut() {
            if rec.heap_oid == Some(heap_oid) {
                rec.owner_oid = new_owner;
            }
        }
    }

    /// Renames/moves all stores of `heap_oid` after `ALTER TABLE RENAME / SET SCHEMA` (`sift_keystore_follow_names`).
    pub fn follow_names(&mut self, heap_oid: u32, new_schema: u32, new_name: impl Into<String>) {
        let new_name = new_name.into();
        if let Some(t) = self.tables.get_mut(&heap_oid) {
            t.schema_oid = new_schema;
            t.name = new_name.clone();
        }
        let store_oids: Vec<u32> = self
            .stores
            .values()
            .filter(|s| s.heap_oid == Some(heap_oid))
            .map(|s| s.store_oid)
            .collect();
        for oid in store_oids {
            let col = match self.stores.get(&oid) {
                Some(r) => r.column.clone(),
                None => continue,
            };
            let mut pass = 0u32;
            let chosen = loop {
                let cand = keystore_relation_name(&new_name, &col, pass);
                let taken = self
                    .stores
                    .values()
                    .any(|s| s.store_oid != oid && s.schema_oid == new_schema && s.name == cand);
                if !taken {
                    break cand;
                }
                pass += 1;
            };
            if let Some(rec) = self.stores.get_mut(&oid) {
                rec.schema_oid = new_schema;
                rec.name = chosen;
            }
        }
    }
}

/// Telemetry counters for deferred drop cleanup (`SiftDropStats`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DropStats {
    pub events: u64,
    pub unique_heaps: u64,
    pub cleanups: u64,
    pub runs: u64,
    pub queued: u64,
}

/// Deferred post-drop cleanup queue with subtransaction rollback semantics (`DropSet`).
///
/// Packs `(heap_oid << 32) | subxact_xid` so rolled-back savepoints skip undone
/// drops while surviving drops are sorted, deduplicated by `heap_oid`, and cleaned up once.
#[derive(Clone, Debug, Default)]
pub struct DropQueue {
    events: Vec<u64>,
    first_subxid: Option<u32>,
    pub page_width: usize,
    pub stats: DropStats,
}

impl DropQueue {
    pub fn new(page_width: usize) -> Self {
        Self {
            events: Vec::new(),
            first_subxid: None,
            page_width: page_width.max(4),
            stats: DropStats::default(),
        }
    }

    /// Notes an index drop on `heap_oid` under optional subtransaction `subxid` (`sift_keystore_note_drop`).
    pub fn note_drop(&mut self, heap_oid: u32, subxid: Option<u32>) {
        if self.events.is_empty() {
            self.first_subxid = subxid;
        }
        let key = (u64::from(heap_oid) << 32) | u64::from(subxid.unwrap_or(0));
        self.events.push(key);
        self.stats.events += 1;
        self.stats.queued = self.events.len() as u64;
        if self.events.len().is_multiple_of(self.page_width) {
            self.stats.runs += 1;
        }
    }

    /// Handles subtransaction commit (`SUBXACT_EVENT_COMMIT_SUB`).
    pub fn commit_subxact(&mut self, sub: u32, parent: Option<u32>) {
        if self.first_subxid == Some(sub) {
            self.first_subxid = parent;
        }
    }

    /// Handles subtransaction abort (`SUBXACT_EVENT_ABORT_SUB`).
    pub fn abort_subxact(&mut self, sub: u32) {
        if self.first_subxid == Some(sub) {
            self.events.clear();
            self.first_subxid = None;
        } else {
            self.events.retain(|&k| (k as u32) != sub);
        }
        self.stats.queued = self.events.len() as u64;
    }

    /// Sorts, deduplicates by `heap_oid`, filters to active subtransactions, and invokes
    /// `clean_heap(heap_oid)` once per unique heap (`sift_keystore_finish_drops`).
    pub fn finish_drops<F, G>(&mut self, mut xid_live: F, mut clean_heap: G) -> bool
    where
        F: FnMut(u32) -> bool,
        G: FnMut(u32),
    {
        if self.events.is_empty() {
            return false;
        }
        self.events.sort_unstable();
        let mut last_heap = 0u32;
        for &key in &self.events {
            let heap_oid = (key >> 32) as u32;
            let xid = key as u32;
            if heap_oid == last_heap || (xid != 0 && !xid_live(xid)) {
                continue;
            }
            last_heap = heap_oid;
            self.stats.unique_heaps += 1;
            clean_heap(heap_oid);
            self.stats.cleanups += 1;
        }
        self.events.clear();
        self.first_subxid = None;
        self.stats.queued = 0;
        last_heap != 0
    }
}
