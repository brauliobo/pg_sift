use sift_maint::cache_limit::{parse_cgroup_mem_limit, sift_cache_auto_cap_kb};
use sift_maint::horizon_ring::{CStandbyHorizon, horizon_ring_lagged, horizon_ring_record};
use sift_maint::pacer_telemetry::{PacerTelemetry, find_or_alloc_db_slot, telemetry_counters_init};
use sift_maint::pick_alg::{CDeferDbs, HeapFrontierCore, PICK_DB_SLOTS, db_index};

#[test]
fn cache_limit_and_horizon_ring() {
    assert_eq!(parse_cgroup_mem_limit("max\n"), 0);
    assert_eq!(parse_cgroup_mem_limit("1048576\n"), 0);
    assert_eq!(parse_cgroup_mem_limit("1073741824\n"), 1_073_741_824);
    assert_eq!(sift_cache_auto_cap_kb(16384, 1_073_741_824, 100), 2621);
    assert_eq!(sift_cache_auto_cap_kb(16384, 64 << 20, 1000), 256);

    let ring = CStandbyHorizon::default();
    assert!(horizon_ring_record(&ring, 100_000_000, 500));
    assert!(!horizon_ring_record(&ring, 100_000_100, 600));
    assert!(horizon_ring_record(&ring, 200_000_000, 900));
    let lagged = horizon_ring_lagged(&ring, 300_000_000, 1200);
    assert!(lagged <= 900);
}

#[test]
fn pick_alg_and_pacer_telemetry() {
    let mut def = CDeferDbs {
        db: [0; 64],
        n: 2,
        overflow: false,
        cold_exhausted: false,
        _pad: [0; 2],
        overflow_probes: 0,
        overflow_bloom: [0; 8],
        skip: 0,
        _pad2: 0,
        ready_by: 0,
    };
    def.db[0] = 10;
    def.db[1] = 20;
    assert!(def.has(10));
    assert!(!def.has(30));

    let heap = [1u16, 3, 2, 7, 5];
    let mut f = HeapFrontierCore::new(&heap);
    let mut popped = Vec::new();
    while let Some(v) = f.pop_by(|a, b| a < b) {
        popped.push(v);
    }
    assert_eq!(popped, vec![1, 2, 3, 5, 7]);

    let dbs = [0u32; PICK_DB_SLOTS];
    assert!(db_index(&dbs, 42) < PICK_DB_SLOTS);

    let tel = PacerTelemetry::default();
    telemetry_counters_init(&tel);
    assert!(find_or_alloc_db_slot(&tel, 77, 0, false).is_none());
    let s = find_or_alloc_db_slot(&tel, 77, 0, true);
    assert!(s.is_some());
    assert!(find_or_alloc_db_slot(&tel, 77, 0, false).is_some());
}
