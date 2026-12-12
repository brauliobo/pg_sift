#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init churn 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
wal_level = replica
sift.standby_conflicts = off
sift.test_create_format1 = off
sift.test_phase_gate = 43000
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
heap_scan="SET sift.enable_col_scan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off"
query="SELECT id, value FROM events WHERE value >= 0 ORDER BY id, value"
sql churn "SELECT * FROM sift._test_maint_rel_stats('events_col', true)" >/dev/null || bail "start maintenance counters"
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

tap_tx_release writers || bail "writer barrier release failed"
wait "$writers_pid" || bail "churn failed: $(cat "$D/churn.log")"
out=$(sql churn "SET sift.enable_agg = off; SET sift.enable_col_scan = off" \
	"SELECT count(*), count(*) FILTER (WHERE id > 8192 AND value = 1) FROM events") || bail "count updated rows"
check "two writers committed all 4096 tracked key updates" test "$out" = '8192|4096'

drained() {
	out=$(sql churn "SELECT partitions, l0_slabs, l0_parts, l1_parts, l2_parts > 0,
		NOT EXISTS (SELECT FROM sift.activity(true) WHERE relation = 'events_col'::regclass AND kind IN ('queued', 'worker'))
		FROM sift.status('events_col')") && [[ $out == '1|0|0|0|t|t' ]]
}
wait_for drained 20 || bail "maintenance before the tail did not finish: $out"

# Conflicts off, a walsender makes the exclusive cut honor xmin. The receiver itself holds none.
mkdir "$D/wal"
PGAPPNAME=receiver pg_receivewal --no-loop -h "$(node_sock churn)" -p "$(port churn)" -U postgres \
	-D "$D/wal" >"$D/receiver.log" 2>&1 &
receiver_pid=$!
# The cut counts the walsender from the start of replication; catching up to the end of WAL is not needed.
streaming() {
	local n
	n=$(sql churn "SELECT count(*) FROM pg_stat_replication
		WHERE application_name = 'receiver' AND state IN ('catchup', 'streaming')")
	[[ $n == 1 ]]
}
wait_for streaming 20 || bail "WAL receiver did not start: $(tail -n 15 "$D/receiver.log")"

# A directory of 160 partitions, one part list each, five relocation windows: reusable room below an extent that ends the file.
wide=$(sql churn <<'SQL'
CREATE TABLE wide (id bigint, label text, a bigint, b bigint) WITH (autovacuum_enabled = false);
CREATE INDEX wide_col ON wide USING sift_col (id, label, a, b) WITH (key_order = 'id');
SELECT * FROM sift._test_f2_alloc('wide_col', 64) \gset hole_
SELECT count(*) FROM sift._test_f2_split_many('wide_col', 1, NULL, 159, 1000) \gset
SELECT count(*) FROM sift._test_f2_partitions('wide_col'),
	LATERAL sift._test_f2_add_part('wide_col', part_id, key_lo, 40, coalesce(key_lo, 0) + 10, part_id * 1000, 0, 1) \gset
SELECT * FROM sift._test_f2_alloc('wide_col', 64) \gset pin_
SELECT sift._test_f2_release('wide_col', :hole_start, :hole_nblocks_out, 'old') AS released \gset
SELECT sift._test_f2_reclaim('wide_col') AS reclaimed \gset
SELECT :pin_start, :pin_nblocks_out;
SQL
) || bail "build the wide directory"
IFS='|' read -r wide_pin wide_pin_blocks <<<"$wide"

# Opened before the tail is released. A snapshot only: an xmin, no xid, and no lock on the heap or the index.
sess_open churn snapshot
sess_say snapshot "\\set ON_ERROR_STOP on
SET application_name = 'snapshot'; BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_current_snapshot();
\\echo snapshot_ready"
wait_for "grep -qx snapshot_ready '$D/snapshot.out'" 30 || bail "snapshot was not taken"

tap_tx_hold churn locker "BEGIN; $index_scan; DECLARE holdcur CURSOR FOR SELECT id FROM events WHERE value >= 0;
	FETCH 1 FROM holdcur"
# Leave room below the quarantined extent for extent-list pages during the cut.
tail=$(sql churn <<'SQL'
BEGIN;
SELECT * FROM sift._test_f2_alloc('events_col', 256) \gset reserve_
SELECT * FROM sift._test_f2_alloc('events_col', 640) \gset
SELECT sift._test_f2_release('events_col', :reserve_start, :reserve_nblocks_out, 'old') AS released \gset
SELECT sift._test_f2_reclaim('events_col') AS reclaimed \gset
SELECT sift._test_f2_release('events_col', :start, :nblocks_out, 'now') AS released \gset
SELECT greatest(relation_blocks, high_water) AS hw FROM sift.space('events_col') \gset
SELECT sift._test_f2_extend_file('events_col', :hw + 8) AS extended \gset
SELECT :start, :start + :nblocks_out, pg_current_xact_id();
COMMIT;
SQL
) || bail "prepare quarantined tail"
IFS='|' read -r tail_start tail_end release_xid <<<"$tail"

out=$(sql churn "SELECT lock_skipped FROM sift._test_f2_tail_shrink('events_col')") || bail "locked cut failed"
[[ $out == t ]] || bail "the index cursor did not skip the cut: $out"
tap_tx_release locker || bail "locker release failed"

unlocked_cut() {
	cut=$(sql churn "SELECT lock_skipped, file_blocks, blocks_truncated FROM sift._test_f2_tail_shrink('events_col')") || bail "cut failed"
	out=$cut
	[[ $cut == f\|* ]]
}

snapshot_blocks_cut() {
	local cut blocks truncated pinned
	wait_for unlocked_cut 20 || return
	IFS='|' read -r blocks truncated <<<"${cut#*|}"
	pinned=$(sql churn "SELECT age(a.backend_xmin) >= age(d.quarantine_min_safexid::xid)
			AND age(a.backend_xmin) >= age(d.standby_horizon_xid::xid)
			AND d.standby_horizon_xid <= '$release_xid'::xid8
			AND d.quarantine_blocks >= $((tail_end - tail_start)),
		(SELECT count(*) FROM pg_locks WHERE pid = a.pid
			AND relation IN ('events'::regclass, 'events_col'::regclass))
		FROM pg_stat_activity a, sift_internal.shrink_detail('events_col') d
		WHERE a.datname = current_database() AND a.application_name = 'snapshot'
			AND a.state = 'idle in transaction'
			AND a.backend_xmin IS NOT NULL AND a.backend_xid IS NULL") || return
	out="$cut|$pinned"
	[[ $pinned == 't|0' ]] && ((blocks >= tail_end && truncated > 0))
}
check "the repeatable-read snapshot holds the quarantined tail through an unlocked cut" snapshot_blocks_cut

# The snapshot also holds a tail the wide directory releases: one relocation step reads at most two windows of part lists.
out=$(sql churn <<SQL
SELECT sift._test_f2_release('wide_col', $wide_pin, $wide_pin_blocks, 'now') AS released \\gset
SELECT sift._test_f2_partlist_reads() AS reads \\gset
SELECT sift._test_f2_tail_relocate('wide_col', true) AS blocks \\gset
SELECT sift._test_f2_partlist_reads() - :reads, quarantine_blocks >= $wide_pin_blocks FROM sift_internal.shrink_detail('wide_col');
SQL
) || bail "relocation step on the wide directory failed"
IFS='|' read -r wide_reads wide_pinned <<<"$out"
diag "wide directory: part lists read by one relocation step=$wide_reads"
check "a relocation step under the held snapshot reads a bounded window of the directory" \
	test "$wide_pinned" = t -a "$wide_reads" -ge 1 -a "$wide_reads" -le 64

out=$(sql churn "UPDATE events SET value = 2 WHERE id = 12288 RETURNING value") || bail "update the last key"
[[ $out == 2 ]] || bail "the last key did not change: $out"
sess_say snapshot "$index_scan; SET sift.enable_agg = off;
EXPLAIN (COSTS OFF) $query;
CREATE TEMP TABLE indexed_snapshot AS $query;
$heap_scan;
CREATE TEMP TABLE heap_snapshot AS $query;
SELECT 'snapshot_diff', (SELECT count(*) FROM heap_snapshot),
	(SELECT value FROM heap_snapshot WHERE id = 12288), count(*) FROM (
	(TABLE indexed_snapshot EXCEPT ALL TABLE heap_snapshot) UNION ALL
	(TABLE heap_snapshot EXCEPT ALL TABLE indexed_snapshot)) d;
\\echo snapshot_checked"
wait_for "grep -qx snapshot_checked '$D/snapshot.out'" 30 || bail "snapshot read failed: $(cat "$D/snapshot.out")"
snapshot_matches() {
	grep -qF 'Bitmap Index Scan on events_col' "$D/snapshot.out" && grep -qxF 'snapshot_diff|8192|1|0' "$D/snapshot.out"
}
check "the held snapshot reads every row through events_col after the cut" snapshot_matches
tap_tx_hold churn truncate_gate "SELECT pg_advisory_lock($((43000 + $(phase SIFT_F2_GATE_TRUNCATE))))"
sess_say snapshot "COMMIT;"
sess_close snapshot || bail "snapshot release failed"

sql churn "SELECT sift._test_maint_enqueue('events_col', 8)" >/dev/null || bail "request tail cut"
worker_at_truncate() {
	out=$(sql churn "SELECT EXISTS (SELECT FROM sift.activity(true) a JOIN pg_locks l USING (pid)
		WHERE a.kind = 'worker' AND a.job = 'tail_shrink' AND a.wait_event = 'advisory'
			AND l.relation = 'events_col'::regclass AND l.mode = 'AccessExclusiveLock' AND l.granted)") && [[ $out == t ]]
}
wait_for worker_at_truncate 30 || bail "worker did not reach the truncate gate"
tap_tx_release truncate_gate || bail "truncate gate release failed"
check "workers drain L0, L1 and the maintenance queue" wait_for drained 20
out=$(sql churn "SELECT last_shrink IS NOT NULL AND shrink_blocked_by IS NULL AND relation_blocks < $tail_end AND relation_blocks = high_water
		AND (quarantine_blocks = 0 OR quarantine_min_safexid > '$release_xid'::xid8), relation_blocks, high_water
	FROM sift.space('events_col'), sift_internal.shrink_detail('events_col')") || bail "read tail shrink result"
IFS='|' read -r shrunk blocks hw <<<"$out"
diag "tail_start=$tail_start relation_blocks=$blocks high_water=$hw"
check "releasing the snapshot lets the worker truncate the index and clear the blocker" test "$shrunk" = t
kill "$receiver_pid"
wait "$receiver_pid" || :

out=$(sql churn "SELECT attempts, enqueued, failures_total FROM sift._test_maint_rel_stats('events_col'),
	sift.worker_history('events_col')") || bail "read maintenance counters"
IFS='|' read -r attempts enqueued failures <<<"$out"
diag "events_col maintenance attempts=$attempts enqueued=$enqueued failures=$failures"
check "events_col maintenance attempts, enqueues and failures stay bounded" \
	test "$attempts" -gt 0 -a "$attempts" -le 48 -a "$enqueued" -le 32 -a "$failures" -eq 0

out=$(sql churn "$index_scan" "EXPLAIN (COSTS OFF) $query") || bail "explain failed"
check "the indexed parity query reads through events_col" grep -qF 'Bitmap Index Scan on events_col' <<<"$out"
sql churn "$index_scan" "$query" >"$D/indexed" || bail "indexed read failed"
sql churn "$heap_scan" "$query" >"$D/heap" || bail "heap read failed"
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
