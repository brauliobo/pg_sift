#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 24
node_init n 0 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start n || bail "start failed"
D=$(dir n)
rows=131072
scope="key_order = 'group_id, event_date', paths = 'meta.tag int', scope = 'tenant_id: group_id -> group_members(group_id, tenant_id)'"
ordered="key_order = 'group_id, event_date, id'"
sql n "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE group_members (group_id int, tenant_id int, PRIMARY KEY (group_id, tenant_id))" \
	"INSERT INTO group_members SELECT i, i % 16 FROM generate_series(0, 1023) i" >/dev/null || bail "setup failed"

blocked() {
	[[ $(sql n "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 20983 AND objid = $1 AND NOT granted") == 1 ]]
}
rss() { awk '/^RssAnon:/ { print $2 }' "/proc/$1/status"; }
scan_done() {
	if (( base > 0 )) && [[ -r /proc/$pid/status ]]; then
		current=$(rss "$pid")
		peak=$((current > peak ? current : peak))
	fi
	blocked 20
}

validate() {
	local name=$1 command=$2 pid base peak current start elapsed offered expected
	local settings="SET sift.test_build_gate = on; SET application_name = 'validation'; SET work_mem = '64kB'; SET maintenance_work_mem = '16MB'"
	expected=$(sql n "SELECT count(*) FROM events")
	tap_tx_hold n build "SELECT pg_advisory_lock(20983, 8)"
	tap_tx_hold n scan "SELECT pg_advisory_lock(20983, 20)"
	sql n "$settings; SET temp_file_limit = 0; SET max_parallel_maintenance_workers = 0" "$command" >"$D/validation.out" 2>&1 &
	local client=$!
	wait_for "blocked 8 || ! kill -0 $client 2>/dev/null" 60 || bail "$name did not reach the build gate"
	blocked 8 || { diag "$(cat "$D/validation.out")"; bail "$name failed before validation"; }
	pid=$(sql n "SELECT pid FROM pg_stat_activity WHERE application_name = 'validation' AND datname = current_database()")
	base=0
	[[ ! -r /proc/$pid/status ]] || base=$(rss "$pid")
	peak=$base
	sql n "DELETE FROM events WHERE id BETWEEN 100 AND 200" \
		"UPDATE events SET group_id = (group_id + 1) % 1024 WHERE id BETWEEN 1000 AND 1100" \
		"INSERT INTO events SELECT $rows + 1000 + max(id), 1, date '2025-01-01', NULL FROM events" >/dev/null || bail "build DML failed"
	start=$(sql n "SELECT clock_timestamp()")
	tap_tx_release build
	wait_for "scan_done || ! kill -0 $client 2>/dev/null" 60 || bail "$name did not reach the validation gate"
	blocked 20 || { diag "$(cat "$D/validation.out")"; bail "$name failed during validation"; }
	elapsed=$(sql n "SELECT round(extract(epoch FROM clock_timestamp() - '$start'::timestamptz) * 1000)::int")
	offered=$(sql n "SELECT tuples_done FROM pg_stat_progress_create_index WHERE pid = $pid AND phase = 'index validation: scanning index'")
	check "$name offers exactly $expected TIDs before sorting" test "${offered:-0}" -eq "$expected"
	check "$name scans the index in at most 8 seconds" test "$elapsed" -le 8000
	if [[ $base -gt 0 && $(sql n "SHOW debug_assertions") == off && -z ${SIFT_PRELOAD:-} && -z ${SIFT_NODES:-} ]]; then
		# PostgreSQL owns the 16 MiB sort budget. Leave 12 MiB for scratch, including partition metadata and allocator overhead.
		check "$name grows private RSS by at most 28 MiB by the end of the index scan" test "$((peak - base))" -le 28672
	else
		skip 1 "$name private RSS needs a local Linux release backend"
	fi
	sql n "DELETE FROM events WHERE id BETWEEN 300 AND 400" \
		"UPDATE events SET event_date = event_date + 731 WHERE id BETWEEN 2000 AND 2100" \
		"INSERT INTO events SELECT max(id) + 1, 2, date '2025-01-02', NULL FROM events" >/dev/null || bail "validation DML failed"
	tap_tx_release scan
	check "$name completes with temp_file_limit = 0" wait "$client"
	diag "$name offered=${offered:-0} elapsed=${elapsed}ms private_rss_delta=$((peak - base))KiB"
	[[ ! -s $D/validation.out ]] || diag "$(cat "$D/validation.out")"
	check "$name passes the heap cross-check" test "$(sql n "SELECT count(*) FROM sift.check('events_idx', true, 100)")" == 0
	local query="SELECT count(*), sum(e.id), sum(e.group_id), min(e.event_date), max(e.event_date) FROM events e"
	local indexed plan
	if [[ $layout == scoped ]]; then
		query+=" JOIN group_members g USING (group_id) WHERE g.tenant_id = 3"
		plan="Sift Scope Scan"
	else
		plan="Sift Aggregate"
	fi
	indexed=$(sql n "LOAD 'pg_sift'" "SET sift.agg_force = on" "EXPLAIN (COSTS OFF) $query" "$query") || bail "$name index query failed"
	check "$name aggregate uses the index and matches the heap" 		test "$indexed" != "${indexed#*Custom Scan ($plan)}" -a "${indexed##*$'\n'}" == "$(sql n "LOAD 'pg_sift'" "SET sift.enable_agg = off" "$query")"
}

for layout in scoped ordered; do
	sql n "CREATE TABLE events (id int, group_id int, event_date date, meta jsonb)" \
		"INSERT INTO events SELECT i, (i * 7919::bigint) % 1024, date '2025-01-01' + i % 731, jsonb_build_object('tag', i % 37) FROM generate_series(1, $rows) i" \
		"ANALYZE events" >/dev/null || bail "events setup failed"
	if [[ $layout == scoped ]]; then
		cols="id, group_id, event_date, meta"
		options=$scope
	else
		cols="group_id, event_date, id"
		options=$ordered
	fi
	validate "$layout CREATE INDEX CONCURRENTLY" "CREATE INDEX CONCURRENTLY events_idx ON events USING sift_col ($cols) WITH ($options)"
	validate "$layout REINDEX INDEX CONCURRENTLY" "REINDEX INDEX CONCURRENTLY events_idx"
	sql n "DROP TABLE events" >/dev/null || bail "drop failed"
done
finish
