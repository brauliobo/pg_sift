#![forbid(unsafe_code)]

use std::collections::HashMap;

use sift_col_api::{HostAttrNum, HostRelId};
use sift_f2_tier::policy::TierPolicy;
use sift_host::SiftError;
use sift_table_am::{
    AlterDepCheck, AlterTableCmdIr, CatalogForgetTarget, CatalogIndexEntry, DeferredDerivedQueue,
    ReindexObjectKind, RewriteState, TableAmCapabilities, TableAmRouter, TableFetchHandle,
    TableFormatMajor, TableFormatOps, TableFormatSource, TablePathsRow, TablePathsTriggerEvent,
    TableRefIr, TableScanHandle, TableTarget, TierPolicyBinding, UtilityContext, UtilityStmtIr,
    apply_tier_policy_rebind, new_file_major, plan_tier_policy_rebind, plan_utility,
    resolve_rewrite_source, validate_table_option, validate_table_paths_trigger,
};

#[derive(Debug)]
struct MockTableProvider {
    major: TableFormatMajor,
    new_files: Vec<HostRelId>,
    inserts: Vec<u64>,
    clusters: Vec<(HostRelId, HostRelId)>,
    dropped: Vec<HostRelId>,
    scans: u64,
}

impl MockTableProvider {
    fn new(major: TableFormatMajor) -> Self {
        Self {
            major,
            new_files: Vec::new(),
            inserts: Vec::new(),
            clusters: Vec::new(),
            dropped: Vec::new(),
            scans: 0,
        }
    }
}

impl TableFormatOps for MockTableProvider {
    fn major(&self) -> TableFormatMajor {
        self.major
    }

    fn stages_rows(&self) -> bool {
        matches!(self.major, TableFormatMajor::F2)
    }

    fn scan_begin(&mut self, _target: &TableTarget) -> Result<TableScanHandle, SiftError> {
        self.scans += 1;
        Ok(TableScanHandle {
            major: self.major,
            scan_id: self.scans,
        })
    }

    fn scan_next(&mut self, _scan: TableScanHandle) -> Result<Option<u64>, SiftError> {
        Ok(Some(self.major.as_u16() as u64))
    }

    fn scan_end(&mut self, _scan: TableScanHandle) -> Result<(), SiftError> {
        Ok(())
    }

    fn index_fetch_begin(&mut self, _target: &TableTarget) -> Result<TableFetchHandle, SiftError> {
        Ok(TableFetchHandle {
            major: self.major,
            fetch_id: 1,
        })
    }

    fn index_fetch_tuple(
        &mut self,
        _fetch: TableFetchHandle,
        _tid: u64,
    ) -> Result<bool, SiftError> {
        Ok(true)
    }

    fn index_fetch_end(&mut self, _fetch: TableFetchHandle) -> Result<(), SiftError> {
        Ok(())
    }

    fn tuple_insert(&mut self, _target: &TableTarget, tid: u64) -> Result<(), SiftError> {
        self.inserts.push(tid);
        Ok(())
    }

    fn tuple_delete(&mut self, _target: &TableTarget, _tid: u64) -> Result<bool, SiftError> {
        Ok(true)
    }

    fn tuple_update(
        &mut self,
        _target: &TableTarget,
        _old_tid: u64,
        _new_tid: u64,
    ) -> Result<bool, SiftError> {
        Ok(true)
    }

    fn set_new_filelocator(&mut self, target: &TableTarget) -> Result<(), SiftError> {
        self.new_files.push(target.relid);
        Ok(())
    }

    fn copy_for_cluster(
        &mut self,
        old_table: &TableTarget,
        new_table: &TableTarget,
    ) -> Result<u64, SiftError> {
        self.clusters.push((old_table.relid, new_table.relid));
        Ok(42)
    }

    fn relation_vacuum(&mut self, _target: &TableTarget) -> Result<(), SiftError> {
        Ok(())
    }

    fn paths_changed(&mut self, _target: &TableTarget) -> Result<(), SiftError> {
        Ok(())
    }

    fn dropping(&mut self, relid: HostRelId) {
        self.dropped.push(relid);
    }
}

struct MockTableSource(HashMap<HostRelId, TableFormatMajor>);

impl TableFormatSource for MockTableSource {
    fn peek_block0_major(&self, target: &TableTarget) -> Result<TableFormatMajor, SiftError> {
        self.0
            .get(&target.relid)
            .copied()
            .ok_or_else(|| SiftError::CorruptData {
                msg: "missing table block 0".to_owned(),
                detail: String::new(),
            })
    }
}

#[test]
fn new_file_major_upgrade_and_no_downgrade_invariant() -> Result<(), Box<dyn std::error::Error>> {
    // Exhaustive truth table for `new_file_major(requested, old) = max(requested, old)`.
    assert_eq!(
        new_file_major(TableFormatMajor::F1, None),
        TableFormatMajor::F1
    );
    assert_eq!(
        new_file_major(TableFormatMajor::F2, None),
        TableFormatMajor::F2
    );
    assert_eq!(
        new_file_major(TableFormatMajor::F1, Some(TableFormatMajor::F1)),
        TableFormatMajor::F1
    );
    // F1 -> F2 upgrade succeeds cleanly!
    assert_eq!(
        new_file_major(TableFormatMajor::F2, Some(TableFormatMajor::F1)),
        TableFormatMajor::F2
    );
    // CRITICAL INVARIANT: F2 NEVER downgrades to F1!
    assert_eq!(
        new_file_major(TableFormatMajor::F1, Some(TableFormatMajor::F2)),
        TableFormatMajor::F2
    );
    assert_eq!(
        new_file_major(TableFormatMajor::F2, Some(TableFormatMajor::F2)),
        TableFormatMajor::F2
    );

    // Exercise through TableAmRouter::set_new_filelocator and copy_for_cluster.
    let mut router = TableAmRouter::new(
        MockTableProvider::new(TableFormatMajor::F1),
        MockTableProvider::new(TableFormatMajor::F2),
        TableFormatMajor::F1,
    );
    let old_f2 = TableTarget {
        relid: HostRelId(10),
        cached_major: Some(TableFormatMajor::F2),
    };
    let new_tmp = TableTarget {
        relid: HostRelId(11),
        cached_major: None,
    };
    let chosen = router.set_new_filelocator(&new_tmp, Some(TableFormatMajor::F2))?;
    assert_eq!(chosen, TableFormatMajor::F2);
    assert_eq!(router.f2().new_files, vec![HostRelId(11)]);
    assert!(router.f1().new_files.is_empty());

    let mut src_map = HashMap::new();
    src_map.insert(HostRelId(11), TableFormatMajor::F2);
    let src = MockTableSource(src_map);
    let (cluster_major, copied) = router.copy_for_cluster(&src, &old_f2, &new_tmp)?;
    assert_eq!(cluster_major, TableFormatMajor::F2);
    assert_eq!(copied, 42);

    // Dropping temp vs permanent tables.
    let temp_clean = router.dropping(HostRelId(99), true);
    assert_eq!(
        temp_clean,
        vec![
            CatalogForgetTarget::TableOptionValues,
            CatalogForgetTarget::TablePaths,
            CatalogForgetTarget::TtlPolicies,
        ]
    );
    assert!(router.dropping(HostRelId(100), false).is_empty());
    assert_eq!(router.f1().dropped, vec![HostRelId(99), HostRelId(100)]);
    assert_eq!(router.f2().dropped, vec![HostRelId(99), HostRelId(100)]);

    // PG version capability gating.
    assert!(!TableAmCapabilities::for_pg_version(170_000).supports_bitmap_scan);
    assert!(TableAmCapabilities::for_pg_version(180_000).supports_bitmap_scan);
    assert!(!TableAmCapabilities::for_pg_version(190_000).needs_toast_table);
    Ok(())
}

#[test]
fn table_option_values_and_table_paths_trigger_validation() -> Result<(), Box<dyn std::error::Error>>
{
    validate_table_option(TableFormatMajor::F2, "key_order", "tenant_id, ts DESC")?;
    validate_table_option(TableFormatMajor::F2, "compression", "auto; body=zstd:6")?;
    validate_table_option(TableFormatMajor::F1, "write_buffer_limit", "4096")?;
    assert!(validate_table_option(TableFormatMajor::F1, "col_delta", "true").is_err());
    assert!(validate_table_option(TableFormatMajor::F2, "dead_scale_factor", "2.0").is_err());
    assert!(validate_table_option(TableFormatMajor::F2, "unknown_opt", "1").is_err());

    let old_row = TablePathsRow {
        relid: HostRelId(50),
        attno: HostAttrNum(2),
        spec: "doc.a int8".to_owned(),
    };
    let new_row = TablePathsRow {
        relid: HostRelId(51),
        attno: HostAttrNum(2),
        spec: "doc.a int8, doc.b text".to_owned(),
    };
    let act = validate_table_paths_trigger(
        TablePathsTriggerEvent::Update,
        Some(&old_row),
        Some(&new_row),
        |id| id == HostRelId(50) || id == HostRelId(51),
    )?;
    assert_eq!(act.flush_relids, vec![HostRelId(50), HostRelId(51)]);

    let bad_row = TablePathsRow {
        relid: HostRelId(50),
        attno: HostAttrNum(2),
        spec: ".leading_dot text".to_owned(),
    };
    assert!(
        validate_table_paths_trigger(TablePathsTriggerEvent::Insert, None, Some(&bad_row), |_| {
            true
        },)
        .is_err()
    );
    Ok(())
}

#[test]
fn process_utility_decisions_attach_partition_brin_rewrite_and_discard()
-> Result<(), Box<dyn std::error::Error>> {
    let ctx_no_rmgr = UtilityContext {
        db_has_extension: true,
        wal_level_logical: true,
        rmgr_registered: false,
        maint_available: true,
    };
    let ctx_with_rmgr = UtilityContext {
        rmgr_registered: true,
        ..ctx_no_rmgr
    };

    // ATTACH PARTITION of a published sift_table without preloaded RMGR fails with Unsupported!
    let attach = UtilityStmtIr::AlterTable {
        target: TableRefIr {
            relid: HostRelId(100),
            relname: "events".to_owned(),
            is_sift_table: false,
            has_brin: false,
        },
        include_inheritors: true,
        inheritors: Vec::new(),
        cmds: vec![AlterTableCmdIr::AttachPartition {
            child_relid: HostRelId(101),
            child_name: "events_2026".to_owned(),
            child_is_sift_table: true,
            child_has_brin: false,
            child_is_permanent: true,
            child_is_published: true,
        }],
    };
    assert!(matches!(
        plan_utility(&attach, ctx_no_rmgr),
        Err(SiftError::Unsupported { .. })
    ));
    let ok_plan = plan_utility(&attach, ctx_with_rmgr)?;
    assert_eq!(ok_plan.checked_partitions, vec![HostRelId(101)]);

    // BRIN index creation on sift_table is rejected.
    let brin_create = UtilityStmtIr::CreateIndex {
        table_relid: HostRelId(101),
        table_name: "events_2026".to_owned(),
        access_method: "brin".to_owned(),
        concurrent: false,
        table_is_sift_table: true,
        include_inheritors: false,
        inheritors_have_sift_table: false,
    };
    assert!(matches!(
        plan_utility(&brin_create, ctx_with_rmgr),
        Err(SiftError::Unsupported { .. })
    ));

    // ALTER TABLE inheritance recursion + dependency checks.
    let alter = UtilityStmtIr::AlterTable {
        target: TableRefIr {
            relid: HostRelId(200),
            relname: "parent".to_owned(),
            is_sift_table: true,
            has_brin: false,
        },
        include_inheritors: true,
        inheritors: vec![TableRefIr {
            relid: HostRelId(201),
            relname: "child".to_owned(),
            is_sift_table: true,
            has_brin: false,
        }],
        cmds: vec![
            AlterTableCmdIr::AlterColumnType {
                col: "amount".to_owned(),
            },
            AlterTableCmdIr::DropNotNull {
                col: "tenant_id".to_owned(),
            },
            AlterTableCmdIr::Other, // does NOT recurse!
        ],
    };
    let alter_plan = plan_utility(&alter, ctx_with_rmgr)?;
    assert!(alter_plan.enter_rewriting);
    assert_eq!(alter_plan.ddl_before.len(), 2);
    assert_eq!(alter_plan.ddl_before[0].cmds.len(), 3);
    assert_eq!(alter_plan.ddl_before[1].cmds.len(), 2);
    assert!(alter_plan.ddl_before[1].inherited_only);
    assert!(alter_plan.dep_checks.contains(&AlterDepCheck::ColumnType {
        relid: HostRelId(201),
        col: "amount".to_owned(),
    }));

    // VACUUM FULL / CLUSTER / REPACK / DISCARD ALL.
    let vac = plan_utility(
        &UtilityStmtIr::Vacuum {
            full: true,
            parallel: 4,
        },
        ctx_with_rmgr,
    )?;
    assert!(vac.enter_rewriting && vac.enter_vacuum_full && vac.defer_derived);
    assert_eq!(vac.vacuum_parallel_workers, 4);

    let disc_all = plan_utility(&UtilityStmtIr::Discard { all: true }, ctx_with_rmgr)?;
    assert!(disc_all.discard_all_caches);
    let disc_plans = plan_utility(&UtilityStmtIr::Discard { all: false }, ctx_with_rmgr)?;
    assert!(!disc_plans.discard_all_caches);

    // `sift_tbl_rewrite_source` exact parsing and namespace/AM validation.
    let mut rw = RewriteState::default();
    assert!(
        resolve_rewrite_source(rw.is_rewriting(), "pg_temp_500", 2200, |_| {
            Some((2200, true))
        })
        .is_none()
    );
    rw.enter(true, false);
    assert_eq!(
        resolve_rewrite_source(rw.is_rewriting(), "pg_temp_500", 2200, |oid| {
            assert_eq!(oid, HostRelId(500));
            Some((2200, true))
        }),
        Some(HostRelId(500))
    );
    // Rejects leading-zero alias, wrong namespace, or non-sift_table.
    assert!(resolve_rewrite_source(true, "pg_temp_0500", 2200, |_| Some((2200, true))).is_none());
    assert!(resolve_rewrite_source(true, "pg_temp_500", 2200, |_| Some((9999, true))).is_none());
    assert!(resolve_rewrite_source(true, "pg_temp_500", 2200, |_| Some((2200, false))).is_none());
    rw.leave(true, false);
    assert!(!rw.is_rewriting());
    Ok(())
}

#[test]
fn reindex_concurrently_rebinds_tier_policies_and_defers_derived()
-> Result<(), Box<dyn std::error::Error>> {
    let ctx = UtilityContext {
        db_has_extension: true,
        wal_level_logical: false,
        rmgr_registered: true,
        maint_available: true,
    };
    let plan = plan_utility(
        &UtilityStmtIr::Reindex {
            kind: ReindexObjectKind::Table,
            concurrently: true,
        },
        ctx,
    )?;
    assert!(plan.begin_index_retirement);
    assert!(plan.rebind_tier_policies);
    assert!(plan.wake_reindex);
    assert!(plan.defer_derived);

    let before = vec![
        TierPolicyBinding {
            policy_id: 1,
            relid: HostRelId(3001),
            table_oid: HostRelId(2000),
            namespace_oid: 2200,
            index_name: "idx_events_col".to_owned(),
        },
        TierPolicyBinding {
            policy_id: 2,
            relid: HostRelId(3002),
            table_oid: HostRelId(2000),
            namespace_oid: 2200,
            index_name: "idx_untouched".to_owned(),
        },
    ];
    let after_catalog = vec![
        // OID 3001 was replaced by OID 4001 with same name, namespace, and table.
        CatalogIndexEntry {
            relid: HostRelId(4001),
            table_oid: HostRelId(2000),
            namespace_oid: 2200,
            index_name: "idx_events_col".to_owned(),
            is_index: true,
        },
        // OID 3002 still exists untouched.
        CatalogIndexEntry {
            relid: HostRelId(3002),
            table_oid: HostRelId(2000),
            namespace_oid: 2200,
            index_name: "idx_untouched".to_owned(),
            is_index: true,
        },
    ];

    let actions = plan_tier_policy_rebind(&before, &after_catalog);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].old_relid, HostRelId(3001));
    assert_eq!(actions[0].new_relid, HostRelId(4001));

    let mut rows = vec![
        (
            HostRelId(3001),
            TierPolicy {
                policy_id: 1,
                uri: "s3://cold/events".to_owned(),
                endpoint: None,
                move_after_us: 86_400_000_000,
                warm_after_us: None,
                min_part_bytes: 0,
                cache_mb: 256,
                scope_id: 0xDEAD_BEEF,
                db_oid: 16384,
            },
        ),
        (
            HostRelId(3002),
            TierPolicy {
                policy_id: 2,
                uri: "file:///var/cold".to_owned(),
                endpoint: None,
                move_after_us: 86_400_000_000,
                warm_after_us: None,
                min_part_bytes: 0,
                cache_mb: 128,
                scope_id: 0xCAFE_BABE,
                db_oid: 16384,
            },
        ),
    ];
    let updated = apply_tier_policy_rebind(&mut rows, &actions);
    assert_eq!(updated, 1);
    assert_eq!(rows[0].0, HostRelId(4001));
    assert_eq!(rows[0].1.scope_id, 0xDEAD_BEEF);
    assert_eq!(rows[1].0, HostRelId(3002));

    // Deferred derived queue deduplicates and resets cleanly.
    let mut q = DeferredDerivedQueue::default();
    assert!(q.begin());
    assert!(!q.begin());
    assert!(q.defer(HostRelId(77)));
    assert!(q.defer(HostRelId(77)));
    assert!(q.defer(HostRelId(78)));
    assert_eq!(q.finish(), vec![HostRelId(77), HostRelId(78)]);
    assert!(!q.defer(HostRelId(79)));
    Ok(())
}
