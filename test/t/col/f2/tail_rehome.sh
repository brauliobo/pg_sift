#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 18
node_init tail 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
maintenance_work_mem = '8MB'
work_mem = '4MB'
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
jit = off"
node_start tail || bail "start"
sql tail <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE events (id bigint PRIMARY KEY, k bigint NOT NULL, amount bigint);
CREATE INDEX events_col ON events USING sift_col (k, id, amount) WITH (key_order = 'k', track_changes = 'id');
SELECT * FROM sift._test_f2_alloc('events_col', 1024) \gset
SELECT sift._test_f2_split_many('events_col', 1, NULL, 79, 1000);
INSERT INTO events SELECT g, g, g % 97 FROM generate_series(1, 79999, 100) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
SELECT sift._test_f2_pack_tails('events_col');
SELECT sift._test_f2_release('events_col', :start, :nblocks_out, 'old');
SELECT sift._test_f2_reclaim('events_col');
CREATE TABLE expected AS SELECT g AS id, g % 97 AS amount FROM generate_series(1, 79999, 100) g;
SQL

check "all partitions have a real part" test "$(sql tail "SELECT count(*) FROM sift._test_f2_partitions('events_col') WHERE nparts > 0")" = 80
relocate="SELECT sift._test_f2_tail_relocate('events_col')"
hw() { sql tail "SELECT high_water FROM sift.space('events_col')"; }
unlocked() { sql tail "SELECT NOT EXISTS (SELECT FROM pg_locks WHERE relation = 'events_col'::regclass AND mode = 'AccessExclusiveLock')"; }
before=$(hw)
scan="SET enable_seqscan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off; SET sift.enable_agg = off"
tap_tx_hold tail scan "BEGIN; $scan; SELECT * FROM events WHERE k = 1"
out=$(sql tail "$relocate" "SELECT windows = 0 AND reason = 'busy' FROM sift._test_f2_rehome_stats()" | tail -1)
tap_tx_release scan
check "an open reader prevents the first window" test "$out" = t

G=47000
RETRY=7303
run_window() {
	local gate=$1 memory=$2
	tap_tx_hold tail barrier "SELECT pg_advisory_lock($((G + $(phase "$gate"))))"
	log="$(dir tail)/$gate.out"
	sql tail "SET maintenance_work_mem = '${memory}MB'" "SET sift.test_phase_gate = $G" "SET sift.test_tail_wait_gate = $RETRY" "$relocate" \
		"SELECT changes, advances > 0, peak_holders, peak_bytes FROM sift._test_f2_rehome_stats()" >"$log" 2>&1 &
	pid=$!
	tap_tx_wait_blocked tail || bail "missing $gate: $(cat "$log")"
}

run_window SIFT_F2_GATE_REHOME_WINDOW 1
check "the first window releases its exclusive lock" test "$(unlocked)" = t
sql tail "SELECT sift._test_f2_split('events_col', part_id, key_lo, 79950) FROM sift._test_f2_partitions('events_col') WHERE key_lo = 79000" >/dev/null || bail "writer"
changed=$(hw)
tap_tx_release barrier
wait "$pid" || bail "concurrent relocation: $(cat "$log")"
check "a committed writer invalidates the survey" grep -q '^1|t|' "$log"
check "the invalidated pass left the writer's high water intact" test "$(hw)" = "$changed"
IFS='|' read -r _ _ holders scratch < <(tail -1 "$log")
check "one MiB admits half a window" test "$holders" = 16 -a "$scratch" -le 1048576

finish_gate=$((G + $(phase SIFT_F2_GATE_REHOME_FINISH)))
tap_tx_hold tail last "SELECT pg_advisory_lock($finish_gate)"
run_window SIFT_F2_GATE_REHOME_WINDOW 8
progress="FROM sift.progress WHERE index = 'events_col'::regclass AND phase = 'rehome'"
IFS='|' read -r backend started done bytes <<<"$(sql tail "SELECT pid, started, segments_done, bytes_written $progress")"
check "the first window reports survey work" test "$done" -gt 0 -a "$done" -le 32 -a "$bytes" -gt 0
tap_tx_hold tail retry "SELECT pg_advisory_lock($RETRY)"
tap_tx_hold tail reader "BEGIN; $scan; SELECT * FROM events WHERE k = 1"
tap_tx_release barrier
wait_for "locate_waiting tail $RETRY || ! kill -0 $pid 2>/dev/null" 30 || bail "missing retry: $(cat "$log")"
check "the next window retries a reader's lock without queueing" locate_waiting tail "$RETRY"
tap_tx_release reader
tap_tx_release retry
wait_for "locate_waiting tail $finish_gate || ! kill -0 $pid 2>/dev/null" 30 || bail "missing final window: $(cat "$log")"
kill -0 "$pid" 2>/dev/null || bail "relocation ended before the final window: $(cat "$log")"
check "the same operation reports progress through the final window" test "$(sql tail "SELECT segments_done > $done AND bytes_written >= $bytes $progress AND pid = $backend AND started = '$started'")" = t
check "the final survey yields before the cut" test "$(unlocked)" = t
surveyed=$(hw)
check "cancel the surveyed operation" test "$(sql tail "SELECT pg_cancel_backend($backend)")" = t
if wait "$pid"; then bail "the cancelled operation completed"; fi
tap_tx_release last
check "cancellation preserved the surveyed high water" test "$(hw)" = "$surveyed"
check "cancellation releases progress" test "$(sql tail "SELECT count(*) $progress")" = 0
check "the interrupted survey released its locks" test "$(unlocked)" = t
sql tail "$relocate" >/dev/null || bail "resume"
check "the stable pass shrinks the file" test "$(hw)" -lt "$before"
query="SELECT id, amount FROM events WHERE k >= 0"
check "the parity query uses the column index" grep -qF 'Bitmap Index Scan on events_col' <<<"$(sql tail "$scan" "EXPLAIN (COSTS OFF) $query")"
check "all live rows match the heap" test "$(sql tail "$scan" \
	"WITH actual AS MATERIALIZED ($query)
	 SELECT NOT EXISTS ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual))")" = t
check "all pages are accounted for" test "$(sql tail "SELECT NOT EXISTS (SELECT FROM sift.check('events_col', true)) AND sift._test_f2_sweep('events_col') = 0")" = t
finish
