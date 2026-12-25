use sift_f2_scope_store::telemetry::{
    BuildStatsSnapshot, RefreshesBase, SCOPE_PART_DECODE_CAP, ScopeTestTelemetry,
};

#[test]
fn telemetry_note_decoded_sorts_and_overflows() {
    let mut t = ScopeTestTelemetry::default();
    t.note_decoded(9, 0);
    assert_eq!(t.refresh.part_decodes.len(), 0);
    t.note_decoded(20, 5);
    t.note_decoded(10, 3);
    t.note_decoded(20, 7);
    assert_eq!(t.refresh.part_decodes.len(), 2);
    assert_eq!(t.format_decoded_by_partition(), "{\"10\":3,\"20\":12}");

    for id in 100..(100 + SCOPE_PART_DECODE_CAP as u64) {
        t.note_decoded(id, 1);
    }
    assert_eq!(t.refresh.part_decodes.len(), SCOPE_PART_DECODE_CAP);
    assert_eq!(t.refresh.part_decodes_overflow, 2);
    assert!(t.format_decoded_by_partition().ends_with("\"overflow\":2}"));
}

#[test]
fn telemetry_internal_rebuild_and_fallback_reason() {
    let mut t = ScopeTestTelemetry::default();
    t.note_fallback_reason(Some("schema_mismatch"));
    t.note_fallback_reason(Some("write_fallback"));
    t.note_full_build(Some("ignored"));
    assert_eq!(t.refresh.full_builds, 1);
    assert_eq!(t.refresh.rebuild_reason, "schema_mismatch");

    let snap = BuildStatsSnapshot {
        granules: 10,
        peak_live: 4096,
        internal_full_rebuilds: 1,
        em_repair_rows: 42,
        ..BuildStatsSnapshot::default()
    };
    let adj = t.note("parts", true, &snap, Some("internal_budget"));
    assert_eq!(adj, (1, -1, 0));
    assert_eq!(t.last_mode, "full");
    assert_eq!(t.refresh.full_builds, 2);
    assert_eq!(t.refresh.rebuild_reason, "internal_budget");
    assert_eq!(t.refresh.em_repair_rows, 42);
    assert_eq!(t.build.granules, 10);
    assert_eq!(t.build.peak_live, 4096);

    t.reset_build(RefreshesBase {
        full: 2,
        parts: 0,
        dirty: 0,
        combined: 0,
    });
    assert_eq!(t.build.granules, 0);
    assert_eq!(t.last_mode, "none");
}
