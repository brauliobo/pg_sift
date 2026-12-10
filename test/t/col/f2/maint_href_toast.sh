#!/usr/bin/env bash
# A heap-ref L0 slab stores ctids, and the flush of a pending delete and of the slab detoasts the JSONB and text of those tuples. A maintenance worker and a
# VACUUM pass no snapshot: the fetch needs an active one, or the server raises "cannot fetch toast data without an active snapshot". The snapshot also pins
# xmin so a concurrent VACUUM of the toast tables cannot drop those chunks, and a parallel VACUUM must not try to take the first snapshot itself.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 22
fixture() {
	sql "$node" >/dev/null <<'SQL'
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
CREATE TABLE events (entity_id int, event_date date, metrics int, payload jsonb, label text)
	PARTITION BY RANGE (entity_id);
CREATE TABLE orders PARTITION OF events FOR VALUES FROM (1) TO (25);
CREATE TABLE items PARTITION OF events FOR VALUES FROM (25) TO (49);
CREATE TABLE facts PARTITION OF events FOR VALUES FROM (49) TO (73);
ALTER TABLE events ALTER COLUMN payload SET STORAGE EXTERNAL, ALTER COLUMN label SET STORAGE EXTERNAL;
CREATE INDEX ON events USING sift_col (entity_id, event_date, metrics, payload, label)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');
SQL
	for batch in 0 1 2; do
		sql "$node" "SET sift.async_maintenance = off" \
			"INSERT INTO events SELECT i, DATE '2026-01-01' + i, i,
			 jsonb_build_object('payload', repeat(md5(i::text), 120)), repeat(md5((-i)::text), 120)
			 FROM generate_series(1, 72) i WHERE i % 3 = $batch" || return
	done
	sql "$node" "SET sift.async_maintenance = off" \
		"UPDATE events SET metrics = metrics + 100 WHERE entity_id IN (1, 25, 49)" \
		"DELETE FROM events WHERE entity_id IN (2, 26, 50)"
}

indexes="'orders_entity_id_event_date_metrics_payload_label_idx'::regclass,
         'items_entity_id_event_date_metrics_payload_label_idx'::regclass,
         'facts_entity_id_event_date_metrics_payload_label_idx'::regclass"

partition_state() {
	sql "$node" "SELECT count(*), count(*) FILTER (WHERE p.has_slab), count(*) FILTER (WHERE p.has_pending)
	 FROM unnest(ARRAY[$indexes]) idx CROSS JOIN LATERAL sift._test_f2_partitions(idx) p"
}

queue_drained() {
	[[ $(sql "$node" "SELECT pending = 0 AND queue = 0 FROM sift._test_maint_stats(), sift._test_maint_workers()") == t ]]
}

worker_errors() {
	sql "$node" "SELECT count(*) FROM unnest(ARRAY[$indexes]) idx CROSS JOIN LATERAL sift.worker_state(idx) w
	 WHERE failures <> 0 OR last_error IS NOT NULL"
}

worker_finished() {
	queue_drained || [[ $(worker_errors) -gt 0 ]]
}

verify_aggregates() {
	local query='SELECT count(*), avg(metrics) FROM events' got heap
	got=$(sql "$node" "SET sift.enable_agg = on; SET sift.agg_force = on" \
		"EXPLAIN (COSTS OFF) $query" "$query") || return
	heap=$(sql "$node" "SET sift.enable_agg = off; SET sift.enable_col_scan = off" "$query") || return
	out=$got
	[[ $got == *'Sift Aggregate'* && ${got##*$'\n'} == "$heap" && $heap == '69|41.3043478260869565' ]]
}

off=1
for preload in pg_sift ''; do
	node=preloaded
	[[ -n $preload ]] || node=dynamic
	node_init "$node" "$off" "shared_preload_libraries = '$preload'
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 2
max_parallel_workers = 8
max_worker_processes = 16
autovacuum = off
log_error_verbosity = verbose"
	off=$((off + 1))
	node_start "$node" || bail "$node start failed"
	fixture || bail "$node fixture failed"

	check "$node: JSONB and text are stored in TOAST across all partitions" test "$(sql "$node" \
		"SELECT count(*) = 69 AND bool_and(pg_column_toast_chunk_id(payload) IS NOT NULL
		                    AND pg_column_toast_chunk_id(label) IS NOT NULL) FROM events")" = t
	check "$node: all three partitions have an L0 slab and pending deletes" test "$(partition_state)" = '3|3|3'

	check "$node: enqueue slab flush for orders and pending delete fold for items" test "$(sql "$node" \
		"SELECT sift._test_maint_enqueue('orders_entity_id_event_date_metrics_payload_label_idx', 1)" \
		"SELECT sift._test_maint_enqueue('items_entity_id_event_date_metrics_payload_label_idx', 2)")" = $'queued\nqueued'
	[[ $node != preloaded ]] || sql "$node" \
		"VACUUM $(sql "$node" "SELECT reltoastrelid::regclass FROM pg_class WHERE oid = 'orders'::regclass")" \
		>/dev/null || bail "$node: VACUUM of the toast table failed"
	wait_for worker_finished 30 || diag "$node: maintenance did not finish"
	check "$node: background maintenance drains its queue" queue_drained
	check "$node: both workers materialized their slabs" test "$(partition_state | cut -d'|' -f1,2)" = '3|1'
	check "$node: workers report zero failures and no last error" test "$(worker_errors)" = 0

	if [[ $node == preloaded ]]; then
		sql "$node" "CREATE FUNCTION payload_text(payload jsonb) RETURNS text LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS \$\$ BEGIN RETURN payload->>'payload'; END \$\$" \
			"CREATE INDEX ON facts USING sift_col ((payload_text(payload)))" >/dev/null || bail "$node: expression index failed"
		check "$node: parallel VACUUM of the expression index and the heap-ref slab succeeds" sql "$node" \
			"SET sift.async_maintenance = off" "VACUUM (INDEX_CLEANUP ON, PARALLEL 2) facts"
	else
		check "$node: VACUUM succeeds on the remaining partition" sql "$node" "SET sift.async_maintenance = off" \
			"VACUUM (INDEX_CLEANUP ON, PARALLEL 0) facts"
	fi
	check "$node: VACUUM materialized the remaining slab" test "$(partition_state | cut -d'|' -f1,2)" = '3|0'
	check "$node: all indexes pass sift.check" test "$(sql "$node" \
		"SELECT count(*) FROM unnest(ARRAY[$indexes]) idx CROSS JOIN LATERAL sift.check(idx, true)")" = 0
	check "$node: SiftAgg count and average match the heap" verify_aggregates
	out=$(node_log "$node" | awk '/ERROR:|FATAL:|PANIC:|cannot fetch toast|you don.t own|TRAP|leaked/')
	check "$node: server log has no errors, assertions or leaks" test -z "$out"
done
finish
