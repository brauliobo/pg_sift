#!/usr/bin/env bash
# tap: pooled
# Concurrent validation sizes its workers as the planner sizes a parallel scan: a small scan runs serial, a large one
# in parallel, and serial and parallel validations find the same missing rows.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
done_testing
node_init vw 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 2
statement_timeout = '120s'"
node_start vw || bail "start failed"
D=$(dir vw)

sql vw <<'SQL' >/dev/null || bail "fixtures failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE TABLE small (id int PRIMARY KEY, v int NOT NULL);
CREATE TABLE wide (id int PRIMARY KEY, v int NOT NULL, pad text NOT NULL DEFAULT repeat('x', 200));
CREATE TABLE large (id int PRIMARY KEY, v int NOT NULL);
INSERT INTO small SELECT i, i % 97 FROM generate_series(1, 4000) i;
INSERT INTO wide (id, v) SELECT i, i % 97 FROM generate_series(1, 50000) i;
INSERT INTO large SELECT i, i % 97 FROM generate_series(1, 1200000) i;
ANALYZE small, wide, large;
SQL

gate_waiting() {
	[[ $(sql vw "SELECT count(*) FROM pg_locks
		WHERE locktype = 'advisory' AND classid = 20983 AND objid = 8 AND objsubid = 2 AND NOT granted") == 1 ]]
}

# Builds the index of table with workers allowed, rows written while the build waits at its gate; sets line to the validation's line
build() {
	local table=$1 workers=$2 statement=$3 first=$4
	sess_open vw gates
	sess_say gates "SELECT pg_advisory_lock(20983, 8); SELECT 'locked';"
	wait_for "grep -qx locked '$D/gates.out'" 20 || bail "gate lock"
	sess_open vw build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "SET sift.test_build_gate = on; SET client_min_messages = DEBUG1; SET max_parallel_maintenance_workers = $workers; $statement;"
	wait_for gate_waiting 30 || bail "$table build gate: $(tail -5 "$D/build.out")"
	sql vw "DELETE FROM $table WHERE id = $first" "UPDATE $table SET v = v + 1 WHERE id = $((first + 1))" \
		"INSERT INTO $table (id, v) SELECT $((first + 2000000)) + i, i FROM generate_series(0, 1) i" >/dev/null || bail "$table writes"
	sess_say gates "SELECT pg_advisory_unlock(20983, 8);"
	sess_close gates
	sess_close build || bail "$table build: $(tail -5 "$D/build.out")"
	line=$(sed -n "s/^.*sift concurrent validation: //p" "$D/build.out")
}

missing() { sed -n 's/^.*, \([0-9]*\) missing inserted$/\1/p' <<<"$1"; }

matches_heap() {
	[[ $(sql vw "SELECT count(*) FROM sift.check('$2', true)" \
		"SELECT sift_helpers.f2_same('SELECT id, v FROM $1 WHERE v >= 0 ORDER BY id')") == $'0\nsame' ]]
}

build small 2 "CREATE INDEX CONCURRENTLY small_col ON small USING sift_col (id, v)" 1
diag "small: $line"
check "a small scan validates without workers, and inserts the rows written during the build" grep -q '^0 parallel workers, .*, [1-9][0-9]* missing inserted' <<<"$line"
check "... and the index matches the heap" matches_heap small small_col

build wide 2 "CREATE INDEX CONCURRENTLY wide_col ON wide USING sift_col (id, v)" 1
diag "wide: $line, $(sql vw "SELECT pg_relation_size('wide') / current_setting('block_size')::int") blocks"
check "a scan above min_parallel_table_scan_size with too few rows to pay parallel_setup_cost validates without workers" \
	grep -q '^0 parallel workers, ' <<<"$line"
check "... and the index matches the heap" matches_heap wide wide_col

build large 2 "CREATE INDEX CONCURRENTLY large_col ON large USING sift_col (id, v)" 1
diag "large parallel: $line"
check "a large scan validates with workers" grep -q '^[1-9][0-9]* parallel workers, ' <<<"$line"
parallel_missing=$(missing "$line")
check "... and the index matches the heap" matches_heap large large_col

build large 0 "REINDEX INDEX CONCURRENTLY large_col" 11
diag "large serial: $line"
check "the same scan with no workers allowed is serial" grep -q '^0 parallel workers, ' <<<"$line"
check "... and finds as many missing rows as the parallel one" test "$(missing "$line")" -eq "$parallel_missing" -a "$parallel_missing" -gt 0
check "... and the index matches the heap" matches_heap large large_col
finish
