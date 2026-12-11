#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
plan 7
node_init jscan 0 "max_worker_processes = 8
max_parallel_workers = 2
autovacuum = off
sift.test_create_format1 = off"
node_start jscan || bail "start failed"
sql jscan "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

read_scope="SELECT count(*), sum(v) FROM facts f JOIN pairs p ON p.a = f.a WHERE p.g = 5"
build() {
	local rows=$1 workers=$2 out

	sql jscan >/dev/null <<SQL
DROP TABLE IF EXISTS facts, pairs;
CREATE TABLE pairs (a int, g int NOT NULL, pad text, PRIMARY KEY(a,g), UNIQUE(g,a)) WITH (fillfactor = 75);
INSERT INTO pairs SELECT i, i % 64, 'x' FROM generate_series(1,$rows) i;
UPDATE pairs SET pad = 'y' WHERE a = 5;
CREATE TABLE facts (id int, a int, g int, d date, v int);
INSERT INTO facts SELECT i, (i * 31) % 1024 + 1, i % 64, date '2025-01-01' + i % 16, i % 10
FROM generate_series(1,8192) i;
VACUUM (FREEZE, ANALYZE) facts;
ANALYZE pairs;
SQL
	out=$(sql jscan 2>&1 <<SQL
SET client_min_messages = debug1;
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = $workers;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE INDEX CONCURRENTLY facts_scope ON facts USING sift_col (id,a,g,d,v)
WITH (scope = 'left_key: a -> pairs(a,g); right_key: g -> pairs(g,a) max_multiplicity(128)');
SQL
	) || { diag "$out"; bail 'concurrent build failed'; }
	COUNTERS=$(sed -n 's/.*sift scope journal validation: //p' <<<"$out")
	diag "$rows pairs, $workers requested workers: $COUNTERS"
}

verify() {
	[[ $(sql jscan "SELECT count(*) FROM pg_index WHERE indrelid = 'pairs'::regclass AND indisvalid" \
		"SELECT count(*) FROM sift.check('pairs_a_g_sift_journal', true)" \
		"SELECT count(*) FROM sift.check('pairs_g_a_sift_journal', true)") == $'4\n0\n0' ]]
}

parity() {
	sql jscan <<SQL
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) $read_scope;
CREATE TEMP TABLE accelerated AS $read_scope;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_seqscan = on;
CREATE TEMP TABLE stock AS $read_scope;
SELECT count(*) FROM (
	(TABLE accelerated EXCEPT ALL TABLE stock)
	UNION ALL
	(TABLE stock EXCEPT ALL TABLE accelerated)
) diff;
SQL
}

for rows in 4096 8192; do
	build "$rows" 2
	check "two journals share one scan and two workers at $rows pairs" \
		test "$COUNTERS" = "pairs_heap_scans=1 workers_launched=2 rows_examined=$rows journals=2"
	check "both journals cover the pairs heap at $rows pairs" verify
done
track_seal jscan facts_scope
result=$(parity) || bail "parity query failed"
check "the aggregate reads the stored scope summary" grep -q 'Scope Source: Stored summary' <<<"$result"
check "bidirectional EXCEPT ALL matches the stock plan" test "${result##*$'\n'}" = 0
build 4096 0
check "serial validation shares the same single scan" \
	test "$COUNTERS" = 'pairs_heap_scans=1 workers_launched=0 rows_examined=4096 journals=2'
finish
