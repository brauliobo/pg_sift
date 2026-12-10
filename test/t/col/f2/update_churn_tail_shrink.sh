#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 10
node_init churn 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.maintenance_cost_delay = 0
sift.test_limits = 'f2_granule_rows=256,l0_slab_flush_rows=128,compact_l0_max=1,compact_fanout=1'"
node_start churn || bail "start failed"

out=$(sql churn <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE events (id int PRIMARY KEY, value int NOT NULL);
INSERT INTO events SELECT id, 0 FROM generate_series(1, 8192) id;
CREATE INDEX events_col ON events USING sift_col (id, value sift.col_int4_ops)
WITH (key_order = 'id', track_changes = 'id');
ANALYZE events;
SELECT partitions, seq FROM sift.status('events_col'), sift._test_maint_queue_diag();
SQL
) || bail "setup failed"
IFS='|' read -r partitions seq_before <<<"$out"
check "the index starts with one partition" test "$partitions" = 1

D=$(dir churn)
index_scan="SET enable_seqscan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off"
query="SELECT id, value FROM events WHERE value >= 0 ORDER BY id, value"
tap_tx_hold churn snapshot "BEGIN ISOLATION LEVEL REPEATABLE READ; $index_scan;
	SET sift.enable_agg = off; SELECT count(*) FROM events WHERE value >= 0"

cat >"$D/churn.sql" <<'SQL'
\set first 1 + :client_id * 2048 + :i * 256
UPDATE events SET id = id + 8192, value = value + 1 WHERE id BETWEEN :first AND :first + 255;
\set i :i + 1
SQL
pgbench -n -h "$(node_sock churn)" -p "$(port churn)" -U postgres -c 2 -j 2 -t 8 -D i=0 \
	-f "$D/churn.sql" postgres >"$D/churn.log" 2>&1 || bail "churn failed: $(cat "$D/churn.log")"
out=$(sql churn "SET sift.enable_agg = off; SET sift.enable_col_scan = off" \
	"SELECT count(*), count(*) FILTER (WHERE id > 8192 AND value = 1) FROM events")
check "two writers committed all 4096 tracked key updates" test "$out" = '8192|4096'

# Health only reports a blocked cut when at least 4 MiB is free.
sql churn <<'SQL' >/dev/null || bail "prepare a free tail"
SELECT * FROM sift._test_f2_alloc('events_col', 640) \gset
SELECT sift._test_f2_release('events_col', :start, :nblocks_out, 'none');
SELECT * FROM sift._test_f2_alloc('events_col', 4) \gset
SELECT sift._test_f2_release('events_col', :start, :nblocks_out, 'now');
SELECT sift._test_maint_enqueue('events_col', 8);
SQL
blocked() {
	out=$(sql churn "SELECT shrink_blocked_by, pending_blocks > 0, last_shrink IS NULL,
		EXISTS (SELECT FROM sift.health('events_col') WHERE check_name = 'tail_shrink_blocked')
		FROM sift.space('events_col')") && [[ $out == 'snapshot|t|t|t' ]]
}
check "the open repeatable-read snapshot pins storage and blocks the cut" wait_for blocked 20

tap_tx_release snapshot || bail "snapshot release failed"
# Flush the final partial slab and wake any compaction deferred behind the snapshot.
sql churn <<'SQL' >/dev/null || bail "enqueue final maintenance"
SELECT sift._test_maint_enqueue('events_col', 1);
CREATE FUNCTION pg_temp.enqueue_compact(regclass, int, bigint, int) RETURNS text
LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_enqueue_part';
SELECT pg_temp.enqueue_compact('events_col', 3, min(part_id), 0) FROM sift.parts('events_col');
SQL
drained() {
	out=$(sql churn "SELECT partitions, l0_slabs, l0_parts, l1_parts, l2_parts > 0, maint_failures, pending
		FROM sift.status('events_col'), sift._test_maint_stats()") && [[ $out == '1|0|0|0|t|0|0' ]]
}
check "workers drain L0, L1 and the maintenance queue" wait_for drained 20
out=$(sql churn "SELECT last_shrink IS NOT NULL AND shrink_blocked_by IS NULL
	AND NOT EXISTS (SELECT FROM sift.health('events_col') WHERE check_name = 'tail_shrink_blocked')
	FROM sift.space('events_col')")
check "releasing the snapshot lets the worker truncate the index and clear the blocker" test "$out" = t

# A claim bumps the queue sequence even on backoff. The cluster totals bound every compact_l1 attempt.
out=$(sql churn "SELECT completed, enqueued, seq - $seq_before FROM sift._test_maint_stats(), sift._test_maint_queue_diag()")
read -r runs requests changes <<<"${out//|/ }"
diag "maintenance completed=$runs enqueued=$requests queue sequence advance=$changes"
check "maintenance runs, enqueues and retries stay bounded" \
	test "$runs" -gt 0 -a "$runs" -le 32 -a "$requests" -le 32 -a "$changes" -le 4096

out=$(sql churn "$index_scan" "EXPLAIN (COSTS OFF) $query") || bail "explain failed"
check "the indexed parity query reads through events_col" grep -qF 'Bitmap Index Scan on events_col' <<<"$out"
sql churn "$index_scan" "$query" >"$D/indexed" || bail "indexed read failed"
sql churn "SET sift.enable_col_scan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off;
	SET enable_bitmapscan = off" "$query" >"$D/heap" || bail "heap read failed"
check "every indexed row matches the heap" cmp -s "$D/indexed" "$D/heap"
out=$(sql churn "SELECT count(*) FROM sift.check('events_col', true)")
check "sift.check finds no problems" test "$out" = 0
out=$(node_log churn | awk "/you don't own|TRAP|leaked|ERROR/") || bail "read server log failed"
check "the server log has no lock, pin, or error diagnostics" test -z "$out"
finish
