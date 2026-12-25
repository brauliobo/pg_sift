#![forbid(unsafe_code)]

//! Cross-format connection routing, `track_changes` trigger dispatch & cache,
//! and `SIFT_SQL_*` inspection/maintenance dispatch router
//! (`src/col/am/{conn_route.c,track.c,sql_dispatch.c}`).

use std::collections::HashMap;

use sift_col_api::{ColType, ConnSpec, ConnStamp, HostAttrNum, HostRelId};
use sift_host::SiftError;

use crate::dispatch::{FormatMajor, SiftColSqlFn, SqlAcl};

/// Candidate parent index considered by [`select_serving_index`] (`sift_conn_serving_index`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParentIndexCandidate {
    pub index_oid: HostRelId,
    pub format_major: FormatMajor,
    pub is_sift_col: bool,
    pub is_ready: bool,
    pub is_valid: bool,
    pub is_quarantined: bool,
    pub track_changes: String,
    pub tracked_heap_attno: Option<HostAttrNum>,
    pub covers_key_column: bool,
    pub parent_track_deaf: bool,
    pub f2_journal_id_ok: bool,
    pub accepts_auto_key: bool,
}

/// Selects the serving parent `sift_col` index for `key_attno` (`sift_conn_serving_index`).
///
/// Rules mirrored from `src/col/am/conn_route.c`:
/// - Only ready, valid, non-quarantined `sift_col` indexes qualify.
/// - Tracked indexes beat untracked (`track_changes = 'off'`) indexes.
/// - When `want_major` is `None`, Format 2 beats Format 1; ties prefer lowest OID.
pub fn select_serving_index(
    candidates: &[ParentIndexCandidate],
    key_attno: HostAttrNum,
    want_major: Option<FormatMajor>,
) -> Option<(HostRelId, FormatMajor)> {
    let mut best: Option<(HostRelId, FormatMajor, bool)> = None;
    let mut sorted: Vec<&ParentIndexCandidate> = candidates.iter().collect();
    sorted.sort_by_key(|c| c.index_oid);

    for cand in sorted {
        if !cand.is_sift_col || !cand.is_ready || !cand.is_valid || cand.is_quarantined {
            continue;
        }
        let rk = cand.track_changes.as_str();
        let automatic = rk == "auto" || rk == "ctid";
        let untracked = rk == "off";
        if automatic || untracked {
            if cand.parent_track_deaf {
                continue;
            }
            if untracked && !cand.covers_key_column {
                continue;
            }
            if !cand.f2_journal_id_ok || !cand.accepts_auto_key {
                continue;
            }
        } else if cand.tracked_heap_attno != Some(key_attno) {
            continue;
        }
        if let Some(want) = want_major
            && cand.format_major != want
        {
            continue;
        }
        if cand.format_major == FormatMajor::F2 && !cand.f2_journal_id_ok {
            continue;
        }
        let replace = match best {
            None => true,
            Some((_, best_major, best_untracked)) => {
                if best_untracked != untracked {
                    best_untracked
                } else {
                    cand.format_major > best_major
                }
            }
        };
        if replace {
            best = Some((cand.index_oid, cand.format_major, untracked));
        }
    }
    best.map(|(oid, major, _)| (oid, major))
}

/// Validation input for one `connect` declaration (`serving_parent` / `route_parent`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedParentConn {
    pub spec: ConnSpec,
    pub fk_in_index: bool,
    pub fk_type: ColType,
    pub parent_oid: HostRelId,
    pub parent_is_plain_heap: bool,
    pub parent_key_exists: bool,
    pub serving_same_format: Option<HostRelId>,
    pub serving_other_format: Option<(HostRelId, FormatMajor)>,
}

/// Validated parent lock entry sorted deterministically by `(table_oid, index_oid)`
/// (`SiftConnParent` / `sift_conn_parents`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnParentRef {
    pub table_oid: HostRelId,
    pub index_oid: HostRelId,
    pub spec: ConnSpec,
}

/// Validates every connection declared on a child index and returns deduplicated
/// parent references sorted in deadlock-free `(table_oid, index_oid)` order.
pub fn validate_connection_parents(
    child_heap_oid: HostRelId,
    child_major: FormatMajor,
    conns: &[ResolvedParentConn],
) -> Result<Vec<ConnParentRef>, SiftError> {
    let mut out: Vec<ConnParentRef> = Vec::new();
    for c in conns {
        if !c.fk_in_index {
            return Err(SiftError::InvalidParam {
                msg: format!("connect: \"{}\" is not a column of this index", c.spec.fk),
            });
        }
        if !matches!(c.fk_type, ColType::Int2 | ColType::Int4 | ColType::Int8) {
            return Err(SiftError::unsupported(
                format!("connect: column \"{}\" is not an integer", c.spec.fk),
                "The key of a connection is an int2, int4 or int8 column.",
            ));
        }
        if c.parent_oid == child_heap_oid {
            return Err(SiftError::unsupported(
                "connect: the parent table is the table of the index",
                "Name the table that this table joins.",
            ));
        }
        if !c.parent_is_plain_heap {
            return Err(SiftError::unsupported(
                format!("connect: \"{}\" is not a heap table", c.spec.parent_table),
                "The parent is a plain heap table.",
            ));
        }
        if !c.parent_key_exists {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "connect: table \"{}\" has no column \"{}\"",
                    c.spec.parent_table, c.spec.parent_key
                ),
            });
        }
        let Some(pidx) = c.serving_same_format else {
            if let Some((other_oid, other_major)) = c.serving_other_format {
                return Err(SiftError::unsupported(
                    format!(
                        "connect: index {} is in format major {}, and the index that connects to it is built in format major {}",
                        other_oid.0,
                        other_major.as_u16(),
                        child_major.as_u16()
                    ),
                    "REINDEX the parent index, then this one: a connection joins two indexes of one format.",
                ));
            }
            return Err(SiftError::prereq(
                format!(
                    "connect: table \"{}\" has no sift_col index that tracks \"{}\"",
                    c.spec.parent_table, c.spec.parent_key
                ),
                format!(
                    "CREATE INDEX .. ON {} USING sift_col ({}, ...) with track_changes naming {}.",
                    c.spec.parent_table, c.spec.parent_key, c.spec.parent_key
                ),
            ));
        };

        if !out.iter().any(|existing| existing.index_oid == pidx) {
            out.push(ConnParentRef {
                table_oid: c.parent_oid,
                index_oid: pidx,
                spec: c.spec.clone(),
            });
        }
    }
    out.sort_by_key(|p| (p.table_oid, p.index_oid));
    Ok(out)
}

/// Parses a `pg_repack --only-indexes` replacement index name (`index_<oid>`)
/// (`sift_col_repack_index_oid` in `conn_route.c`).
pub fn parse_repack_index_oid(name: &str) -> Option<HostRelId> {
    let digits = name.strip_prefix("index_")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let oid: u32 = digits.parse().ok()?;
    if oid == 0 { None } else { Some(HostRelId(oid)) }
}

/// Adjusts a scope journal read stamp against `snap_xmin` (`sift_scope_journal_read_stamp`).
#[inline]
pub const fn scope_journal_read_stamp(
    is_index: bool,
    major: FormatMajor,
    mut stamp: ConnStamp,
    snap_xmin: u32,
) -> ConnStamp {
    if (!is_index || matches!(major, FormatMajor::F2)) && xid_precedes(snap_xmin, stamp.xmin) {
        stamp.xmin = snap_xmin;
    }
    stamp
}

/// Wraparound-safe 32-bit PostgreSQL `TransactionIdPrecedes`.
pub use sift_abi::xid::xid_precedes;

/// Checks whether a parent index journal covers every heap row change (`sift_jrnl_covers_rows`).
#[allow(clippy::too_many_arguments)]
pub const fn jrnl_covers_rows(
    is_sift_col: bool,
    is_ready: bool,
    is_valid: bool,
    is_live: bool,
    is_partial: bool,
    journal_on: bool,
    major: FormatMajor,
    tracks_ctid: bool,
    key_att_not_null_validated: bool,
) -> bool {
    if !is_sift_col || !is_ready || !is_valid || !is_live || is_partial || !journal_on {
        return false;
    }
    matches!(major, FormatMajor::F2) || tracks_ctid || key_att_not_null_validated
}

// ---------------------------------------------------------------------------
// `track_changes` trigger dispatch & cache (`src/col/am/track.c`)
// ---------------------------------------------------------------------------

/// Trigger granularity (`TRIGGER_FIRED_FOR_ROW` vs `FOR EACH STATEMENT`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum TrackEventKind {
    Row,
    Statement,
}

/// Format target selected for a `sift.col_track_old_rows` trigger invocation.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum TrackDispatchTarget {
    /// Active, live, non-quarantined index served by `FormatMajor`.
    Active(FormatMajor),
    /// Out-of-service / quarantined / dropped index: row triggers route to F2,
    /// statement triggers route to F1 (`track_out_of_service` in `track.c`).
    OutOfService(FormatMajor),
}

impl TrackDispatchTarget {
    #[inline]
    pub const fn major(self) -> FormatMajor {
        match self {
            Self::Active(m) | Self::OutOfService(m) => m,
        }
    }
}

/// Cached state of one `track_changes` trigger (`SiftColTrackEntry`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackCacheEntry {
    pub trigger_oid: HostRelId,
    pub index_oid: HostRelId,
    pub target: Option<FormatMajor>,
    pub generation: u64,
}

/// Generation-invalidated per-backend cache for `sift.col_track_old_rows` (`track.c`).
#[derive(Clone, Debug)]
pub struct TrackTriggerCache {
    generation: u64,
    last_sinval_messages: u64,
    entries: HashMap<HostRelId, TrackCacheEntry>,
}

impl Default for TrackTriggerCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TrackTriggerCache {
    pub fn new() -> Self {
        Self {
            generation: 1,
            last_sinval_messages: 0,
            entries: HashMap::new(),
        }
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Invalidates cached trigger-to-format mappings on relcache inval or subxact abort.
    pub fn invalidate(&mut self) {
        self.generation += 1;
    }

    /// Clears all entries on transaction commit/abort/prepare (`served_end`).
    pub fn on_xact_end(&mut self) {
        self.entries.clear();
    }

    /// Resolves the dispatch target for `trigger_oid`, refreshing its cached entry
    /// whenever `sinval_messages` or `generation` advances.
    ///
    /// `resolve` returns `(index_oid, Option<FormatMajor>)` where `None` indicates
    /// a quarantined index (whose Block 0 must not be read!).
    pub fn resolve_trigger<F>(
        &mut self,
        trigger_oid: HostRelId,
        event: TrackEventKind,
        sinval_messages: u64,
        resolve: F,
    ) -> TrackDispatchTarget
    where
        F: FnOnce(HostRelId) -> (HostRelId, Option<FormatMajor>),
    {
        if self.last_sinval_messages != sinval_messages {
            self.last_sinval_messages = sinval_messages;
            self.generation += 1;
        }
        let cur_gen = self.generation;
        let needs_refresh = self
            .entries
            .get(&trigger_oid)
            .is_none_or(|e| e.generation != cur_gen);
        if needs_refresh {
            let (index_oid, target) = resolve(trigger_oid);
            self.entries.insert(
                trigger_oid,
                TrackCacheEntry {
                    trigger_oid,
                    index_oid,
                    target,
                    generation: cur_gen,
                },
            );
        }
        match self.entries.get(&trigger_oid).and_then(|e| e.target) {
            Some(major) => TrackDispatchTarget::Active(major),
            None => {
                let fallback = match event {
                    TrackEventKind::Row => FormatMajor::F2,
                    TrackEventKind::Statement => FormatMajor::F1,
                };
                TrackDispatchTarget::OutOfService(fallback)
            }
        }
    }
}

/// HOT chain root cache per `(rel_oid, rel_number, blkno, cid)` (`SiftChainRoots`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChainRootMemo {
    rel_oid: HostRelId,
    rel_number: u32,
    blkno: u32,
    cid: u32,
    roots_read: bool,
    roots: Vec<u16>,
}

impl ChainRootMemo {
    pub fn lookup<F>(
        &mut self,
        rel_oid: HostRelId,
        rel_number: u32,
        blkno: u32,
        offset: u16,
        cid: u32,
        load_roots: F,
    ) -> u16
    where
        F: FnOnce() -> Vec<u16>,
    {
        if !self.roots_read
            || self.rel_oid != rel_oid
            || self.rel_number != rel_number
            || self.blkno != blkno
            || self.cid != cid
        {
            self.roots = load_roots();
            self.rel_oid = rel_oid;
            self.rel_number = rel_number;
            self.blkno = blkno;
            self.cid = cid;
            self.roots_read = true;
        }
        if offset == 0 {
            return 0;
        }
        let root = self.roots.get((offset - 1) as usize).copied().unwrap_or(0);
        if root != 0 { root } else { offset }
    }
}

// ---------------------------------------------------------------------------
// `SIFT_SQL_*` inspection & maintenance dispatch (`src/col/am/sql_dispatch.c`)
// ---------------------------------------------------------------------------

/// Classification of the target relation for SQL inspection/maintenance functions.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SqlRelKind {
    SiftColIndex,
    DerivedIndex,
    Bm25Index,
    SiftTable,
    Other,
}

/// Metadata describing the relation passed to a `SIFT_SQL_*` function.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SqlTargetInfo {
    pub relid: HostRelId,
    pub relname: String,
    pub kind: SqlRelKind,
    pub has_storage: bool,
    /// False if conditional lock acquisition failed (e.g. concurrent `REINDEX`).
    pub lock_acquired: bool,
}

/// Routing decision produced by [`plan_sql_dispatch`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SqlDispatchDecision {
    Execute {
        major: FormatMajor,
        acl: SqlAcl,
        diagnostic_scope: bool,
    },
    ReturnNull,
    RejectWrongObjectType {
        msg: String,
    },
}

/// Pure-Rust router for all 17 `SIFT_SQL_*` functions (`src/col/am/sql_dispatch.c`).
pub fn plan_sql_dispatch<F>(
    sql_fn: SiftColSqlFn,
    target: Option<&SqlTargetInfo>,
    peek_major: F,
) -> SqlDispatchDecision
where
    F: FnOnce(HostRelId) -> Option<FormatMajor>,
{
    let Some(info) = target else {
        return SqlDispatchDecision::ReturnNull;
    };
    let acl = sql_fn.required_acl();

    // `sift.col_sections` on a derived index always routes to Format 2.
    if sql_fn == SiftColSqlFn::Sections && info.kind == SqlRelKind::DerivedIndex {
        return SqlDispatchDecision::Execute {
            major: FormatMajor::F2,
            acl,
            diagnostic_scope: true,
        };
    }

    // Stored dispatch (`Choices`, `WorkerHistory`, and `WorkerState` on derived indexes).
    let use_stored = sql_fn.uses_stored_dispatch()
        || (sql_fn == SiftColSqlFn::WorkerState && info.kind == SqlRelKind::DerivedIndex);
    if use_stored {
        if !info.lock_acquired && sql_fn != SiftColSqlFn::Choices {
            return SqlDispatchDecision::ReturnNull;
        }
        if sql_fn == SiftColSqlFn::Choices && info.kind == SqlRelKind::DerivedIndex {
            return SqlDispatchDecision::RejectWrongObjectType {
                msg: format!("\"{}\" is a derived index", info.relname),
            };
        }
        let major = if info.kind != SqlRelKind::Bm25Index && info.has_storage {
            peek_major(info.relid).unwrap_or(FormatMajor::F1)
        } else {
            FormatMajor::F1
        };
        return SqlDispatchDecision::Execute {
            major,
            acl,
            diagnostic_scope: true,
        };
    }

    let major = match info.kind {
        SqlRelKind::DerivedIndex => FormatMajor::F2,
        SqlRelKind::SiftColIndex | SqlRelKind::SiftTable => {
            peek_major(info.relid).unwrap_or(FormatMajor::F1)
        }
        SqlRelKind::Bm25Index | SqlRelKind::Other => FormatMajor::F1,
    };
    SqlDispatchDecision::Execute {
        major,
        acl,
        diagnostic_scope: true,
    }
}
