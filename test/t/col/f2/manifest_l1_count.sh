#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 31
p=l1_count
rel=events
node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.max_maint_workers = 1
sift.test_limits = 'f2_granule_rows=64'
maintenance_work_mem = 1MB
checkpoint_timeout = 1h
fsync = on"
node_start "$p" || bail "start failed"

sql "$p" 'CREATE EXTENSION pg_sift_test CASCADE' 'CREATE TABLE events (id int NOT NULL, v int NOT NULL)' \
	'INSERT INTO events SELECT i, i % 17 FROM generate_series(1, 256) g(i)' \
	"CREATE INDEX events_col ON events USING sift_col (id, v) WITH (key_order = 'id')" >/dev/null || bail "setup failed"

levels() {
	sql "$p" "SELECT sift._test_f2_check('${rel}_col') LIKE 'parts=%'" \
		"SELECT count(*) FILTER (WHERE level = 0), count(*) FILTER (WHERE level = 1), count(*) FILTER (WHERE level = 2) FROM sift.parts('${rel}_col')"
}
insert() { sql "$p" "INSERT INTO $rel SELECT i, i % 17 FROM generate_series($1, $2) g(i)"; }
flush() { sql "$p" "SELECT sift._test_f2_slab_flush('${rel}_col', 1, NULL)"; }
compact() {
	test "$(sql "$p" "SELECT done AND rows_in = rows_out FROM sift._test_f2_compact('${rel}_col', 1, NULL,
		ARRAY(SELECT part_gen FROM sift.parts('${rel}_col') WHERE level = $1))")" = t || bail "compaction at L$1 failed"
}
queued_flush() {
	sql "$p" "$@" 'BEGIN' 'SET LOCAL sift.async_maintenance = on' "SELECT sift._test_f2_slab_flush('${rel}_col', 1, NULL)" 'COMMIT' \
		"SELECT coalesce(string_agg(job, ',' ORDER BY job), '-') FROM sift_internal.maint_queue() WHERE relation = '${rel}_col'::regclass AND job IN ('compact_l1', 'compact_l2')"
}

check "the build publishes one L2 and a consistent summary" test "$(levels)" = $'t\n0|0|1'
for i in 1 2; do
	insert $((256 * i + 1)) $((256 * (i + 1))) || bail "insert $i failed"
	[[ $(flush) == t ]] || bail "flush $i failed"
	check "flush $i publishes L0 beside existing L2" test "$(levels)" = $'t\n'"1|0|$i"
	compact 0
	check "promotion $i to L1 updates the summary" test "$(levels)" = $'t\n'"0|1|$i"
	compact 1
	check "promotion $i to L2 clears the L1 count" test "$(levels)" = $'t\n'"0|0|$((i + 1))"
done

sess_open "$p" worker
sess_say worker 'SELECT sift._test_maint_workers_hold(1) = 1;'
worker_output=$(dir "$p")/worker.out
wait_for 'grep -qx t "$worker_output"' 15 || bail "maintenance slot was not held"

insert 769 832 || bail "insert for the settled gate failed"
requests=$(queued_flush) || bail "settled gate flush failed"
check "flush beside three settled L2 parts queues no compaction (${requests##*$'\n'})" test "$requests" = $'t\n-'
check "the settled gate leaves one L0 and no L1" test "$(levels)" = $'t\n1|0|3'
sql "$p" CHECKPOINT || bail "checkpoint failed"
compact 0
check "the first L1 is counted" test "$(levels)" = $'t\n0|1|3'
for i in 2 3; do
	insert $((833 + 256 * (i - 2))) $((832 + 256 * (i - 1))) || bail "insert for promotion $i failed"
	[[ $(flush) == t ]] || bail "flush for promotion $i failed"
	check "flush before L1 promotion $i preserves the prior count" test "$(levels)" = $'t\n'"1|$((i - 1))|3"
	compact 0
	check "promotion to L1 updates the count to $i" test "$(levels)" = $'t\n'"0|$i|3"
done

insert 1345 1408 || bail "insert for the L1 gate failed"
requests=$(queued_flush) || bail "L1 gate flush failed"
check "flush beside three L1 parts queues one L2 compaction (${requests##*$'\n'})" test "$requests" = $'t\ncompact_l2'
check "the L1 gate preserves the mixed levels" test "$(levels)" = $'t\n1|3|3'

pg_ctl -D "$(dir "$p")/data" -m immediate -w stop >/dev/null || bail "immediate stop failed"
sess_close worker
node_start "$p" || bail "restart failed"
check "crash recovery restores the summary with three L1 parts" test "$(levels)" = $'t\n1|3|3'
sql "$p" 'DELETE FROM events WHERE id <= 16' 'VACUUM (FREEZE) events' >/dev/null || bail "vacuum failed"
after_vacuum=$(levels) || bail "summary after vacuum failed"
check "the summary matches the parts after VACUUM" test "${after_vacuum%%$'\n'*}" = t

rows='SELECT id, v FROM events WHERE id >= 1'
result=$(sql "$p" 'SET sift.enable_agg = off' 'SET enable_seqscan = off' 'SET enable_indexscan = off' 'SET enable_indexonlyscan = off' \
	"EXPLAIN (COSTS OFF) $rows" "CREATE TEMP TABLE indexed AS $rows" 'SET enable_seqscan = on' 'SET enable_bitmapscan = off' \
	"CREATE TEMP TABLE reference AS $rows" 'SELECT count(*), NOT EXISTS (
		(SELECT * FROM indexed EXCEPT ALL SELECT * FROM reference) UNION ALL
		(SELECT * FROM reference EXCEPT ALL SELECT * FROM indexed)) FROM reference') || bail "row parity failed"
check "the recovered rows are read through the sift index" grep -qF 'Bitmap Index Scan on events_col' <<<"$result"
check "the recovered index scan matches all 1392 heap rows in both directions" test "${result##*$'\n'}" = '1392|t'

sql "$p" "SET sift.format_version = '2.1'" 'CREATE TABLE parts (v int)' 'CREATE INDEX parts_idx ON parts USING sift_store_test (v)' \
	"SELECT sift._test_f2_init('parts_idx')" "SELECT sift._test_f2_add_part('parts_idx', 1, NULL, 8, i * 8, i * 8, 0, i % 3)
		FROM generate_series(1, 48) g(i)" >/dev/null || bail "delta part list setup failed"
check "the format 2.1 append path counts every L1 on a multi-page part list" test \
	"$(sql "$p" "SELECT sift._test_f2_check('parts_idx') LIKE 'parts=48 %'" \
		"SELECT count(*) FROM sift._test_f2_parts('parts_idx', 1, NULL) WHERE level = 1")" = $'t\n16'

rel=days
day_insert() { sql "$p" "INSERT INTO days SELECT DATE '2025-01-01' + $1, i, i % 17 FROM generate_series(1, $2) g(i)"; }
sql "$p" 'CREATE TABLE days (day date NOT NULL, id int NOT NULL, v int NOT NULL)' \
	"INSERT INTO days SELECT DATE '2025-01-01', i, i % 17 FROM generate_series(1, 256) g(i)" \
	"CREATE INDEX days_col ON days USING sift_col (day, id, v) WITH (key_order = 'day, id', time_slice = '1 day')" >/dev/null || bail "time slice setup failed"
for day in 1 2; do day_insert $day 1024 && [[ $(flush) == t ]] || bail "time slice flush of day $day failed"; done
check "two small L1 parts of two days sit beside the L2" test "$(levels)" = $'t\n0|2|1'
day_insert 3 64 || bail "time slice gate insert failed"
gate=('BEGIN' 'SET LOCAL sift.async_maintenance = on' "SELECT sift._test_f2_slab_flush('days_col', 1, NULL)" 'COMMIT'
	"SELECT coalesce(string_agg(job, ',' ORDER BY job), '-') FROM sift_internal.maint_queue() WHERE relation = 'days_col'::regclass AND job IN ('compact_l1', 'compact_l2')")
requests=$(sql "$p" 'SELECT sift._test_maint_workers_hold(1) = 1' "${gate[@]}" \
	"INSERT INTO days SELECT DATE '2025-01-03', i, i % 17 FROM generate_series(1, 1024) g(i)" "${gate[@]}" "SELECT sift.maintain('days_col') IS NOT NULL" \
	"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'days_col'::regclass" 'SELECT sift._test_maint_workers_hold(0)') ||
	bail "time slice gate flushes failed"
mapfile -t requests <<<"$requests"
check "flush beside closed-epoch L1 parts of two days queues compact_l2 (${requests[*]:0:3})" test "${requests[*]:0:3}" = 't t compact_l2'
check "flush of a second small L1 part of one day keeps compact_l2 queued (${requests[*]:3:2})" test "${requests[*]:3:2}" = 't compact_l2'
check "the maintenance drains the queue of the time slice index (${requests[*]:5})" test "${requests[*]:5}" = 't 0 0'
check "closed-epoch L1 parts promote to L2 and only the open epoch stays in L1" test "$(sql "$p" "SELECT count(*) FROM sift.parts('days_col') WHERE level = 1")" = 0

rel=pairs
sql "$p" 'CREATE TABLE pairs (id int NOT NULL, v int NOT NULL)' \
	'INSERT INTO pairs SELECT i, i % 17 FROM generate_series(1, 256) g(i)' \
	"CREATE INDEX pairs_col ON pairs USING sift_col (id, v) WITH (key_order = 'id')" >/dev/null || bail "small L1 setup failed"
check "the small L1 fixture starts with one L2" test "$(levels)" = $'t\n0|0|1'
for i in 1 2; do
	insert $((1024 * i - 767)) $((1024 * i + 256)) || bail "small L1 insert $i failed"
	[[ $(flush) == t ]] || bail "small L1 flush $i failed"
done
pair_levels=$(levels; sql "$p" "SELECT bool_and(flags & 16 = 0) FROM sift._test_f2_parts('pairs_col', 1, NULL) WHERE level = 1" \
	"SELECT bool_and(bytes < 256 * 1024) FROM sift.parts('pairs_col') WHERE level = 1") || bail "small L1 summary failed"
check "two unbuilt L1 parts under the floor sit beside the L2 (${pair_levels//$'\n'/ })" test "$pair_levels" = $'t\n0|2|1\nt\nt'
insert 2305 2368 || bail "small L1 gate insert failed"
requests=$(queued_flush 'SELECT sift._test_maint_workers_hold(1) = 1' 'ALTER SYSTEM SET sift.async_maintenance = on' 'SELECT pg_reload_conf()') || bail "small L1 gate flush failed"
sql "$p" 'SELECT sift._test_maint_workers_hold(0)' >/dev/null || bail "maintenance slot release failed"
check "flush beside two small L1 parts queues one L2 compaction (${requests//$'\n'/ })" test "$requests" = $'t\nt\nt\ncompact_l2'
l1_drained() { [[ $(levels) == $'t\n'*'|0|'* ]]; }
check "background maintenance merges the small L1 parts" wait_for l1_drained 60
check "the small L1 parts merge into the L2" test "$(levels)" = $'t\n1|0|1'
finish
