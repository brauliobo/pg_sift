# Shared node setup, exact_parity function, granule scan counter, and compaction
# helpers for Format 2 Morton clustering TAP tests.

cluster_fixture_init() {
	local node=$1
	node_init "$node" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
	node_start "$node" || bail "start failed"

	sql "$node" 'CREATE EXTENSION pg_sift_test CASCADE' \
		'CREATE FUNCTION exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
		DECLARE diff_cnt bigint;
		BEGIN
			SET LOCAL enable_seqscan = off;
			SET LOCAL sift.enable_agg = on;
			SET LOCAL sift.agg_force = on;
			EXECUTE format('\''CREATE TEMP TABLE _sift_a ON COMMIT DROP AS %s'\'', q);
			RESET enable_seqscan;
			SET LOCAL sift.enable_agg = off;
			SET LOCAL sift.agg_force = off;
			SET LOCAL enable_indexscan = off;
			SET LOCAL enable_bitmapscan = off;
			EXECUTE format('\''CREATE TEMP TABLE _sift_b ON COMMIT DROP AS %s'\'', q);
			RESET enable_indexscan;
			RESET enable_bitmapscan;
			RESET sift.enable_agg;
			RESET sift.agg_force;
			EXECUTE '\''SELECT count(*) FROM ((TABLE _sift_a EXCEPT ALL TABLE _sift_b) UNION ALL (TABLE _sift_b EXCEPT ALL TABLE _sift_a)) d'\'' INTO diff_cnt;
			DROP TABLE _sift_a, _sift_b;
			RETURN diff_cnt = 0;
		END $$' >/dev/null || bail "setup failed"
}

cluster_granules_scanned() {
	local node=$1 query=$2
	sql "$node" 'SET enable_seqscan = off' 'SET sift.enable_agg = on' 'SET sift.agg_force = on' \
		'SET max_parallel_workers_per_gather = 0' \
		"EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) $query" | python3 -I -c '
import json, sys
plan = json.load(sys.stdin)[0]["Plan"]
def walk(n):
    yield n
    for c in n.get("Plans", ()):
        yield from walk(c)
vals = [int(n["Sift"]["Granules"]["Scanned"]) for n in walk(plan)
        if "Sift" in n and "Granules" in n["Sift"] and "Scanned" in n["Sift"]["Granules"]]
print(max(vals) if vals else 999)
'
}

cluster_compact_all() {
	local node=$1 idx=$2
	sql "$node" "SELECT sift._test_f2_slab_flush('$idx', 1, NULL)" >/dev/null || true
	sql "$node" "SELECT done FROM sift._test_f2_compact('$idx', 1, NULL,
		(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift.parts('$idx') WHERE part_id = 1 AND part_gen > 0))" >/dev/null
}
