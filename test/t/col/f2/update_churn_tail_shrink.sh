#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 12
node_init churn 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.maintenance_cost_delay = 0
sift.test_limits = 'f2_granule_rows=256,l0_slab_flush_rows=128,compact_l0_max=1,compact_l1_max=1,compact_fanout=1'"
node_start churn || bail "start failed"

out=$(sql churn <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE events (id int PRIMARY KEY, value int NOT NULL);
INSERT INTO events SELECT id, 0 FROM generate_series(1, 8192) id;
CREATE INDEX events_col ON events USING sift_col (id, value sift.col_int4_ops)
WITH (key_order = 'id', track_changes = 'id');
ANALYZE events;
SELECT partitions FROM sift.status('events_col');
SQL
) || bail "setup failed"
check "the index starts with one partition" test "$out" = 1

D=$(dir churn)
index_scan="SET enable_seqscan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off"
query="SELECT id, value FROM events WHERE value >= 0 ORDER BY id, value"
tap_tx_hold churn snapshot "SET application_name = 'snapshot'; BEGIN ISOLATION LEVEL REPEATABLE READ; $index_scan;
	SET sift.enable_agg = off; SELECT count(*) FROM events WHERE value >= 0"

sql churn "SELECT * FROM sift._test_maint_rel_stats('events_col', true)" >/dev/null || bail "start maintenance counters"
# Give later writer batches a free tail to discover.
tap_tx_hold churn writers "SELECT pg_advisory_lock(1)"
cat >"$D/churn.sql" <<'SQL'
\if :i = 2
SELECT pg_advisory_xact_lock_shared(1);
\endif
\set first 1 + :client_id * 2048 + :i * 512
UPDATE events SET id = id + 8192, value = value + 1 WHERE id BETWEEN :first AND :first + 511;
\set i :i + 1
SQL
pgbench -n -h "$(node_sock churn)" -p "$(port churn)" -U postgres -c 2 -j 2 -t 4 -D i=0 \
	-f "$D/churn.sql" postgres >"$D/churn.log" 2>&1 &
writers_pid=$!
tap_tx_wait_blocked churn 2 || bail "writers did not reach the allocation barrier"
out=$(sql churn "SELECT enqueued FROM sift._test_maint_rel_stats('events_col')") || bail "read writer enqueues"
check "writer updates enqueue maintenance for events_col" test "$out" -gt 0

# Health reports a blocked cut once at least 4 MiB is free.
sql churn <<'SQL' >/dev/null || bail "prepare a free tail"
BEGIN;
SELECT * FROM sift._test_f2_alloc('events_col', 640) \gset free_
SELECT * FROM sift._test_f2_alloc('events_col', 4) \gset
SELECT sift._test_f2_extend_file('events_col', greatest(relation_blocks, high_water) + 8) FROM sift.space('events_col');
SELECT sift._test_f2_release('events_col', :free_start, :free_nblocks_out, 'none');
SELECT sift._test_f2_release('events_col', :start, :nblocks_out, 'now');
COMMIT;
SQL
tap_tx_release writers || bail "writer barrier release failed"
wait "$writers_pid" || bail "churn failed: $(cat "$D/churn.log")"
out=$(sql churn "SET sift.enable_agg = off; SET sift.enable_col_scan = off" \
	"SELECT count(*), count(*) FILTER (WHERE id > 8192 AND value = 1) FROM events") || bail "count updated rows"
check "two writers committed all 4096 tracked key updates" test "$out" = '8192|4096'

blocked() {
	out=$(sql churn "SELECT shrink_blocked_by, pending_blocks > 0, last_shrink IS NULL,
		EXISTS (SELECT FROM sift.health('events_col') WHERE check_name = 'tail_shrink_blocked'),
		EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND application_name = 'snapshot'
			AND state = 'idle in transaction' AND backend_xmin IS NOT NULL), relation_blocks
		FROM sift.space('events_col')") && [[ $out == 'snapshot|t|t|t|'* ]]
}
snapshot_blocks_cut() { wait_for blocked 20 && [[ $out == 'snapshot|t|t|t|t|'* ]]; }
check "the open repeatable-read snapshot pins storage and blocks the cut" snapshot_blocks_cut
held_blocks=${out##*|}

tap_tx_release snapshot || bail "snapshot release failed"
drained() {
	out=$(sql churn "SELECT partitions, l0_slabs, l0_parts, l1_parts, l2_parts > 0,
		NOT EXISTS (SELECT FROM sift.activity(true) WHERE relation = 'events_col'::regclass AND kind IN ('queued', 'worker'))
		FROM sift.status('events_col')") && [[ $out == '1|0|0|0|t|t' ]]
}
check "workers drain L0, L1 and the maintenance queue" wait_for drained 20
out=$(sql churn "SELECT last_shrink IS NOT NULL AND shrink_blocked_by IS NULL AND relation_blocks < $held_blocks
	AND NOT EXISTS (SELECT FROM sift.health('events_col') WHERE check_name = 'tail_shrink_blocked')
	FROM sift.space('events_col')") || bail "read tail shrink result"
check "releasing the snapshot lets the worker truncate the index and clear the blocker" test "$out" = t

out=$(sql churn "SELECT attempts, enqueued, failures_total FROM sift._test_maint_rel_stats('events_col'),
	sift.worker_history('events_col')") || bail "read maintenance counters"
IFS='|' read -r attempts enqueued failures <<<"$out"
diag "events_col maintenance attempts=$attempts enqueued=$enqueued failures=$failures"
check "events_col maintenance attempts, enqueues and failures stay bounded" \
	test "$attempts" -gt 0 -a "$attempts" -le 48 -a "$enqueued" -le 32 -a "$failures" -eq 0

out=$(sql churn "$index_scan" "EXPLAIN (COSTS OFF) $query") || bail "explain failed"
check "the indexed parity query reads through events_col" grep -qF 'Bitmap Index Scan on events_col' <<<"$out"
sql churn "$index_scan" "$query" >"$D/indexed" || bail "indexed read failed"
sql churn "SET sift.enable_col_scan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off;
	SET enable_bitmapscan = off" "$query" >"$D/heap" || bail "heap read failed"
read -r indexed_rows < <(wc -l <"$D/indexed")
read -r heap_rows < <(wc -l <"$D/heap")
out="$indexed_rows|$heap_rows"
check "the index and heap each return 8192 rows" test "$out" = '8192|8192'
check "every indexed row matches the heap" cmp -s "$D/indexed" "$D/heap"
out=$(sql churn "SELECT count(*) FROM sift.check('events_col', true)")
check "sift.check finds no problems" test "$out" = 0
out=$(node_log churn | awk "/you don't own|TRAP|leaked|ERROR/") || bail "read server log failed"
check "the server log has no lock, pin, or error diagnostics" test -z "$out"
finish
