#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

done_testing
node_init scans 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 0
max_parallel_workers_per_gather = 0
maintenance_work_mem = '8MB'
work_mem = '4MB'"
node_start scans || bail "start failed"
sql scans <<'SQL' || bail "extension setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE FUNCTION epoch_stats(OUT active int, OUT registrations bigint, OUT samples bigint, OUT checked bigint,
	OUT conflicts bigint, OUT reader_blocked bigint, OUT replay_blocked bigint, OUT meta_locks bigint, OUT overflows bigint)
AS '$libdir/pg_sift', 'sift_test_f2_epoch_stats' LANGUAGE C;
SQL

gate=7900
lock=$((gate + $(phase SIFT_F2_GATE_SCAN_VIEW)))
log="$(dir scans)/reader.out"
open_scan() {
	sess_say reader "DECLARE c$1 SCROLL CURSOR FOR SELECT id FROM part_$1; MOVE NEXT IN c$1;"
}
observe() {
	local tag=$1 expected=$2
	sess_say reader "SELECT '$tag', active, overflows FROM epoch_stats();"
	wait_for "grep -q '^$tag|' '$log'" 60 || bail "$tag: $(tail -4 "$log")"
	check "$format $tag registrations and overflow transitions" grep -qx "$tag|$expected" "$log"
}
reclaim() {
	local out
	out=$(sql scans "SELECT sift._test_f2_reclaim(rel) FROM monitored" \
		"SELECT string_agg((struct_pending_blocks > 0)::int::text, '' ORDER BY ord)
		 FROM monitored CROSS JOIN LATERAL sift.status(rel)") || bail "reclaim"
	check "$format $1 protects the expected retired pages" test "${out##*$'\n'}" = "$2"
}

for format in 2.0 2.1; do
	sql scans <<SQL >/dev/null || bail "table setup"
SET sift.format_version = '$format';
CREATE TABLE readings(bucket int, id int) PARTITION BY LIST (bucket);
SELECT format('CREATE TABLE part_%s PARTITION OF readings FOR VALUES IN (%s) USING sift_table', i, i)
FROM generate_series(1, 16) i \gexec
INSERT INTO readings SELECT i, generate_series(1,128) FROM generate_series(1,16) i;
VACUUM (FREEZE, ANALYZE) readings;
CREATE VIEW monitored(ord, rel) AS VALUES (1, 'part_1'::regclass), (2, 'part_2'::regclass),
	(9, 'part_9'::regclass), (10, 'part_10'::regclass), (11, 'part_11'::regclass);
SQL
	check "$format physical table versions" test "$(sql scans "SELECT count(*) FROM pg_partition_tree('readings') t
		CROSS JOIN LATERAL sift.status(t.relid) WHERE t.isleaf AND format_major || '.' || format_minor = '$format'")" = 16
	sess_open scans reader
	sess_say reader "BEGIN; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_agg = off;"
	for i in {1..10}; do open_scan "$i"; done
	sess_say reader 'SAVEPOINT tail; DECLARE rest CURSOR FOR SELECT id FROM readings WHERE bucket > 10; MOVE ALL IN rest;'
	observe opened '16|1'
	sess_say reader 'ROLLBACK TO tail;'
	observe ten '10|1'
	sql scans "SELECT sift._test_f2_scopes(rel, 0, 0) FROM monitored" >/dev/null || bail "publish roots"
	reclaim overflow 11111
	sess_say reader 'CLOSE c1; CLOSE c3;'
	observe holes '8|1'
	reclaim holes 11111
	sess_say reader 'MOVE ALL IN c9; FETCH FIRST IN c9; FETCH LAST IN c9;'
	observe rescan '8|1'
	check "$format backward rescan of a live overflow cursor" test "$(grep -B2 '^rescan|' "$log" | head -2)" = $'1\n128'
	tap_tx_hold scans gate "SELECT pg_advisory_lock($lock)"
	sess_say reader "SAVEPOINT undo; SET LOCAL sift.test_phase_gate = $gate; SELECT count(*) FROM part_1;"
	tap_tx_wait_blocked scans || bail "cancelled scan did not capture its root"
	check "$format cancel after capture" test "$(sql scans "SELECT pg_cancel_backend(pid) FROM pg_locks
		WHERE locktype = 'advisory' AND objid = $lock AND NOT granted")" = t
	sess_say reader 'ROLLBACK TO undo;'
	observe cancelled '8|1'
	tap_tx_release gate
	check "$format cancellation reached the reader" grep -q 'canceling statement due to user request' "$log"
	sess_say reader 'CLOSE c10;'
	observe one_left '7|1'
	reclaim one_left 11111
	sess_say reader 'CLOSE c9;'
	observe precise '6|1'
	reclaim precise 01000
	sess_say reader 'SAVEPOINT extra;'
	for i in 1 3 9 10; do open_scan "$i"; done
	observe reopened '10|2'
	sess_say reader 'CLOSE c3; ROLLBACK TO extra;'
	observe rolled_back '6|2'
	sess_say reader 'CLOSE ALL;'
	observe cleared '0|2'
	reclaim cleared 00000
	sess_say reader 'SELECT count(*), sum(id) FROM part_2; COMMIT;'
	sess_close reader
	check "$format same backend can scan after rollback" test "$(tail -1 "$log")" = '128|8256'
	sql scans <<'SQL' >/dev/null || bail "drop tables"
DROP VIEW monitored;
DROP TABLE readings;
SQL
done
