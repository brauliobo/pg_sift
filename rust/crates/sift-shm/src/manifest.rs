//! Manifest metadata snapshot value struct and relation/database invalidation bus
//! (`src/core/shm/manifest.c`).

use core::fmt;
use std::sync::{Arc, Mutex};

use crate::{BlockNumber, Oid, RelFileLocator};

/// Maximum registered invalidation listeners matching `MAX_INVALIDATORS`.
pub const MAX_INVALIDATORS: usize = 8;

/// In-memory snapshot of Block 0 metapage fields (`SiftShmIndexMeta`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct IndexMetaSnapshot {
    pub locator: RelFileLocator,
    pub state_flags: u32,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub partdir_root_blk: BlockNumber,
    pub scope_dir_blk: BlockNumber,
    pub partdir_level: u16,
    pub nscopes: u16,
    pub npartitions: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub oldest_active_xid: u32,
    pub meta_flags: u32,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub vm_all_visible_vblocks: u32,
    pub vm_all_frozen_vblocks: u32,
    pub l0_count_plus_one: u64,
    pub vm_total_vblocks: u64,
}

type RelInvalidator = Arc<dyn Fn(RelFileLocator) + Send + Sync>;
type DbInvalidator = Arc<dyn Fn(Oid) + Send + Sync>;

struct ListenerEntry {
    tag: u64,
    on_rel: Option<RelInvalidator>,
    on_db: Option<DbInvalidator>,
    drop_only: bool,
}

/// Fan-out invalidation bus invoked on `DROP`, `REINDEX`, abort, `DROP DATABASE`,
/// and quarantine transitions.
pub struct ManifestBus {
    listeners: Mutex<Vec<ListenerEntry>>,
}

impl ManifestBus {
    pub fn new() -> Self {
        Self {
            listeners: Mutex::new(Vec::new()),
        }
    }

    fn register_inner(
        &self,
        tag: u64,
        on_rel: Option<RelInvalidator>,
        on_db: Option<DbInvalidator>,
        drop_only: bool,
    ) -> bool {
        let Ok(mut list) = self.listeners.lock() else {
            return false;
        };
        if tag != 0
            && list
                .iter()
                .any(|e| e.tag == tag && e.drop_only == drop_only)
        {
            return false;
        }
        if list.len() >= MAX_INVALIDATORS {
            return false;
        }
        list.push(ListenerEntry {
            tag,
            on_rel,
            on_db,
            drop_only,
        });
        true
    }

    /// Register a listener invoked on every relation/DB invalidation and drop.
    pub fn register_invalidator(
        &self,
        tag: u64,
        on_rel: Option<RelInvalidator>,
        on_db: Option<DbInvalidator>,
    ) -> bool {
        self.register_inner(tag, on_rel, on_db, false)
    }

    /// Register a listener invoked only on committed relation drops (and DB invalidations).
    pub fn register_drop(
        &self,
        tag: u64,
        on_rel: Option<RelInvalidator>,
        on_db: Option<DbInvalidator>,
    ) -> bool {
        self.register_inner(tag, on_rel, on_db, true)
    }

    fn dispatch_rel(&self, loc: RelFileLocator, committed_drop: bool) {
        let callbacks: Vec<RelInvalidator> = {
            let Ok(list) = self.listeners.lock() else {
                return;
            };
            list.iter()
                .filter(|e| !e.drop_only || committed_drop)
                .filter_map(|e| e.on_rel.as_ref().map(Arc::clone))
                .collect()
        };
        for cb in callbacks {
            cb(loc);
        }
    }

    /// Notify all non-drop-only listeners of a relation invalidation (REINDEX/abort/quarantine).
    pub fn invalidate_rel(&self, loc: RelFileLocator) {
        self.dispatch_rel(loc, false);
    }

    /// Notify all listeners (including drop-only listeners) of a committed relation drop.
    pub fn drop_rel(&self, loc: RelFileLocator) {
        self.dispatch_rel(loc, true);
    }

    /// Notify all DB listeners of a database drop/invalidation.
    pub fn invalidate_db(&self, db: Oid) {
        let callbacks: Vec<DbInvalidator> = {
            let Ok(list) = self.listeners.lock() else {
                return;
            };
            list.iter()
                .filter_map(|e| e.on_db.as_ref().map(Arc::clone))
                .collect()
        };
        for cb in callbacks {
            cb(db);
        }
    }

    pub fn listener_count(&self) -> usize {
        self.listeners.lock().map_or(0, |l| l.len())
    }
}

impl Default for ManifestBus {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ManifestBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManifestBus")
            .field("listeners", &self.listener_count())
            .finish()
    }
}
