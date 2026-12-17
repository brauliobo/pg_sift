#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi
plan 6
node_init idle 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0"
node_start idle || bail "start failed"
sql idle <<'SQL' >/dev/null || bail "fixture failed"
SET sift.async_maintenance = off;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts (id int PRIMARY KEY, event_date date, category_id int, amount int);
INSERT INTO facts SELECT i, date '2025-01-01' + (i-1)/512, i%100, i FROM generate_series(1,16384) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (event_date, id, category_id, amount)
  WITH (key_order = 'event_date, id', time_slice = '1 day', preagg = 'off');
CREATE INDEX pa ON facts USING sift_preagg (category_id) INCLUDE (amount) WITH (granularity = 'granule');
SQL

drained() {
	[[ $(sql idle "SELECT NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation = 'pa'::regclass)
		AND sift_internal.derived_lag('pa') IS NULL") == t ]]
}
heap_vs_pa() {
	local h p
	h=$(sql idle "SET sift.enable_scan = off" "SELECT category_id, sum(amount), count(*) FROM facts GROUP BY category_id ORDER BY category_id")
	p=$(sql idle "SET enable_seqscan = off; SET sift.enable_scan = on" "SELECT category_id, sum(amount), count(*) FROM facts GROUP BY category_id ORDER BY category_id")
	[[ -n $h && $h == "$p" ]]
}

for i in {1..3}; do
	sql idle "SET sift.async_maintenance = off" "DELETE FROM facts WHERE id % 64 = $i" \
		"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "delete failed"
	sql idle "SELECT sift._test_maint_enqueue('pa', 10)" >/dev/null || bail "enqueue failed"
	wait_for drained 5 || bail "refresh did not drain"
	diag "round $i bytes|reusable: $(sql idle "SELECT pg_relation_size('pa'), reusable_bytes FROM sift.status('pa')")"
done
check "idle summary passes consistency checks" test "$(sql idle "SELECT count(*) FROM sift.check('pa')")" = 0
check "idle summary returns excess reusable space without another write" test \
	"$(sql idle "SELECT reusable_bytes * 4 < pg_relation_size('pa') FROM sift.status('pa')")" = t
check "idle summary matches heap answers" heap_vs_pa

# Boundedness: a manual pass when already shrunk does not rewrite the manifest.
mv_before=$(sql idle "SELECT manifest_version FROM sift._test_f2_meta('pa')")
st_idle=$(sql idle "SELECT status FROM sift.maintain('pa')")
mv_after=$(sql idle "SELECT manifest_version FROM sift._test_f2_meta('pa')")
check "idle maintain is bounded when nothing is movable" test "$st_idle|$mv_before" = "done|$mv_after"

# Concurrent readers during a tail move round.
reader_err="$TAPDIR/reader.err"
reader_stop="$TAPDIR/reader.stop"
rm -f "$reader_err" "$reader_stop"
(
	while [[ ! -f $reader_stop ]]; do
		sql idle "SET enable_seqscan = off; SET sift.enable_scan = on" \
			"SELECT sum(amount), count(*) FROM facts" >/dev/null 2>>"$reader_err" || {
			echo "reader query failed" >>"$reader_err"
			break
		}
	done
) &
reader_pid=$!
sql idle "SET sift.async_maintenance = off" "DELETE FROM facts WHERE id % 64 = 4" \
	"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "round 4 delete failed"
sql idle "SELECT sift._test_maint_enqueue('pa', 10)" >/dev/null || bail "round 4 enqueue failed"
wait_for drained 5 || bail "round 4 did not drain"
touch "$reader_stop"
wait "$reader_pid"
diag "round 4 bytes|reusable: $(sql idle "SELECT pg_relation_size('pa'), reusable_bytes FROM sift.status('pa')")"
check "concurrent readers succeed during tail move" test ! -s "$reader_err" -a \
	"$(sql idle "SELECT count(*) FROM sift.check('pa')")" = 0

# Crash-restart WAL replay after tail move and truncation.
crash idle
node_start idle || bail "restart after crash failed"
replay_ok() {
	[[ $(sql idle "SELECT count(*) FROM sift.check('pa')") == 0 &&
	   $(sql idle "SELECT reusable_bytes * 4 < pg_relation_size('pa') FROM sift.status('pa')") == t ]] &&
	heap_vs_pa
}
check "crash-restart WAL replay preserves consistency, size and answers" replay_ok
finish
