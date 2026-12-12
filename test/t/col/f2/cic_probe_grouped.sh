#!/usr/bin/env bash
# tap: pooled
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
done_testing
node_init probe 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start probe || bail "start failed"
D=$(dir probe)

sql probe <<'SQL' >/dev/null || bail "fixtures failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_visibility;
CREATE TABLE events (id int, bucket int, note int, padding text) WITH (fillfactor = 70);
CREATE INDEX events_hot_key ON events (bucket) WHERE bucket < 0;
INSERT INTO events
SELECT i, (i * 7919) % 16381, 0, repeat('x', 96) FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) events;
SQL

PROBE=$((7000 + $(phase SIFT_F2_GATE_CIC_PROBE)))

gated() {
	[[ $(sql probe "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory'
		AND classid = $1 AND objid = $2 AND objsubid = $3 AND NOT granted") == 1 ]]
}

sess_open probe locks
sess_say locks "SELECT pg_advisory_lock(20983, 8), pg_advisory_lock($PROBE); SELECT 'locked';"
wait_for "grep -qx locked '$D/locks.out'" 30 || bail "fixture locks failed"

sess_open probe build
sess_say build "\set ON_ERROR_STOP on"
sess_say build "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET sift.test_phase_gate = 7000;
SET client_min_messages = debug1;
SET maintenance_work_mem = '1MB'; SET sift.test_limits = 'f2_granule_rows=64,probe_batch_bytes=64';
CREATE INDEX CONCURRENTLY events_col ON events USING sift_col (bucket, id)
	WITH (key_order = 'bucket, id', track_changes = 'ctid', preagg = 'off');
SELECT 'probe|' || vm_pages_read || '|' || heap_pages_read || '|' || batches || '|' || dead_found
	|| '|' || slab_rows_offered FROM sift._test_f2_probe_stats(), sift._test_f2_vac_stats();"

wait_for "gated 20983 8 2" 30 || bail "build did not finish its first scan"
moves=$(sql probe <<'SQL'
CREATE TEMP TABLE roots AS SELECT id, ctid AS old_tid FROM events WHERE id IN (SELECT i * 97 FROM generate_series(1, 64) i) OR id BETWEEN 65 AND 128;
BEGIN;
UPDATE events SET note = note + 1 WHERE id IN (SELECT i * 97 FROM generate_series(1, 64) i) AND id <> 97;
SELECT pg_stat_get_xact_tuples_hot_updated('events'::regclass);
COMMIT;
UPDATE events SET bucket = bucket + 20000, padding = CASE WHEN id = 65 THEN repeat('y', 4000) ELSE padding END
WHERE id BETWEEN 65 AND 128;
SELECT count(*) FROM events JOIN roots USING (id)
WHERE id BETWEEN 65 AND 128 AND (old_tid::text::point)[0] <> (events.ctid::text::point)[0];
SQL
) || bail "pre-ready writes failed"
readarray -t writes <<<"$moves"
hot=${writes[0]} moved=${writes[1]}
diag "Pre-ready updates: HOT=$hot, moved=$moved"
check "the pre-ready updates change physical TIDs, including cross-page moves" test "$hot" -eq 63 -a "$moved" -gt 0
sess_say locks "SELECT pg_advisory_unlock(20983, 8);"

wait_for "gated 0 $PROBE 1" 30 || bail "build did not reach validation"
sql probe "INSERT INTO events VALUES (20001, 42, 1, ''), (20002, 42, 2, '')" >/dev/null || bail "slab insert failed"
check "the ready index has a slab when validation starts" test "$(sql probe 	"SELECT bool_or(has_slab) FROM sift._test_f2_partitions('events_col')")" = t
dirty=$(sql probe "SELECT count(*) FROM pg_visibility_map('events') WHERE NOT all_visible") || bail "visibility map read failed"
sess_close locks
sess_close build || bail "CIC failed: $(tail -20 "$D/build.out")"
IFS='|' read -r marker vm pages batches dead slab < <(sed -n '/^probe|/p' "$D/build.out")
[[ $marker == probe ]] || bail "missing probe stats"
diag "CIC: VM pages=$vm, heap visits=$pages, dirty blocks=$dirty, batches=$batches, dead=$dead, slab rows offered=$slab"
check "the probe reads the single VM page once" test "$vm" -eq 1
check "tiny batches visit each candidate heap page once" test "$pages" -gt 0 -a "$pages" -le "$((dirty + 1))"
check "validation catches old versions without offering post-ready slab rows" test "$dead" -eq 64 -a "$slab" -eq 0

parity() {
	out=$(sql probe <<'SQL'
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
CREATE TEMP TABLE expected AS SELECT id, bucket FROM events WHERE bucket >= 0;
SET sift.enable_col_scan = on;
SET enable_bitmapscan = on;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT id, bucket FROM events WHERE bucket >= 0;
CREATE TEMP TABLE actual AS SELECT id, bucket FROM events WHERE bucket >= 0;
SELECT NOT EXISTS (SELECT * FROM expected EXCEPT ALL SELECT * FROM actual)
   AND NOT EXISTS (SELECT * FROM actual EXCEPT ALL SELECT * FROM expected);
SQL
	) || return
	[[ $out == *"events_col"* && $out == *$'\nt' ]]
}

check "the Sift index returns the same multiset as the stock heap scan" parity

recovery=$(sql probe <<'SQL'
SET maintenance_work_mem = '1MB';
SET sift.test_limits = 'probe_batch_bytes=64';
SELECT format('ALTER TABLE events DISABLE TRIGGER %I', tgname)
FROM pg_trigger WHERE tgrelid = 'events'::regclass AND tgfoid = 'sift.col_track_old_rows'::regproc
\gexec
DELETE FROM events WHERE id IN (130, 20001);
SELECT format('ALTER TABLE events ENABLE ALWAYS TRIGGER %I', tgname)
FROM pg_trigger WHERE tgrelid = 'events'::regclass AND tgfoid = 'sift.col_track_old_rows'::regproc
\gexec
SELECT sift._test_f2_track_seal_step('events_col', false, NULL);
SELECT batches, heap_pages_read, dead_found, vm_pages_read,
	pg_relation_size('events') / current_setting('block_size')::int
FROM sift._test_f2_probe_stats(true);
SELECT sift._test_f2_track_seal_step('events_col', false, NULL);
SELECT batches FROM sift._test_f2_probe_stats(true);
SQL
) || bail "recovery probe failed"
readarray -t seal <<<"$recovery"
IFS='|' read -r passes visits found vm total <<<"${seal[1]}"
diag "Recovery: batches=$passes, heap visits=$visits, heap blocks=$total, dead=$found, VM pages=$vm, repeat batches=${seal[3]}"
check "the changed witness probes once and the recorded witness needs no second probe" \
	test "${seal[0]}|${seal[2]}|${seal[3]}|$passes|$found|$vm" = 'done|done|0|1|2|0'
check "recovery visits each candidate heap page once" test "$visits" -gt 0 -a "$visits" -le "$total"
check "recovery removes the unheard delete from the index" parity

sql probe <<'SQL' >/dev/null || bail "moved-row fixtures failed"
CREATE TABLE moved (id int PRIMARY KEY, g int, v int) WITH (fillfactor = 70);
INSERT INTO moved SELECT i, i % 10, i FROM generate_series(1, 512) i;
CREATE INDEX moved_col ON moved USING sift_col (id, g, v);
VACUUM (FREEZE, ANALYZE) moved;
SQL

sess_open probe move_locks
sess_say move_locks "SELECT pg_advisory_lock(20983, 8), pg_advisory_lock(20983, 20); SELECT 'locked';"
wait_for "grep -qx locked '$D/move_locks.out'" 20 || bail "moved-row gate locks failed"
sess_open probe reindex
sess_say reindex "\\set ON_ERROR_STOP on"
sess_say reindex "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET client_min_messages = debug1;
REINDEX INDEX CONCURRENTLY moved_col;"
wait_for "gated 20983 8 2" 20 || bail "reindex did not finish its first scan"
sess_open probe writer
sess_say writer "\\set ON_ERROR_STOP on"
sess_say writer "BEGIN; UPDATE moved SET v = v WHERE false; SELECT 'holding';"
wait_for "grep -qx holding '$D/writer.out'" 20 || bail "writer did not lock the table"
sess_say move_locks "SELECT pg_advisory_unlock(20983, 8);"

waits_for_writer() {
	[[ $(sql probe "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
		WHERE l.locktype = 'virtualxid' AND NOT l.granted AND a.query LIKE 'REINDEX INDEX CONCURRENTLY moved_col%'") == 1 ]]
}

wait_for waits_for_writer 20 || bail "the ready copy did not wait for the writer"
sess_say writer "UPDATE moved SET v = v + 1 WHERE id IN (5, 257, 510); COMMIT;"
sess_close writer || bail "moved-row writes failed"
wait_for "gated 20983 20 2" 20 || bail "reindex did not reach validation"
extents=$(sql probe "SELECT count(*) FROM sift.col_extents('moved_col_ccnew') WHERE what = 'col_delta'") || bail "extent query failed"
check "the ready copy received column delta moves" test "$extents" -gt 0
sess_close move_locks
sess_close reindex || bail "REINDEX failed: $(tail -20 "$D/reindex.out")"
inserted=$(sed -n 's/.*sift concurrent validation: .*, \([0-9]*\) missing inserted/\1/p' "$D/reindex.out")
check "validation inserts no moved rows (inserted=$inserted)" test "$inserted" = 0

moved_parity() {
	local heap free
	heap=$(sql probe "SET sift.enable_agg = off; SET sift.enable_col_scan = off; SELECT count(*) || ':' || sum(v) FROM moved") || return
	free=$(sql probe "SET sift.enable_agg = on; SET sift.agg_force = on; SELECT count(*) || ':' || sum(v) FROM moved") || return
	out="Sift=$free heap=$heap"
	[[ $free == "$heap" ]]
}

check "heap-free results include each moved row once" moved_parity
sql probe "DELETE FROM moved WHERE id IN (5, 257, 510)" >/dev/null || bail "moved-row deletes failed"
check "heap-free results agree after deleting the moved rows" moved_parity

finish
