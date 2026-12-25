#![forbid(unsafe_code)]

//! Pure-Rust `ProcessUtility` planner & validator (`ALTER TABLE`, `SET SCHEMA`,
//! `ATTACH PARTITION`, `VACUUM FULL`/`CLUSTER`/`REPACK`, `DISCARD ALL`,
//! `sift_tbl_rewrite_source`, and `REINDEX CONCURRENTLY` rebind of
//! `sift.tier_policies`) mirroring `src/table/utility.c` and `src/table/utility/*`.

use sift_col_api::HostRelId;
use sift_f2_tier::policy::TierPolicy;
use sift_host::SiftError;

use crate::wal::check_publication_decode;

/// Subcommand inside an `ALTER TABLE` statement (`AlterTableCmd`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AlterTableCmdIr {
    AddColumn {
        col: String,
    },
    DropColumn {
        col: String,
    },
    AlterColumnType {
        col: String,
    },
    DropNotNull {
        col: String,
    },
    DropConstraint {
        conname: String,
        notnull_attno: Option<i16>,
    },
    SetAccessMethod {
        am_name: String,
    },
    AttachPartition {
        child_relid: HostRelId,
        child_name: String,
        child_is_sift_table: bool,
        child_has_brin: bool,
        child_is_permanent: bool,
        child_is_published: bool,
    },
    SetRelOptions {
        names: Vec<(String, Option<String>)>,
    },
    ResetRelOptions {
        names: Vec<String>,
    },
    Other,
}

impl AlterTableCmdIr {
    /// Returns true for `ALTER TABLE` subcommands PostgreSQL recurses to inheritors
    /// (`cmd_recurses` in `src/table/utility.c`).
    #[inline]
    pub const fn recurses_to_inheritors(&self) -> bool {
        matches!(
            self,
            Self::AddColumn { .. }
                | Self::DropColumn { .. }
                | Self::AlterColumnType { .. }
                | Self::DropNotNull { .. }
                | Self::DropConstraint { .. }
        )
    }
}

/// Target object kind for `REINDEX`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ReindexObjectKind {
    Index,
    Table,
    Schema,
    System,
    Database,
}

/// Target table metadata for `ALTER TABLE` / `SET SCHEMA`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableRefIr {
    pub relid: HostRelId,
    pub relname: String,
    pub is_sift_table: bool,
    pub has_brin: bool,
}

/// Pure-Rust IR of a utility statement entering `ProcessUtility_hook`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UtilityStmtIr {
    AlterTable {
        target: TableRefIr,
        include_inheritors: bool,
        inheritors: Vec<TableRefIr>,
        cmds: Vec<AlterTableCmdIr>,
    },
    AlterObjectSchema {
        target: TableRefIr,
    },
    CreateTable {
        relid: HostRelId,
        relname: String,
        is_partition: bool,
        is_sift_table: bool,
        has_brin: bool,
        is_permanent: bool,
        is_published: bool,
    },
    CreateIndex {
        table_relid: HostRelId,
        table_name: String,
        access_method: String,
        concurrent: bool,
        table_is_sift_table: bool,
        include_inheritors: bool,
        inheritors_have_sift_table: bool,
    },
    Vacuum {
        full: bool,
        parallel: i32,
    },
    Cluster,
    Repack,
    Truncate,
    Discard {
        all: bool,
    },
    Reindex {
        kind: ReindexObjectKind,
        concurrently: bool,
    },
    DropIndex {
        concurrent: bool,
        cascade: bool,
        index_oids: Vec<HostRelId>,
    },
    Other,
}

impl UtilityStmtIr {
    /// Returns true if the statement copies tables into new temporary heaps
    /// (`rewrites_tables` in `src/table/utility.c`).
    #[inline]
    pub const fn rewrites_tables(&self) -> bool {
        matches!(
            self,
            Self::AlterTable { .. } | Self::Vacuum { .. } | Self::Cluster | Self::Repack
        )
    }

    /// Returns true if the statement rebuilds table storage and should defer
    /// derived index refreshes until completion (`table_rebuild_stmt`).
    #[inline]
    pub const fn is_table_rebuild(&self) -> bool {
        match self {
            Self::Truncate | Self::Cluster | Self::Repack => true,
            Self::Vacuum { full, .. } => *full,
            Self::Reindex { kind, .. } => !matches!(kind, ReindexObjectKind::Index),
            _ => false,
        }
    }

    /// True if `ProcessUtility` hook inspects this statement (`tbl_utility` switch).
    #[inline]
    pub const fn is_hooked_utility(&self) -> bool {
        !matches!(self, Self::Other)
    }
}

/// Environment context supplied to [`plan_utility`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct UtilityContext {
    pub db_has_extension: bool,
    pub wal_level_logical: bool,
    pub rmgr_registered: bool,
    pub maint_available: bool,
}

/// Per-table DDL hook invocation target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DdlHookTarget {
    pub relid: HostRelId,
    pub inherited_only: bool,
    pub cmds: Vec<AlterTableCmdIr>,
}

/// Dependency check item for `ALTER TABLE` (`sift_check_alter_table_deps`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AlterDepCheck {
    ColumnType { relid: HostRelId, col: String },
    DropNotNull { relid: HostRelId, col: String },
    DropNotNullConstraint { relid: HostRelId, attno: i16 },
}

/// Complete pre/during/post execution plan produced by [`plan_utility`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UtilityPlan {
    pub ddl_before: Vec<DdlHookTarget>,
    pub ddl_after: Vec<DdlHookTarget>,
    pub dep_checks: Vec<AlterDepCheck>,
    pub enter_rewriting: bool,
    pub enter_vacuum_full: bool,
    pub vacuum_parallel_workers: i32,
    pub begin_index_retirement: bool,
    pub wake_reindex: bool,
    pub defer_derived: bool,
    pub rebind_tier_policies: bool,
    pub discard_all_caches: bool,
    pub checked_partitions: Vec<HostRelId>,
}

/// Pure-Rust `ProcessUtility` planner & validator (`tbl_utility_run` in `src/table/utility.c`).
pub fn plan_utility(stmt: &UtilityStmtIr, ctx: UtilityContext) -> Result<UtilityPlan, SiftError> {
    let mut plan = UtilityPlan {
        enter_rewriting: stmt.rewrites_tables(),
        ..UtilityPlan::default()
    };

    match stmt {
        UtilityStmtIr::CreateIndex {
            table_name,
            access_method,
            table_is_sift_table,
            include_inheritors,
            inheritors_have_sift_table,
            ..
        } => {
            if ctx.db_has_extension
                && access_method.eq_ignore_ascii_case("brin")
                && (*table_is_sift_table || (*include_inheritors && *inheritors_have_sift_table))
            {
                return Err(SiftError::unsupported(
                    format!("BRIN indexes are not supported on sift_table \"{table_name}\""),
                    "Use a B-tree index instead; sift_table keeps per-granule min/max zones.",
                ));
            }
        }
        UtilityStmtIr::CreateTable {
            relid,
            relname,
            is_partition,
            is_sift_table,
            has_brin,
            is_permanent,
            is_published,
        } => {
            if *is_partition && *is_sift_table {
                validate_partition_sift_table(
                    relname,
                    *has_brin,
                    *is_permanent,
                    *is_published,
                    ctx,
                )?;
                plan.checked_partitions.push(*relid);
            }
        }
        UtilityStmtIr::AlterTable {
            target,
            include_inheritors,
            inheritors,
            cmds,
        } => {
            if ctx.db_has_extension {
                for cmd in cmds {
                    if let AlterTableCmdIr::SetAccessMethod { am_name } = cmd
                        && am_name == "sift_table"
                        && target.has_brin
                    {
                        return Err(SiftError::unsupported(
                            format!(
                                "cannot set access method of table \"{}\" to sift_table while it has a BRIN index",
                                target.relname
                            ),
                            "Drop the BRIN index first, or keep the table on heap.",
                        ));
                    }
                    if let AlterTableCmdIr::AttachPartition {
                        child_relid,
                        child_name,
                        child_is_sift_table,
                        child_has_brin,
                        child_is_permanent,
                        child_is_published,
                    } = cmd
                        && *child_is_sift_table
                    {
                        validate_partition_sift_table(
                            child_name,
                            *child_has_brin,
                            *child_is_permanent,
                            *child_is_published,
                            ctx,
                        )?;
                        plan.checked_partitions.push(*child_relid);
                    }
                }
            }

            // Collect dependency checks across target (+ inheritors if not ONLY).
            let mut dep_relids = vec![target.relid];
            if *include_inheritors {
                for inh in inheritors {
                    if !dep_relids.contains(&inh.relid) {
                        dep_relids.push(inh.relid);
                    }
                }
            }
            for &relid in &dep_relids {
                for cmd in cmds {
                    match cmd {
                        AlterTableCmdIr::AlterColumnType { col } => {
                            plan.dep_checks.push(AlterDepCheck::ColumnType {
                                relid,
                                col: col.clone(),
                            });
                        }
                        AlterTableCmdIr::DropNotNull { col } => {
                            plan.dep_checks.push(AlterDepCheck::DropNotNull {
                                relid,
                                col: col.clone(),
                            });
                        }
                        AlterTableCmdIr::DropConstraint {
                            notnull_attno: Some(attno),
                            ..
                        } => {
                            plan.dep_checks.push(AlterDepCheck::DropNotNullConstraint {
                                relid,
                                attno: *attno,
                            });
                        }
                        _ => {}
                    }
                }
            }

            // Build `ddl_before` and `ddl_after` targets for every affected `sift_table`.
            let inherited_cmds: Vec<AlterTableCmdIr> = cmds
                .iter()
                .filter(|c| c.recurses_to_inheritors())
                .cloned()
                .collect();
            if target.is_sift_table {
                let hook = DdlHookTarget {
                    relid: target.relid,
                    inherited_only: false,
                    cmds: cmds.clone(),
                };
                plan.ddl_before.push(hook.clone());
                plan.ddl_after.push(hook);
            }
            if *include_inheritors && !inherited_cmds.is_empty() {
                for inh in inheritors {
                    if inh.is_sift_table && inh.relid != target.relid {
                        let hook = DdlHookTarget {
                            relid: inh.relid,
                            inherited_only: true,
                            cmds: inherited_cmds.clone(),
                        };
                        plan.ddl_before.push(hook.clone());
                        plan.ddl_after.push(hook);
                    }
                }
            }
        }
        UtilityStmtIr::AlterObjectSchema { target } => {
            if target.is_sift_table {
                plan.ddl_after.push(DdlHookTarget {
                    relid: target.relid,
                    inherited_only: false,
                    cmds: Vec::new(),
                });
            }
        }
        UtilityStmtIr::Vacuum { full, parallel } => {
            plan.enter_vacuum_full = *full;
            plan.vacuum_parallel_workers = (*parallel).max(0);
            plan.defer_derived = *full && ctx.db_has_extension;
        }
        UtilityStmtIr::Cluster | UtilityStmtIr::Repack | UtilityStmtIr::Truncate => {
            plan.defer_derived = ctx.db_has_extension;
        }
        UtilityStmtIr::Discard { all } => {
            plan.discard_all_caches = *all;
        }
        UtilityStmtIr::Reindex { kind, concurrently } => {
            plan.begin_index_retirement = *concurrently;
            plan.rebind_tier_policies = *concurrently;
            plan.wake_reindex = *concurrently && ctx.db_has_extension && ctx.maint_available;
            plan.defer_derived = *kind != ReindexObjectKind::Index && ctx.db_has_extension;
        }
        UtilityStmtIr::DropIndex { concurrent, .. } => {
            plan.begin_index_retirement = *concurrent;
        }
        UtilityStmtIr::Other => {}
    }

    Ok(plan)
}

fn validate_partition_sift_table(
    relname: &str,
    has_brin: bool,
    is_permanent: bool,
    is_published: bool,
    ctx: UtilityContext,
) -> Result<(), SiftError> {
    if has_brin {
        return Err(SiftError::unsupported(
            format!("BRIN indexes are not supported on sift_table \"{relname}\""),
            "Drop the BRIN index from the partitioned table or use a B-tree index.",
        ));
    }
    let _ = check_publication_decode(
        relname,
        ctx.wal_level_logical,
        is_permanent,
        is_published,
        false,
        ctx.rmgr_registered,
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// `sift_tbl_rewrite_source` & rewrite nesting tracker (`table/utility.c`)
// ---------------------------------------------------------------------------

/// Nestable tracker for active table-rewriting utility commands (`rewriting`, `vacuum_full_rewrite`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RewriteState {
    rewrite_depth: u32,
    vacuum_full_depth: u32,
}

impl RewriteState {
    #[inline]
    pub const fn is_rewriting(&self) -> bool {
        self.rewrite_depth > 0
    }

    #[inline]
    pub const fn is_vacuum_full(&self) -> bool {
        self.vacuum_full_depth > 0
    }

    pub fn enter(&mut self, rewrites: bool, vacuum_full: bool) {
        if rewrites {
            self.rewrite_depth = self.rewrite_depth.saturating_add(1);
        }
        if vacuum_full {
            self.vacuum_full_depth = self.vacuum_full_depth.saturating_add(1);
        }
    }

    pub fn leave(&mut self, rewrites: bool, vacuum_full: bool) {
        if rewrites {
            self.rewrite_depth = self.rewrite_depth.saturating_sub(1);
        }
        if vacuum_full {
            self.vacuum_full_depth = self.vacuum_full_depth.saturating_sub(1);
        }
    }
}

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

/// Pre-reindex snapshot of an index referenced by `sift.tier_policies` (`Rebuilt` in `rebind.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierPolicyBinding {
    pub policy_id: u32,
    pub relid: HostRelId,
    pub table_oid: HostRelId,
    pub namespace_oid: u32,
    pub index_name: String,
}

/// Post-reindex `pg_class` / `pg_index` catalog entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogIndexEntry {
    pub relid: HostRelId,
    pub table_oid: HostRelId,
    pub namespace_oid: u32,
    pub index_name: String,
    pub is_index: bool,
}

/// Planned `UPDATE sift.tier_policies SET relid = new_relid WHERE relid = old_relid`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TierPolicyRebindAction {
    pub policy_id: u32,
    pub old_relid: HostRelId,
    pub new_relid: HostRelId,
}

/// Computes `sift.tier_policies` OID rebinds after `REINDEX CONCURRENTLY`
/// (`sift_tbl_rebind_rebuilt` + `rebuilt_as` in `src/table/utility/rebind.c`).
///
/// An index is rebound ONLY if its old OID is no longer present in `after_catalog`
/// AND a replacement index on the exact same `(namespace_oid, index_name, table_oid)`
/// now exists.
pub fn plan_tier_policy_rebind(
    before: &[TierPolicyBinding],
    after_catalog: &[CatalogIndexEntry],
) -> Vec<TierPolicyRebindAction> {
    let mut actions = Vec::new();
    for b in before {
        let old_still_exists = after_catalog.iter().any(|e| e.relid == b.relid);
        if old_still_exists {
            continue;
        }
        let replacement = after_catalog.iter().find(|e| {
            e.is_index
                && e.namespace_oid == b.namespace_oid
                && e.index_name == b.index_name
                && e.table_oid == b.table_oid
        });
        if let Some(rep) = replacement {
            actions.push(TierPolicyRebindAction {
                policy_id: b.policy_id,
                old_relid: b.relid,
                new_relid: rep.relid,
            });
        }
    }
    actions
}

/// Applies planned rebind actions to an in-memory `sift.tier_policies` table of
/// `(relid, TierPolicy)` rows, preserving each policy's `scope_id`, `uri`, and thresholds.
pub fn apply_tier_policy_rebind(
    rows: &mut [(HostRelId, TierPolicy)],
    actions: &[TierPolicyRebindAction],
) -> usize {
    let mut updated = 0usize;
    for action in actions {
        for (relid, policy) in rows.iter_mut() {
            if *relid == action.old_relid && policy.policy_id == action.policy_id {
                *relid = action.new_relid;
                updated += 1;
            }
        }
    }
    updated
}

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
