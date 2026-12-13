#!/usr/bin/env bash
# A heap-ref L0 slab stores ctids, and the flush of a pending delete and of the slab detoasts the JSONB and text of those tuples. A maintenance worker and a
# VACUUM pass no snapshot: the fetch needs an active one, or the server raises "cannot fetch toast data without an active snapshot". The snapshot also pins
# xmin so a concurrent VACUUM of the toast tables cannot drop those chunks, and a parallel VACUUM must not try to take the first snapshot itself.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 40
gate=77100
slab_gate=$((gate + $(phase SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT)))
vacuum_gate=$((gate + $(phase SIFT_F2_GATE_VACUUM_BULK_SETTLED)))
quarantine_gate=$((gate + $(phase SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT)))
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
	if [[ $node == preloaded ]]; then
		sql "$node" "CREATE FUNCTION payload_text(payload jsonb) RETURNS text LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS \$\$ BEGIN RETURN payload->>'payload'; END \$\$" \
			"CREATE INDEX ON facts USING sift_col ((payload_text(payload)))" >/dev/null || return
	fi
	for batch in 0 1 2; do
		sql "$node" "SET sift.async_maintenance = off" \
			"INSERT INTO events SELECT i, DATE '2026-01-01' + i, i,
			 jsonb_build_object('payload', repeat(md5(i::text), 120)), repeat(md5((-i)::text), 120)
			 FROM generate_series(1, 72) i WHERE i % 3 = $batch" || return
	done
	sql "$node" "SET sift.async_maintenance = off" \
		"UPDATE events SET metrics = metrics + 100, event_date = event_date + 1,
		 payload = jsonb_build_object('payload', repeat(md5((-entity_id)::text), 120)) WHERE entity_id IN (1, 25, 49)" \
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

gate_waiters() {
	sql "$node" "SELECT $3 FROM pg_stat_activity a JOIN pg_locks l USING (pid)
	 WHERE l.locktype = 'advisory' AND NOT l.granted AND l.classid = 0 AND l.objid = $1 AND l.objsubid = 1
	   AND a.backend_type = '$2'"
}

test_snapshot_horizon() {
	local toast chunks xid xmin vacuum
	toast=$(sql "$node" "SELECT reltoastrelid::regclass FROM pg_class WHERE oid = 'orders'::regclass") || bail "orders TOAST relation lookup failed"
	vacuum="VACUUM (VERBOSE, INDEX_CLEANUP ON, TRUNCATE OFF) $toast"
	chunks=$(sql "$node" "VACUUM $toast" \
		"SELECT count(*) FROM $toast t JOIN orders o
		   ON t.chunk_id IN (pg_column_toast_chunk_id(o.payload), pg_column_toast_chunk_id(o.label))
		 WHERE o.entity_id = 3") || bail "$node: old TOAST chunk count failed"
	check "$node: the row in the orders slab has chunks to reclaim" test "$chunks" -gt 0

	tap_tx_hold "$node" slab "SELECT pg_advisory_lock($slab_gate)"
	check "$node: enqueue slab flush for orders" test "$(sql "$node" \
		"SELECT sift._test_maint_enqueue('orders_entity_id_event_date_metrics_payload_label_idx', 1)")" = queued
	wait_for '[[ $(gate_waiters "$slab_gate" "sift maintenance" "count(*)") == 1 ]]' 30 || bail "$node: flush did not reach the slab gate"
	xmin=$(gate_waiters "$slab_gate" 'sift maintenance' 'backend_xmin') || bail "$node: maintenance xmin lookup failed"
	xid=$(sql "$node" "SET sift.async_maintenance = off" \
		"UPDATE orders SET event_date = event_date + 1, payload = jsonb_build_object('payload', repeat(md5('orders'), 120)),
		                    label = repeat(md5('events'), 120) WHERE entity_id = 3 RETURNING pg_current_xact_id()::xid") \
		|| bail "$node: replacement of the toasted values failed"
	out=$(sql "$node" "SET client_min_messages = info" "$vacuum" 2>&1) || bail "$node: TOAST vacuum during the flush failed: $out"
	diag "$node: maintenance xmin=${xmin:-null}, replacement xid=$xid, old chunks=$chunks"
	diag "$(awk '/tuples: |removable cutoff:/' <<<"$out")"
	check "$node: the maintenance snapshot holds xmin and TOAST vacuum keeps all replaced chunks" \
		grep -qF "removable cutoff: ${xmin:-null}," <<<"$out"
	check "$node: all replaced TOAST chunks are dead but not yet removable" \
		grep -qE "tuples: 0 removed, .* $chunks are dead but not yet removable" <<<"$out"
	tap_tx_release slab
	check "$node: enqueue slab flush for items" test "$(sql "$node" \
		"SELECT sift._test_maint_enqueue('items_entity_id_event_date_metrics_payload_label_idx', 1)")" = queued
	wait_for worker_finished 30 || diag "$node: maintenance did not finish"
	check "$node: background maintenance drains its queue" queue_drained
	out=$(sql "$node" "SET client_min_messages = info" "$vacuum" 2>&1) || bail "$node: TOAST vacuum after the flush failed: $out"
	diag "$(awk '/tuples: |removable cutoff:/' <<<"$out")"
	check "$node: TOAST vacuum reclaims exactly the replaced chunks after the snapshot ends" \
		grep -qE "tuples: $chunks removed, .* 0 are dead but not yet removable" <<<"$out"
}

test_parallel_vacuum() {
	local vacuum_log vacuum_pid
	vacuum_log="$(dir "$node")/vacuum.out"
	check "$node: the facts expression index also has an L0 slab" test "$(sql "$node" \
		"SELECT count(*) = 1 AND bool_and(has_slab) FROM sift._test_f2_partitions('facts_payload_text_idx')")" = t
	tap_tx_hold "$node" vacuum "SELECT pg_advisory_lock($vacuum_gate)"
	sql "$node" "SET sift.async_maintenance = off" "SET min_parallel_index_scan_size = 0" "SET client_min_messages = info" \
		"VACUUM (INDEX_CLEANUP ON, PARALLEL 2, VERBOSE) facts" >"$vacuum_log" 2>&1 &
	vacuum_pid=$!
	parallel_participated() {
		[[ $(gate_waiters "$vacuum_gate" 'parallel worker' 'count(leader_pid)') -gt 0 ]] || ! kill -0 "$vacuum_pid" 2>/dev/null
	}
	wait_for parallel_participated 30 || diag "$node: parallel VACUUM did not reach the bulk-delete gate"
	out=$(gate_waiters "$vacuum_gate" 'parallel worker' "concat_ws('|', pid, leader_pid, backend_xmin)")
	diag "$node: bulk-delete worker pid|leader pid|xmin: $out"
	check "$node: a parallel VACUUM worker processed a facts index" test -n "$out"
	tap_tx_release vacuum
	check "$node: parallel VACUUM of both facts indexes succeeds" wait "$vacuum_pid"
	diag "$(awk '/launched .* parallel vacuum worker/' "$vacuum_log")"
}

test_quarantine_mark() {
	sql "$node" "SET sift.async_maintenance = off" \
		"CREATE TABLE docs (entity_id int, metrics int)" \
		"INSERT INTO docs SELECT i, i % 7 FROM generate_series(1, 100) i" \
		"CREATE INDEX docs_idx ON docs USING sift_col (entity_id, metrics)" \
		"SELECT sift._test_poke('docs_idx', min(first_block), 8176, 9, 2)
		 FROM sift.col_extents('docs_idx') WHERE what = 'part'" >/dev/null || bail "$node: quarantine fixture failed"
	tap_tx_hold "$node" legacy "SELECT sift._test_worker_slots(2)"
	tap_tx_hold "$node" quarantine "SELECT pg_advisory_lock($quarantine_gate)"
	sql "$node" "SET sift.agg_force = on" "DO \$\$
	BEGIN
		PERFORM count(*) FROM docs WHERE metrics = 3;
		RAISE EXCEPTION 'expected a damaged index';
	EXCEPTION WHEN index_corrupted THEN
		NULL;
	END \$\$" >/dev/null || bail "$node: docs index did not enter quarantine"
	tap_tx_release legacy
	wait_for quarantine_checkpoint 30 || bail "$node: quarantine mark did not reach its gate or finish"
	diag "$node: quarantine mark at the no-active-snapshot gate: $out"
	check "$node: quarantine mark has no active snapshot" test "$out" = 1
	tap_tx_release quarantine
	check "$node: quarantine mark persists the flag and drains its queue" wait_for quarantine_finished 30
}

quarantine_checkpoint() {
	out=$(gate_waiters "$quarantine_gate" 'sift maintenance' 'count(*)') || return
	[[ $out == 1 ]] || quarantine_finished
}

quarantine_finished() {
	queue_drained && [[ $(sql "$node" "SELECT persisted AND sift._meta_quarantined('docs_idx'::regclass)
	 FROM sift.quarantine WHERE index = 'docs_idx'::regclass") == t ]]
}

off=1
for preload in pg_sift ''; do
	node=preloaded
	[[ -n $preload ]] || node=dynamic
	node_init "$node" "$off" "shared_preload_libraries = '$preload'
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.test_phase_gate = $gate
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

	test_snapshot_horizon
	check "$node: the replacement slab waits for its inserter to settle" test "$(partition_state | cut -d'|' -f1,2)" = '3|2'
	check "$node: enqueue the settled replacement slab" test "$(sql "$node" \
		"SELECT sift._test_maint_enqueue('orders_entity_id_event_date_metrics_payload_label_idx', 1)")" = queued
	wait_for worker_finished 30 || diag "$node: maintenance did not finish"
	check "$node: both workers materialized their slabs" test "$(partition_state | cut -d'|' -f1,2)" = '3|1'
	check "$node: workers report zero failures and no last error" test "$(worker_errors)" = 0

	if [[ $node == preloaded ]]; then
		test_parallel_vacuum
	else
		check "$node: VACUUM succeeds on the remaining partition" sql "$node" "SET sift.async_maintenance = off" \
			"VACUUM (INDEX_CLEANUP ON, PARALLEL 0) facts"
	fi
	check "$node: VACUUM materialized the remaining slab" test "$(partition_state | cut -d'|' -f1,2)" = '3|0'
	check "$node: all indexes pass sift.check" test "$(sql "$node" \
		"SELECT count(*) FROM unnest(ARRAY[$indexes]) idx CROSS JOIN LATERAL sift.check(idx, true)")" = 0
	check "$node: SiftAgg count and average match the heap" verify_aggregates
	[[ $node != preloaded ]] || test_quarantine_mark
	out=$(node_log "$node" | awk '/ERROR:|FATAL:|PANIC:|cannot fetch toast|you don.t own|TRAP|leaked/')
	check "$node: server log has no errors, assertions or leaks" test -z "$out"
done
finish
