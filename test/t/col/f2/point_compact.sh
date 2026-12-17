#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 8
node_init churn 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.test_limits = 'l0_slab_flush_rows=8'"
node_start churn || bail "start"
sql churn "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE events(id int PRIMARY KEY, category_id int NOT NULL, counter_a int NOT NULL)" \
	"INSERT INTO events SELECT i,i%8,i FROM generate_series(1,16384) i" \
	"VACUUM (FREEZE, ANALYZE) events" \
	"CREATE INDEX events_col ON events USING sift_col(category_id,id,counter_a) WITH (key_order='category_id,id',track_changes='id',preagg='off')" \
	"CREATE INDEX events_pa ON events USING sift_preagg(category_id) WITH (granularity='granule',measures='sum(counter_a)',refresh='async')" >/dev/null || bail "setup"
d=$(dir churn)
cat >"$d/write.sql" <<'SQL'
\set id :client_id * 4096 + random(1,4096)
UPDATE events SET category_id=(category_id+1)%8 WHERE id=:id;
SQL
parity_q="SELECT category_id, count(*), sum(counter_a) FROM events GROUP BY category_id ORDER BY category_id"
init_heap=$(sql churn "SET enable_indexscan=off; SET enable_bitmapscan=off; SET sift.agg_force=off; $parity_q") || bail "init_heap"
sess_open churn snap
sess_say snap "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM events; \echo @@held"
wait_for "grep -q '@@held' '$d/snap.out'" 10 || bail "snap hold"
drained() { [[ $(sql churn "SELECT l0_parts < 24 FROM sift.status('events_col')") == t ]]; }
sample_l0() {
	sql churn "SELECT extract(epoch FROM statement_timestamp()),l0_parts,
		(SELECT string_agg(job || '/' || coalesce(last_skip,'-'),',') FROM sift_internal.maint_queue())
		FROM sift.status('events_col')" || bail "sampling"
}
: >"$d/samples"
waves_drained=0
# Drive 4 concurrent writers in bounded waves and wait for async L0 compaction to drain below
# SIFT_COMPACT_L0_MAX (24) between waves while the repeatable-read snapshot stays pinned.
for wave in 1 2 3 4 5 6 7 8; do
	pgbench -n -h "$(node_sock churn)" -p "$(port churn)" -U postgres -c 4 -j 4 -t 25 \
		-f "$d/write.sql" "$(node_db churn)" >"$d/pgbench.log" 2>&1 &
	PGBENCH_PID=$!
	while kill -0 "$PGBENCH_PID" 2>/dev/null; do
		sample_l0 >>"$d/samples"
	done
	wait "$PGBENCH_PID" || bail "wave $wave: $(tail "$d/pgbench.log")"
	sample_l0 >>"$d/samples"
	if wait_for drained 30; then
		waves_drained=$((waves_drained + 1))
	fi
done
IFS='|' read -r l0_pinned l1_pinned l2_pinned <<<"$(sql churn "SELECT l0_parts, l1_parts, l2_parts FROM sift.status('events_col')")" || bail "status_pinned"
# Verify pinned repeatable-read snapshot parity (heap vs sift_col vs initial) after lossless merges.
sess_say snap "SET LOCAL enable_indexscan=off; SET LOCAL enable_bitmapscan=off; SET LOCAL sift.agg_force=off; \echo @@snap_heap_start
$parity_q;
\echo @@snap_heap_end
SET LOCAL enable_indexscan=on; SET LOCAL enable_bitmapscan=on; SET LOCAL enable_seqscan=off; SET LOCAL sift.agg_force=on; \echo @@snap_col_start
$parity_q;
\echo @@snap_col_end"
wait_for "grep -q '@@snap_col_end' '$d/snap.out'" 10 || bail "snap parity query"
snap_heap=$(sed -n '/^@@snap_heap_start$/,/^@@snap_heap_end$/{//!p;}' "$d/snap.out")
snap_col=$(sed -n '/^@@snap_col_start$/,/^@@snap_col_end$/{//!p;}' "$d/snap.out")
check "pinned snapshot parity matches heap and initial state" test "$snap_heap" = "$init_heap" -a "$snap_col" = "$init_heap"
cur_heap=$(sql churn "SET enable_indexscan=off; SET enable_bitmapscan=off; SET sift.agg_force=off; $parity_q") || bail "cur_heap"
cur_col=$(sql churn "SET enable_seqscan=off; SET sift.agg_force=on; $parity_q") || bail "cur_col"
check "current snapshot parity matches heap while snapshot is pinned" test "$cur_col" = "$cur_heap"
sess_say snap "COMMIT;"
sess_close snap
check "compaction recovers when the snapshot closes" wait_for drained 30
# Crash-restart immediately to verify WAL replay of lossless-merged parts and remapped DVs.
crash churn
node_start churn || bail "restart after crash"
sql churn "SELECT sift.maintain('events_pa')" >/dev/null || bail "maintain derived"
post_heap=$(sql churn "SET enable_indexscan=off; SET enable_bitmapscan=off; SET sift.agg_force=off; $parity_q") || bail "post_heap"
post_col=$(sql churn "SET enable_seqscan=off; SET sift.agg_force=on; $parity_q") || bail "post_col"
post_pa=$(sql churn "SET enable_seqscan=off; SET sift.agg_force=on; SELECT category_id, sum(counter_a) FROM events GROUP BY category_id ORDER BY category_id") || bail "post_pa"
post_heap_sum=$(sql churn "SET enable_indexscan=off; SET enable_bitmapscan=off; SET sift.agg_force=off; SELECT category_id, sum(counter_a) FROM events GROUP BY category_id ORDER BY category_id") || bail "post_heap_sum"
check "post-crash WAL replay parity across heap, sift_col and derived preagg" test "$post_col" = "$post_heap" -a "$post_pa" = "$post_heap_sum"
chk=$(sql churn "SELECT count(*) FROM sift.check('events_col', true)" "SELECT count(*) FROM sift.check('events_pa', true)") || bail "sift.check"
check "sift.check passes on base index and derived lineage after replay" test "$chk" = $'0\n0'
diag "$(grep '^tps' "$d/pgbench.log")"
awk -F'|' 'NR==1{t=$1} $1-t>=s {print "#",s++,$2,$3}' "$d/samples"
peak=$(awk -F'|' '$2>m{m=$2} END{print m+0}' "$d/samples")
check "L0 drained below urgent threshold across all 8 waves under pinned snapshot ($waves_drained/8, l0=$l0_pinned l1=$l1_pinned l2=$l2_pinned)" test "$waves_drained" -eq 8 -a "$l0_pinned" -lt 24
check "L0 stayed below two urgent batches (peak $peak)" test "$peak" -le 48
warnings=$(awk "/don't own a lock of type ExclusiveLock/{n++} END{print n+0}" "$d/postgres.log") || bail "log"
check "no unowned exclusive lock release ($warnings warnings)" test "$warnings" -eq 0
finish
