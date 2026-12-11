#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
done_testing
node_init ranges 0 "autovacuum = off
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0
statement_timeout = '60s'"
node_start ranges || bail "start"
D=$(dir ranges)

sql ranges <<'SQL' >/dev/null || bail "fixtures"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_visibility;
CREATE TABLE sparse (id int, amount int, note int, pad text) WITH (fillfactor = 70, parallel_workers = 2);
CREATE TABLE dirty (LIKE sparse) WITH (fillfactor = 70, parallel_workers = 2);
INSERT INTO sparse SELECT i, i % 97, 0, repeat('x', 140) FROM generate_series(1, 12000) i;
INSERT INTO dirty SELECT * FROM sparse;
VACUUM (FREEZE, ANALYZE) sparse, dirty;
ALTER TABLE sparse ALTER COLUMN pad SET STORAGE PLAIN;
UPDATE sparse SET note = 1 WHERE id IN (1, 41, 81);
UPDATE dirty SET note = 1;
SQL

temp_bytes() { sql ranges "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()"; }
heap_blocks() { sql ranges "SELECT pg_relation_size('$1') / current_setting('block_size')::int"; }
gate_waiting() {
	[[ $(sql ranges "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory'
		AND classid = 20983 AND objid = $1 AND objsubid = 2 AND NOT granted") == 1 ]]
}

capture() {
	local table=$1 limit=$2 before=$3
	local pages selected main workers total temp
	pages=$(heap_blocks "$table") || bail "heap size"
	read -r main selected < <(sed -n 's/^.*sift validation candidates: main_fork_blks=\([0-9]*\) blocks_selected=\([0-9]*\)$/\1 \2/p' "$D/build.out") || bail "candidate block stats"
	workers=$(sed -n 's/^.*sift concurrent validation: \([0-9]*\) parallel workers,.*/\1/p' "$D/build.out")
	total=$(sed -n 's/^.*sift validation counters: blocks=\([0-9]*\) leader_scans=.*$/\1/p' "$D/build.out")
	temp=$(temp_bytes) || bail "temp stats"
	diag "$table main_fork_blks=$main/$pages blocks_selected=$selected total_validation_blks=$total temp_bytes=$((temp - before)) workers_launched=$workers"
	check "$table scans at most ${limit}% of the heap for missing TIDs" \
		test "$((100 * main))" -le "$((limit * pages))"
	check "$table validation launches workers and uses zero temp bytes" test "${workers:-0}" -gt 0 -a "$temp" -eq "$before"
	if [[ $table == sparse ]]; then
		check "sparse total validation fetches stay within 10% of the heap" test "$((100 * total))" -le "$((10 * pages))"
	else
		check "the all-dirty control visits every heap block" test "$selected" -eq "$pages"
	fi
}

out=$(sql ranges "SELECT all_visible >= 0.98 * pg_relation_size('sparse') / current_setting('block_size')::int
	FROM pg_visibility_map_summary('sparse')") || bail "count initial dirty pages"
check "at least 98% of the sparse heap starts all-visible" test "$out" = t

build_pages=$(heap_blocks sparse) || bail "build heap extent"
sess_open ranges gate
sess_say gate "SELECT pg_advisory_lock(20983, 8), pg_advisory_lock(20983, 20); SELECT 'locked';"
wait_for "grep -qx locked '$D/gate.out'" 20 || bail "take build gates"
before=$(temp_bytes) || bail "temp stats"
sess_open ranges build
sess_say build '\set ON_ERROR_STOP on'
sess_say build "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET client_min_messages = DEBUG1;
	SET maintenance_work_mem = '1MB'; SET sift.test_limits = 'f2_granule_rows=256';
	CREATE INDEX CONCURRENTLY sparse_col ON sparse USING sift_col (id, amount, note)
	  WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
	SELECT 'finished';"
wait_for "gate_waiting 8" 20 || bail "phase 1 gate"
out=$(sql ranges <<'SQL'
SELECT ctid::text AS original FROM sparse WHERE id = 121 \gset
UPDATE sparse SET amount = 501, pad = repeat('y', 3500) WHERE id = 121;
SELECT split_part(ctid::text, ',', 1) <> split_part(:'original', ',', 1) FROM sparse WHERE id = 121;
DELETE FROM sparse WHERE id = 161;
INSERT INTO sparse VALUES (12001, 502, 0, repeat('z', 1700));
SQL
) || bail "pre-ready DML"
check "pre-ready UPDATE moves the tuple to a different block" test "$out" = t
check "pre-ready writes extend the heap past the build extent" test "$(heap_blocks sparse)" -gt "$build_pages"
sess_say gate "SELECT pg_advisory_unlock(20983, 8);"
wait_for "gate_waiting 20" 20 || bail "phase 2 gate"
out=$(sql ranges "SELECT indisready AND NOT indisvalid FROM pg_index WHERE indexrelid = 'sparse_col'::regclass") || bail "readiness"
check "writers see the ready index during validation" test "$out" = t
sql ranges "UPDATE sparse SET amount = 503, pad = repeat('u', 3500) WHERE id = 201" \
	"DELETE FROM sparse WHERE id = 241" \
	"INSERT INTO sparse VALUES (12002, 504, 0, repeat('v', 1700))" >/dev/null || bail "post-ready DML"
sess_close gate
sess_close build
grep -qx finished "$D/build.out" || bail "sparse CIC: $(tail -20 "$D/build.out")"
capture sparse 10 "$before"

parity=$(sql ranges <<'SQL'
CREATE TABLE oracle AS TABLE sparse;
CREATE INDEX oracle_col ON oracle USING sift_col (id, amount, note)
  WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
ANALYZE sparse, oracle;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT id, amount, note FROM sparse WHERE id > 0;
EXPLAIN (COSTS OFF) SELECT id, amount, note FROM oracle WHERE id > 0;
CREATE TEMP TABLE got AS SELECT id, amount, note FROM sparse WHERE id > 0;
CREATE TEMP TABLE want AS SELECT id, amount, note FROM oracle WHERE id > 0;
SELECT count(*) = 12000 AND count(DISTINCT id) = 12000
  AND count(*) FILTER (WHERE (id, amount) IN ((121,501), (12001,502), (201,503), (12002,504))) = 4
  AND count(*) FILTER (WHERE id IN (161,241)) = 0 FROM got;
SELECT NOT EXISTS (TABLE got EXCEPT ALL TABLE want) AND NOT EXISTS (TABLE want EXCEPT ALL TABLE got);
SQL
) || bail "index parity"
check "concurrent query uses its Sift index" grep -q 'sparse_col' <<<"$parity"
check "non-concurrent oracle uses its Sift index" grep -q 'oracle_col' <<<"$parity"
check "index plans have exact bidirectional EXCEPT ALL parity and each moved row appears once" test "$(tail -2 <<<"$parity")" = $'t\nt'

before=$(temp_bytes) || bail "temp stats"
sess_open ranges build
sess_say build '\set ON_ERROR_STOP on'
sess_say build "LOAD 'pg_sift'; SET client_min_messages = DEBUG1; SET maintenance_work_mem = '1MB';
	SET sift.test_limits = 'f2_granule_rows=256';
	CREATE INDEX CONCURRENTLY dirty_col ON dirty USING sift_col (id, amount, note) WITH (key_order = 'id', preagg = 'off');
	SELECT 'finished';"
sess_close build
grep -qx finished "$D/build.out" || bail "all-dirty CIC: $(tail -20 "$D/build.out")"
capture dirty 105 "$before"
finish
