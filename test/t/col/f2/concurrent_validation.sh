#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
done_testing
node_init cv 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0
statement_timeout = '45s'"
node_start cv || bail "start failed"
D=$(dir cv)

sql cv <<'SQL' >/dev/null || bail "fixtures failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE TABLE items (bucket int NOT NULL, category int NOT NULL, PRIMARY KEY (bucket, category));
INSERT INTO items SELECT i, i % 8 FROM generate_series(0, 63) i;
CREATE INDEX items_col ON items USING sift_col (bucket, category) WITH (track_changes = 'ctid');
CREATE TABLE orders (id int PRIMARY KEY, bucket int, amount int, note int, padding text)
  WITH (fillfactor = 70, parallel_workers = 4);
CREATE TABLE events (LIKE orders INCLUDING ALL) WITH (fillfactor = 70, parallel_workers = 4);
INSERT INTO orders SELECT i, i % 64, i % 97, 0, repeat('x', 164) FROM generate_series(1, 8192) i;
INSERT INTO events SELECT * FROM orders;
VACUUM (FREEZE, ANALYZE) items, orders, events;
SET sift.test_limits = 'f2_granule_rows=256';
CREATE INDEX orders_col ON orders USING sift_col (id, bucket, amount)
  WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
SQL

statio() {
	sql cv "SELECT pg_stat_get_blocks_fetched('$1'::regclass), pg_stat_get_numscans('$1'::regclass),
		temp_bytes FROM pg_stat_database WHERE datname = current_database()"
}

gate_waiting() {
	[[ $(sql cv "SELECT count(*) FROM pg_locks
		WHERE locktype = 'advisory' AND classid = 20983 AND objid = $1 AND objsubid = 2 AND NOT granted") == 1 ]]
}

write_rows() {
	local table=$1 first=$2 new=$3
	sql cv <<SQL
BEGIN;
DELETE FROM $table WHERE id = $first;
UPDATE $table SET amount = amount + 100 WHERE id = $((first + 1));
UPDATE $table SET note = note + 1 WHERE id = $((first + 2));
INSERT INTO $table VALUES ($new, 4, 123, 0, repeat('y', 164)), ($((new + 1)), 5, 456, 0, repeat('z', 164));
SELECT pg_stat_get_xact_blocks_fetched('$table'::regclass);
COMMIT;
SQL
}

within() { awk -v blocks="$1" -v pages="$2" -v limit="$3" 'BEGIN { exit !(pages > 0 && blocks >= 0 && blocks / pages <= limit) }'; }
multiple() { awk -v blocks="$1" -v pages="$2" 'BEGIN { printf "%.3f", blocks / pages }'; }

build() {
	local mode=$1 table=$2 index=$3 first=$4 statement=$5 workers=${6:-4}
	local h0 h1 s0 s1 t0 t1 pages pre post=0 i2 scans total phase1 reported_workers probe skipped dead dirty
	if [[ $table == events ]]; then
		sql cv "VACUUM (FREEZE, ANALYZE) events" \
			"UPDATE events SET note = note + 1 WHERE id IN (1, 247, 519, 811, 1203, 2311, 4211)" >/dev/null || bail "dirty fixture failed"
	fi
	pages=$(sql cv "SELECT pg_relation_size('$table') / current_setting('block_size')::int") || bail "heap size"
	sess_open cv gates
	sess_say gates "SELECT pg_advisory_lock(20983, 8), pg_advisory_lock(20983, 20); SELECT 'locked';"
	wait_for "grep -qx locked '$D/gates.out'" 20 || bail "gate locks"
	IFS='|' read -r h0 s0 t0 < <(statio "$table")
	sess_open cv build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "SELECT sift._test_f2_probe_stats(true); SET sift.test_build_gate = on; SET client_min_messages = DEBUG1;
		SET maintenance_work_mem = '1MB'; SET max_parallel_maintenance_workers = $workers;
		SET sift.test_limits = 'f2_granule_rows=256';
		$statement;
		SELECT 'probe=' || heap_pages_read || '|' || tids_vm_skipped || '|' || dead_found FROM sift._test_f2_probe_stats(false);"
	wait_for "gate_waiting 8" 20 || bail "$mode Phase 1: $(tail -20 "$D/build.out")"
	pre=$(write_rows "$table" "$first" "$((20000 + first))") || bail "$mode Phase 1 DML"
	sess_say gates "SELECT pg_advisory_unlock(20983, 8);"
	if [[ $table == events ]]; then
		wait_for "gate_waiting 20" 20 || bail "$mode Phase 2: $(tail -20 "$D/build.out")"
		post=$(write_rows "$table" "$((first + 3))" "$((30000 + first))") || bail "$mode Phase 2 DML"
	fi
	sess_close gates
	sess_close build || bail "$mode failed: $(tail -20 "$D/build.out")"
	IFS='|' read -r h1 s1 t1 < <(statio "$table")
	total=$((h1 - h0 - pre - post))
	read -r i2 scans < <(sed -n 's/^.*sift validation counters: blocks=\([0-9]*\) leader_scans=\([0-9]*\)$/\1 \2/p' "$D/build.out")
	[[ -n $i2 && -n $scans ]] || bail "$mode missing validation counters (total=$total pages=$pages scans=$((s1 - s0)))"
	check "$mode is valid" test "$(sql cv "SELECT indisvalid AND indisready FROM pg_index WHERE indexrelid = '$index'::regclass")" = t
	check "$mode uses no temp bytes at 1 MB" test "$((t1 - t0))" -eq 0
	if [[ $table == orders ]]; then
		diag "$mode heap=$total/$pages ($(multiple "$total" "$pages")x), validation=$i2, scans=$((s1 - s0)), temp=$((t1 - t0))"
		check "$mode reads at most 0.05x the heap in total" within "$total" "$pages" 0.05
		check "$mode validation reads no heap blocks and performs no sequential scan" test "$i2|$scans" = '0|0'
	else
		reported_workers=$(sed -n 's/^.*sift concurrent validation: \([0-9]*\) parallel workers.*$/\1/p' "$D/build.out")
		IFS='|' read -r probe skipped dead < <(sed -n 's/^probe=//p' "$D/build.out")
		phase1=$((total - i2))
		diag "$mode heap=$total/$pages ($(multiple "$total" "$pages")x), Phase 1=$phase1 ($(multiple "$phase1" "$pages")x), Phase 2=$i2 ($(multiple "$i2" "$pages")x), temp=$((t1 - t0)), workers=$reported_workers, probe=$probe, VM skipped=$skipped, dead=$dead"
		check "$mode reads at most 2.15x the heap" within "$total" "$pages" 2.15
		check "$mode Phase 1 reads at most 1.10x the heap" within "$phase1" "$pages" 1.10
		check "$mode Phase 2 reads at most 1.05x the heap" within "$i2" "$pages" 1.05
		check "$mode launches parallel validation workers" test "$reported_workers" -gt 0
		check "$mode probe skips all-visible pages and finds pre-trigger dead rows" test "$skipped" -gt 0 -a "$dead" -ge 2
		check "$mode heap coverage and SQL parity" test "$(sql cv "SELECT count(*) FROM sift.check('$index', true)" \
			"SELECT sift_helpers.f2_same('SELECT id, bucket, amount FROM events WHERE bucket >= 0 ORDER BY id')")" = $'0\nsame'
	fi
}

preagg_rollup="SELECT bucket, count(*), sum(amount) FROM orders GROUP BY bucket"
scope_rollup="SELECT i.category, count(*), sum(o.amount) FROM orders o JOIN items i USING (bucket) GROUP BY i.category"
derived_parity() { [[ $(sql cv "SELECT sift_helpers.agg_check('$1', force => true)") == 0 ]]; }

build 'preaggregate CIC' orders orders_summary 1 \
	"CREATE INDEX CONCURRENTLY orders_summary ON orders USING sift_preagg (bucket) INCLUDE (amount) WITH (granularity = 'granule')" 0
check "preaggregate CIC query parity" derived_parity "$preagg_rollup"
build 'preaggregate RIC' orders orders_summary 11 'REINDEX INDEX CONCURRENTLY orders_summary' 0
check "preaggregate RIC query parity" derived_parity "$preagg_rollup"

build 'scope CIC' orders orders_scope 21 \
	"CREATE INDEX CONCURRENTLY orders_scope ON orders USING sift_scope (bucket) WITH (pairs = 'items(bucket, category)', measures = 'amount')" 0
check "scope CIC query parity" derived_parity "$scope_rollup"
build 'scope RIC' orders orders_scope 31 'REINDEX INDEX CONCURRENTLY orders_scope' 0
check "scope RIC query parity" derived_parity "$scope_rollup"

build 'column CIC' events events_col 41 \
	"CREATE INDEX CONCURRENTLY events_col ON events USING sift_col (id, bucket, amount) WITH (key_order = 'id', track_changes = 'ctid')"
build 'column RIC' events events_col 51 'REINDEX INDEX CONCURRENTLY events_col'

coverage=$(sql cv <<'SQL'
SET maintenance_work_mem = '512kB';
SET sift.test_limits = 'probe_vm_bytes=64';
BEGIN;
SELECT pg_stat_get_xact_numscans('events_col'::regclass) AS before \gset
SELECT count(*) FROM sift.check('events_col', true);
SELECT pg_stat_get_xact_numscans('events_col'::regclass) - :before;
COMMIT;
SQL
) || bail "coverage scan failed"
check "heap coverage uses one index pass" test "$coverage" = $'0\n1'
finish
