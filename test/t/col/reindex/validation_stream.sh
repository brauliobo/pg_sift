#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# The padded case spans multiple VM pages. Halve the TID buffer (maintenance_work_mem / 8) for the narrow cases.
ROWS=$(knob SIFT_VALIDATION_ROWS 131072 65536)
VISIBLE_ROWS=$(knob SIFT_VALIDATION_VISIBLE_ROWS 131072 104448)
PROBE_MEM_MB=$(knob SIFT_VALIDATION_PROBE_MEM_MB 16 8)
plan 33
node_init n 0 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start n || bail "start failed"
D=$(dir n)
scope="key_order = 'k, d', paths = 'j.x int', scope = 's: k -> m(k, s)'"
ordered="key_order = 'k, d, id'"
sql n "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE m (k int, s int, PRIMARY KEY (k, s))" \
	"INSERT INTO m SELECT i, i % 16 FROM generate_series(0, 1023) i" >/dev/null || bail "setup failed"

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
	local name=$1 command=$2 state=$3 pid base peak current start elapsed offered expected heap_blocks vm_blocks probe
	local settings="SET sift.test_build_gate = on; SET client_min_messages = debug1; SET application_name = 'validation'; SET work_mem = '64kB'; SET maintenance_work_mem = '${PROBE_MEM_MB}MB'"
	expected=$(sql n "SELECT count(*) FROM t")
	read -r heap_blocks vm_blocks < <(sql n "SELECT pg_relation_size('t') / current_setting('block_size')::int, pg_relation_size('t', 'vm') / current_setting('block_size')::int" | tr '|' ' ')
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
	if [[ $state != visible ]]; then
		sql n "DELETE FROM t WHERE id BETWEEN 100 AND 200" \
			"UPDATE t SET k = (k + 1) % 1024 WHERE id BETWEEN 1000 AND 1100" \
			"INSERT INTO t (id, k, d, j) SELECT $rows + 1000 + max(id), 1, date '2025-01-01', NULL FROM t" >/dev/null || bail "build DML failed"
	fi
	start=$(sql n "SELECT clock_timestamp()")
	tap_tx_release build
	wait_for "scan_done || ! kill -0 $client 2>/dev/null" 60 || bail "$name did not reach the validation gate"
	blocked 20 || { diag "$(cat "$D/validation.out")"; bail "$name failed during validation"; }
	elapsed=$(sql n "SELECT round(extract(epoch FROM clock_timestamp() - '$start'::timestamptz) * 1000)::int")
	offered=$(sql n "SELECT tuples_done FROM pg_stat_progress_create_index WHERE pid = $pid AND phase = 'index validation: scanning index'")
	check "$name offers exactly $expected TIDs before sorting" test "${offered:-0}" -eq "$expected"
	probe=$(sed -nE 's/.*sift validation probe: ([0-9]+) VM pages, ([0-9]+) heap pages, ([0-9]+) batches/\1 \2 \3/p' "$D/validation.out")
	local vm_reads heap_reads batches
	read -r vm_reads heap_reads batches <<<"$probe"
	case $state in
		visible) check "$name reads each VM page once and probes zero heap pages" \
			test "$vm_blocks" -gt 1 -a "${vm_reads:--1}" -eq "$vm_blocks" -a "${heap_reads:--1}" -eq 0 -a "${batches:--1}" -eq 0 ;;
		dirty)
			heap_blocks=$(sql n "SELECT pg_relation_size('t') / current_setting('block_size')::int")
			check "$name reads at most one heap page per block in each batch" \
				test "${vm_reads:--1}" -eq 0 -a "${batches:-0}" -ge 2 -a "${heap_reads:-0}" -ge "$heap_blocks" \
				-a "${heap_reads:-0}" -le "$((heap_blocks * ${batches:-0}))" ;;
		mixed) check "$name probes only dirty heap pages" \
			test "${vm_reads:--1}" -eq "$vm_blocks" -a "${heap_reads:-0}" -gt 0 -a "${heap_reads:-0}" -lt "$heap_blocks" ;;
	esac
	check "$name scans the index in at most 8 seconds" test "$elapsed" -le 8000
	if [[ $base -gt 0 && $(sql n "SHOW debug_assertions") == off && -z ${SIFT_PRELOAD:-} && -z ${SIFT_NODES:-} ]]; then
		# PostgreSQL owns the 16 MiB sort budget. Leave 12 MiB for scratch, including partition metadata and allocator overhead.
		check "$name grows private RSS by at most 28 MiB by the end of the index scan" test "$((peak - base))" -le 28672
	else
		skip 1 "$name private RSS needs a local Linux release backend"
	fi
	sql n "DELETE FROM t WHERE id BETWEEN 300 AND 400" \
		"UPDATE t SET d = d + 731 WHERE id BETWEEN 2000 AND 2100" \
		"INSERT INTO t (id, k, d, j) SELECT max(id) + 1, 2, date '2025-01-02', NULL FROM t" >/dev/null || bail "validation DML failed"
	tap_tx_release scan
	check "$name completes with temp_file_limit = 0" wait "$client"
	diag "$name offered=${offered:-0} elapsed=${elapsed}ms private_rss_delta=$((peak - base))KiB vm_heap_batches=$probe"
	if grep -q '^ERROR:' "$D/validation.out"; then diag "$(cat "$D/validation.out")"; fi
	check "$name passes the heap cross-check" test "$(sql n "SELECT count(*) FROM sift.check('t_idx', true, 100)")" == 0
	local query="SELECT count(*), sum(e.id), sum(e.k), min(e.d), max(e.d) FROM t e"
	local indexed plan
	if [[ $layout == scoped ]]; then
		query+=" JOIN m g USING (k) WHERE g.s = 3"
		plan="Sift Scope Scan"
	else
		plan="Sift Aggregate"
	fi
	indexed=$(sql n "LOAD 'pg_sift'" "SET sift.agg_force = on" "EXPLAIN (COSTS OFF) $query" "$query") || bail "$name index query failed"
	check "$name aggregate uses the index and matches the heap" \
		test "$indexed" != "${indexed#*Custom Scan ($plan)}" -a "${indexed##*$'\n'}" == "$(sql n "LOAD 'pg_sift'" "SET sift.enable_agg = off" "$query")"
}

for layout in scoped ordered visible; do
	rows=$ROWS
	padding=0
	[[ $layout != ordered ]] || rows=$((ROWS * 3 / 2))
	[[ $layout != visible ]] || { padding=2100; rows=$VISIBLE_ROWS; }
	sql n "CREATE TABLE t (id int, k int, d date, j jsonb, p text STORAGE PLAIN)" \
		"INSERT INTO t SELECT i, (hashint8(i)::bigint & 2147483647) % 1024, date '2025-01-01' + i % 731, jsonb_build_object('x', i % 37), repeat('x', $padding) FROM generate_series(1, $rows) i" \
		"ANALYZE t" >/dev/null || bail "table setup failed"
	if [[ $layout == scoped ]]; then
		cols="id, k, d, j"
		options=$scope
		state=scoped
	else
		cols="k, d, id"
		options=$ordered
		state=dirty
	fi
	if [[ $layout == visible ]]; then
		sql n "VACUUM (ANALYZE) t" >/dev/null || bail "vacuum failed"
		state=visible
	fi
	validate "$layout CREATE INDEX CONCURRENTLY" "CREATE INDEX CONCURRENTLY t_idx ON t USING sift_col ($cols) WITH ($options)" "$state"
	if [[ $layout == ordered ]]; then
		sql n "VACUUM (ANALYZE) t" >/dev/null || bail "vacuum failed"
		state=mixed
	fi
	if [[ $layout != visible ]]; then
		validate "$layout REINDEX INDEX CONCURRENTLY" "REINDEX INDEX CONCURRENTLY t_idx" "$state"
	fi
	sql n "DROP TABLE t" >/dev/null || bail "drop failed"
done
finish
