#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::HashMap;

use sift_col_am::{
    AmCapabilities, BuildRoutingContext, ChainRootMemo, ColAmRouter, ColFormatOps, CompareType,
    CostEstimate, CostRequest, FormatMajor, IndexBuildStats, IndexFormatSource, IndexTarget,
    ParentIndexCandidate, ResolvedParentConn, SiftColSqlFn, SqlAcl, SqlDispatchDecision,
    SqlRelKind, SqlTargetInfo, TrackDispatchTarget, TrackEventKind, TrackTriggerCache, VacuumStats,
    format1_only, offers_order, parse_repack_index_oid, plan_sql_dispatch,
    scope_journal_read_stamp, select_serving_index, translate_cmptype, translate_strategy,
    validate_connection_parents,
};
use sift_col_api::{ColType, ConnSpec, ConnStamp, HostAttrNum, HostRelId};
use sift_host::SiftError;
use sift_quarantine::QuarKey;

#[derive(Debug)]
struct MockProvider {
    major: FormatMajor,
    first_phase: i64,
    builds: usize,
    empty_builds: usize,
    inserts: Vec<u64>,
    bulk_deletes: usize,
    vacuum_cleanups: usize,
    scans_opened: usize,
    flushed: usize,
    sql_calls: Vec<SiftColSqlFn>,
}

impl MockProvider {
    fn new(major: FormatMajor, first_phase: i64) -> Self {
        Self {
            major,
            first_phase,
            builds: 0,
            empty_builds: 0,
            inserts: Vec::new(),
            bulk_deletes: 0,
            vacuum_cleanups: 0,
            scans_opened: 0,
            flushed: 0,
            sql_calls: Vec::new(),
        }
    }
}

impl ColFormatOps for MockProvider {
    fn major(&self) -> FormatMajor {
        self.major
    }

    fn first_build_phase(&self) -> i64 {
        self.first_phase
    }

    fn build(
        &mut self,
        _target: &IndexTarget,
        _concurrent: bool,
    ) -> Result<IndexBuildStats, SiftError> {
        self.builds += 1;
        Ok(IndexBuildStats {
            heap_tuples: 100.0,
            index_tuples: 100.0,
            format_major: self.major,
        })
    }

    fn build_empty(&mut self, _target: &IndexTarget) -> Result<(), SiftError> {
        self.empty_builds += 1;
        Ok(())
    }

    fn build_phase_name(&self, phase: i64) -> &'static str {
        match (self.major, phase) {
            (FormatMajor::F1, 1) => "f1 scanning heap",
            (FormatMajor::F2, 10) => "f2 writing parts",
            _ => "other",
        }
    }

    fn insert(&mut self, _target: &IndexTarget, tid: u64) -> Result<bool, SiftError> {
        self.inserts.push(tid);
        Ok(true)
    }

    fn bulk_delete(
        &mut self,
        _target: &IndexTarget,
        stats: Option<VacuumStats>,
    ) -> Result<VacuumStats, SiftError> {
        self.bulk_deletes += 1;
        Ok(stats.unwrap_or_default())
    }

    fn vacuum_cleanup(
        &mut self,
        _target: &IndexTarget,
        stats: Option<VacuumStats>,
    ) -> Result<VacuumStats, SiftError> {
        self.vacuum_cleanups += 1;
        Ok(stats.unwrap_or_default())
    }

    fn cost_estimate(&self, _target: &IndexTarget, req: &CostRequest) -> CostEstimate {
        CostEstimate {
            startup: 1.0,
            total: 10.0 * req.loop_count,
            selectivity: 0.1,
            correlation: 0.75,
            pages: f64::from(req.index_pages),
            quarantined: false,
        }
    }

    fn begin_scan(
        &mut self,
        _target: &IndexTarget,
        _nkeys: usize,
        _norderbys: usize,
    ) -> Result<sift_col_am::ScanHandle, SiftError> {
        self.scans_opened += 1;
        Ok(sift_col_am::ScanHandle {
            major: self.major,
            scan_id: self.scans_opened as u64,
        })
    }

    fn rescan(
        &mut self,
        _scan: sift_col_am::ScanHandle,
        _nkeys: usize,
        _norderbys: usize,
    ) -> Result<(), SiftError> {
        Ok(())
    }

    fn get_bitmap(&mut self, _scan: sift_col_am::ScanHandle) -> Result<i64, SiftError> {
        Ok(match self.major {
            FormatMajor::F1 => 11,
            FormatMajor::F2 => 22,
        })
    }

    fn get_tuple(
        &mut self,
        _scan: sift_col_am::ScanHandle,
        _forward: bool,
    ) -> Result<Option<u64>, SiftError> {
        Ok(Some(self.major.as_u16() as u64))
    }

    fn end_scan(&mut self, _scan: sift_col_am::ScanHandle) -> Result<(), SiftError> {
        Ok(())
    }

    fn can_return(&self, _target: &IndexTarget, _attno: i16) -> bool {
        matches!(self.major, FormatMajor::F2)
    }

    fn flush_held(&mut self) {
        self.flushed += 1;
    }

    fn sql_dispatch(
        &mut self,
        _target: &IndexTarget,
        sql_fn: SiftColSqlFn,
    ) -> Result<String, SiftError> {
        self.sql_calls.push(sql_fn);
        Ok(format!("{}:{:?}", self.major.name(), sql_fn))
    }
}

struct CountingSource {
    quarantined: HashMap<QuarKey, bool>,
    majors: HashMap<QuarKey, FormatMajor>,
    block0_reads: Cell<usize>,
}

impl CountingSource {
    fn new() -> Self {
        Self {
            quarantined: HashMap::new(),
            majors: HashMap::new(),
            block0_reads: Cell::new(0),
        }
    }
}

impl IndexFormatSource for CountingSource {
    fn is_quarantined(&self, target: &IndexTarget) -> bool {
        self.quarantined
            .get(&target.file_key)
            .copied()
            .unwrap_or(false)
    }

    fn peek_block0_major(&self, target: &IndexTarget) -> Result<FormatMajor, SiftError> {
        self.block0_reads.set(self.block0_reads.get() + 1);
        self.majors
            .get(&target.file_key)
            .copied()
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "missing block 0".to_owned(),
                detail: String::new(),
            })
    }
}

fn target(oid: u32, relnum: u32, cached: Option<FormatMajor>) -> IndexTarget {
    IndexTarget {
        index_oid: HostRelId(oid),
        heap_oid: HostRelId(oid + 1000),
        file_key: QuarKey::new(16384, 1663, relnum),
        cached_major: cached,
    }
}

#[test]
fn format_routing_f1_vs_f2_and_phase_names() -> Result<(), Box<dyn std::error::Error>> {
    let mut router = ColAmRouter::new(
        MockProvider::new(FormatMajor::F1, 1),
        MockProvider::new(FormatMajor::F2, 10),
        FormatMajor::F2,
    );
    let mut src = CountingSource::new();
    let t1 = target(101, 501, None);
    let t2 = target(102, 502, None);
    src.majors.insert(t1.file_key, FormatMajor::F1);
    src.majors.insert(t2.file_key, FormatMajor::F2);

    assert!(router.insert(&src, &t1, 0x1001)?);
    assert!(router.insert(&src, &t2, 0x2002)?);
    assert_eq!(router.f1().inserts, vec![0x1001]);
    assert_eq!(router.f2().inserts, vec![0x2002]);
    assert_eq!(src.block0_reads.get(), 2);

    let s1 = router.begin_scan(&src, &t1, 1, 0)?;
    let s2 = router.begin_scan(&src, &t2, 1, 0)?;
    assert_eq!(router.get_bitmap(s1)?, 11);
    assert_eq!(router.get_bitmap(s2)?, 22);
    assert_eq!(router.get_tuple(s1, true)?, Some(1));
    assert_eq!(router.get_tuple(s2, true)?, Some(2));
    router.end_scan(s1)?;
    router.end_scan(s2)?;

    // Unordered cost estimate zeroes correlation; ordered keeps provider correlation.
    let unordered = router.cost_estimate(
        &src,
        &t2,
        &CostRequest {
            index_pages: 50,
            loop_count: 1.0,
            has_pathkeys: false,
        },
    )?;
    assert_eq!(unordered.correlation, 0.0);
    let ordered = router.cost_estimate(
        &src,
        &t2,
        &CostRequest {
            index_pages: 50,
            loop_count: 1.0,
            has_pathkeys: true,
        },
    )?;
    assert_eq!(ordered.correlation, 0.75);

    assert_eq!(router.build_phase_name(1)?, "f1 scanning heap");
    assert_eq!(router.build_phase_name(10)?, "f2 writing parts");
    assert!(router.build_phase_name(0).is_err());

    router.flush_held();
    assert_eq!(router.f1().flushed, 1);
    assert_eq!(router.f2().flushed, 1);

    assert!(matches!(
        FormatMajor::from_u16(99),
        Err(SiftError::Unsupported { .. })
    ));
    Ok(())
}

#[test]
fn quarantine_short_circuits_before_block0_read() -> Result<(), Box<dyn std::error::Error>> {
    let mut router = ColAmRouter::new(
        MockProvider::new(FormatMajor::F1, 1),
        MockProvider::new(FormatMajor::F2, 10),
        FormatMajor::F2,
    );
    let mut src = CountingSource::new();
    let q = target(201, 601, None);
    src.quarantined.insert(q.file_key, true);
    // Deliberately omit `q.file_key` from `src.majors`: any Block 0 read would also fail!

    assert!(!router.insert(&src, &q, 42)?);
    let bd = router.bulk_delete(&src, &q, None)?;
    assert!(bd.skipped_quarantine);
    let vc = router.vacuum_cleanup(&src, &q, None)?;
    assert!(vc.skipped_quarantine);
    let cost = router.cost_estimate(
        &src,
        &q,
        &CostRequest {
            index_pages: 20,
            loop_count: 1.0,
            has_pathkeys: true,
        },
    )?;
    assert!(cost.quarantined);
    assert!(cost.total >= 1.0e10);
    assert!(!router.can_return(&src, &q, 1)?);
    assert!(matches!(
        router.begin_scan(&src, &q, 1, 0),
        Err(SiftError::Serialization { .. })
    ));

    // Hard invariant: ZERO Block 0 reads occurred across all 6 operations!
    assert_eq!(src.block0_reads.get(), 0);
    assert!(router.f1().inserts.is_empty());
    assert!(router.f2().inserts.is_empty());
    Ok(())
}

#[test]
fn format1_only_auto_routing_and_pg18_compare_translation() -> Result<(), Box<dyn std::error::Error>>
{
    let mut router = ColAmRouter::new(
        MockProvider::new(FormatMajor::F1, 1),
        MockProvider::new(FormatMajor::F2, 10),
        FormatMajor::F2,
    );
    let t = target(301, 701, None);

    // Default build -> F2.
    let st_f2 = router.build(&t, &BuildRoutingContext::default())?;
    assert_eq!(st_f2.format_major, FormatMajor::F2);

    // Scope journal -> auto-routed to F1, and stack is cleanly popped afterwards.
    let scope_ctx = BuildRoutingContext {
        is_scope_journal: true,
        ..BuildRoutingContext::default()
    };
    assert!(format1_only(&scope_ctx));
    let st_f1 = router.build(&t, &scope_ctx)?;
    assert_eq!(st_f1.format_major, FormatMajor::F1);
    assert_eq!(router.build_major(), FormatMajor::F2);

    // F1 parent / child / scope user also force F1.
    assert!(format1_only(&BuildRoutingContext {
        has_f1_parent: true,
        ..BuildRoutingContext::default()
    }));
    assert!(format1_only(&BuildRoutingContext {
        has_f1_child: true,
        ..BuildRoutingContext::default()
    }));
    assert!(format1_only(&BuildRoutingContext {
        has_f1_scope_users: true,
        ..BuildRoutingContext::default()
    }));

    // PG18+ compare-type / strategy round-trip.
    for strat in 1u16..=5u16 {
        let ct = translate_strategy(strat);
        assert_ne!(ct, CompareType::Invalid);
        assert_eq!(translate_cmptype(ct), Some(strat));
    }
    assert_eq!(translate_strategy(0), CompareType::Invalid);
    assert_eq!(translate_strategy(6), CompareType::Invalid);
    assert_eq!(translate_cmptype(CompareType::Invalid), None);

    assert!(!offers_order(true, true));
    assert!(!offers_order(false, false));
    assert!(offers_order(false, true));
    let caps = AmCapabilities::for_handler(false, true);
    assert!(caps.amcanorder && caps.amconsistentordering && !caps.amcanbackward);
    Ok(())
}

#[test]
fn connection_routing_track_cache_and_sql_dispatch() -> Result<(), Box<dyn std::error::Error>> {
    let key = HostAttrNum(1);
    let cands = vec![
        ParentIndexCandidate {
            index_oid: HostRelId(50),
            format_major: FormatMajor::F2,
            is_sift_col: true,
            is_ready: true,
            is_valid: true,
            is_quarantined: true, // skipped!
            track_changes: "id".to_owned(),
            tracked_heap_attno: Some(key),
            covers_key_column: true,
            parent_track_deaf: false,
            f2_journal_id_ok: true,
            accepts_auto_key: true,
        },
        ParentIndexCandidate {
            index_oid: HostRelId(60),
            format_major: FormatMajor::F1,
            is_sift_col: true,
            is_ready: true,
            is_valid: true,
            is_quarantined: false,
            track_changes: "id".to_owned(),
            tracked_heap_attno: Some(key),
            covers_key_column: true,
            parent_track_deaf: false,
            f2_journal_id_ok: true,
            accepts_auto_key: false,
        },
        ParentIndexCandidate {
            index_oid: HostRelId(70),
            format_major: FormatMajor::F2,
            is_sift_col: true,
            is_ready: true,
            is_valid: true,
            is_quarantined: false,
            track_changes: "auto".to_owned(),
            tracked_heap_attno: None,
            covers_key_column: true,
            parent_track_deaf: false,
            f2_journal_id_ok: true,
            accepts_auto_key: true,
        },
    ];
    // Any major prefers F2 over F1.
    assert_eq!(
        select_serving_index(&cands, key, None),
        Some((HostRelId(70), FormatMajor::F2))
    );
    // Asking explicitly for F1 picks OID 60.
    assert_eq!(
        select_serving_index(&cands, key, Some(FormatMajor::F1)),
        Some((HostRelId(60), FormatMajor::F1))
    );

    // Cross-format mismatch is rejected.
    let bad_conn = ResolvedParentConn {
        spec: ConnSpec {
            fk: "parent_id".to_owned(),
            parent_schema: None,
            parent_table: "parents".to_owned(),
            parent_key: "id".to_owned(),
        },
        fk_in_index: true,
        fk_type: ColType::Int8,
        parent_oid: HostRelId(900),
        parent_is_plain_heap: true,
        parent_key_exists: true,
        serving_same_format: None,
        serving_other_format: Some((HostRelId(60), FormatMajor::F1)),
    };
    assert!(matches!(
        validate_connection_parents(HostRelId(800), FormatMajor::F2, &[bad_conn]),
        Err(SiftError::Unsupported { .. })
    ));

    assert_eq!(parse_repack_index_oid("index_4219"), Some(HostRelId(4219)));
    assert_eq!(parse_repack_index_oid("index_0"), None);
    assert_eq!(parse_repack_index_oid("other_42"), None);

    let st = ConnStamp {
        lineage: 7,
        xmin: 100,
        reserved: 0,
    };
    assert_eq!(
        scope_journal_read_stamp(true, FormatMajor::F2, st, 90).xmin,
        90
    );
    assert_eq!(
        scope_journal_read_stamp(true, FormatMajor::F1, st, 90).xmin,
        100
    );

    // Track trigger cache + out-of-service routing.
    let mut tcache = TrackTriggerCache::new();
    let mut lookups = 0usize;
    let d1 = tcache.resolve_trigger(HostRelId(11), TrackEventKind::Row, 1, |_| {
        lookups += 1;
        (HostRelId(101), Some(FormatMajor::F2))
    });
    assert_eq!(d1, TrackDispatchTarget::Active(FormatMajor::F2));
    let _ = tcache.resolve_trigger(HostRelId(11), TrackEventKind::Row, 1, |_| {
        lookups += 1;
        (HostRelId(101), Some(FormatMajor::F2))
    });
    assert_eq!(lookups, 1);

    // Quarantined index (`None`) routes Row -> F2, Statement -> F1.
    tcache.invalidate();
    let oos_row = tcache.resolve_trigger(HostRelId(11), TrackEventKind::Row, 1, |_| {
        (HostRelId(101), None)
    });
    assert_eq!(oos_row, TrackDispatchTarget::OutOfService(FormatMajor::F2));
    let oos_stmt = tcache.resolve_trigger(HostRelId(11), TrackEventKind::Statement, 1, |_| {
        (HostRelId(101), None)
    });
    assert_eq!(oos_stmt, TrackDispatchTarget::OutOfService(FormatMajor::F1));

    // HOT chain root memo.
    let mut memo = ChainRootMemo::default();
    let r = memo.lookup(HostRelId(1), 10, 5, 2, 1, || vec![1, 1, 3]);
    assert_eq!(r, 1);

    // SQL dispatch router.
    let derived = SqlTargetInfo {
        relid: HostRelId(555),
        relname: "idx_derived".to_owned(),
        kind: SqlRelKind::DerivedIndex,
        has_storage: true,
        lock_acquired: true,
    };
    assert_eq!(
        plan_sql_dispatch(SiftColSqlFn::Sections, Some(&derived), |_| None),
        SqlDispatchDecision::Execute {
            major: FormatMajor::F2,
            acl: SqlAcl::Inspect,
            diagnostic_scope: true,
        }
    );
    assert!(matches!(
        plan_sql_dispatch(SiftColSqlFn::Choices, Some(&derived), |_| None),
        SqlDispatchDecision::RejectWrongObjectType { .. }
    ));

    let busy = SqlTargetInfo {
        relid: HostRelId(556),
        relname: "idx_busy".to_owned(),
        kind: SqlRelKind::SiftColIndex,
        has_storage: true,
        lock_acquired: false,
    };
    assert_eq!(
        plan_sql_dispatch(SiftColSqlFn::WorkerHistory, Some(&busy), |_| Some(
            FormatMajor::F2
        )),
        SqlDispatchDecision::ReturnNull
    );
    assert_eq!(SiftColSqlFn::Maintain.required_acl(), SqlAcl::Maintain);
    assert_eq!(SiftColSqlFn::Verify.required_acl(), SqlAcl::Maintain);
    assert_eq!(SiftColSqlFn::Space.required_acl(), SqlAcl::Inspect);
    Ok(())
}
