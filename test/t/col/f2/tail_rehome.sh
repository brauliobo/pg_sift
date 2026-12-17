#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 24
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
step_busy=$(sql tail "CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool) LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step'" \
	"SELECT busy FROM pg_temp.budgeted_step('events_col', 8, 0)" | tail -1)
tap_tx_release scan
check "an open reader prevents the first window" test "$out" = t
check "tail shrink worker step reports busy instead of dropping when first rehome window is locked" test "$step_busy" = t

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

# Unified tail eligibility: metadata-heavy 3-5% suffix is admitted while interior-only free space is rejected.
sql tail <<'SQL' >/dev/null || bail "meta_tail setup"
CREATE TABLE meta_tail (id int, v int) WITH (autovacuum_enabled = false);
INSERT INTO meta_tail SELECT g, g % 100 FROM generate_series(1, 2000) g;
CREATE INDEX meta_tail_col ON meta_tail USING sift_col (id, v);
CREATE TABLE meta_tail_pins (start_blk int, nblocks int);
INSERT INTO meta_tail_pins SELECT start, nblocks_out FROM sift._test_f2_alloc('meta_tail_col', 512);
-- Allocate metadata pages so a new metadata slab (~3-5% of file) sits at the tail, then release only those metadata pages.
CREATE TEMP TABLE meta_blks AS SELECT sift._test_f2_meta_alloc('meta_tail_col') AS blk FROM generate_series(1, 48);
SELECT count(sift._test_f2_release('meta_tail_col', blk, 1, 'old')) FROM meta_blks;
SELECT sift._test_f2_reclaim('meta_tail_col');
SQL

meta_diag=$(sql tail "SELECT reusable_blocks, pending_blocks, high_water, relation_blocks FROM sift.space('meta_tail_col')")
diag "meta_tail before: $meta_diag"
check "metadata-heavy 3-5% suffix is admitted by background tail eligibility" \
	test "$(sql tail "CREATE FUNCTION pg_temp.req(regclass, int, bool DEFAULT false) RETURNS int AS '\$libdir/pg_sift', 'sift_test_f2_policy' LANGUAGE C STRICT" "SELECT pg_temp.req('meta_tail_col', 8)")" = 1
trunc_meta=$(sql tail "SELECT blocks_truncated >= 4 AND NOT lock_skipped FROM sift._test_f2_tail_shrink('meta_tail_col')")
check "metadata-heavy 3-5% suffix truncates cleanly" test "$trunc_meta" = t

# Interior-only free space (a small hole below a larger pinned tail) must not be admitted for useless truncation.
sql tail <<'SQL' >/dev/null || bail "interior setup"
SELECT start AS hole FROM sift._test_f2_alloc('meta_tail_col', 16) \gset
INSERT INTO meta_tail_pins SELECT start, nblocks_out FROM sift._test_f2_alloc('meta_tail_col', 128);
SELECT sift._test_f2_release('meta_tail_col', :hole, 16, 'old');
SELECT sift._test_f2_reclaim('meta_tail_col');
SQL
check "interior-only free space is not admitted by background tail eligibility" \
	test "$(sql tail "CREATE FUNCTION pg_temp.req(regclass, int, bool DEFAULT false) RETURNS int AS '\$libdir/pg_sift', 'sift_test_f2_policy' LANGUAGE C STRICT" "SELECT pg_temp.req('meta_tail_col', 8)")" = 0
check "interior-only free space skips truncation without lock contention" \
	test "$(sql tail "SELECT NOT lock_skipped AND blocks_truncated = 0 FROM sift._test_f2_tail_shrink('meta_tail_col')")" = t
sql tail <<'SQL' >/dev/null || bail "release test pins"
SELECT count(sift._test_f2_release('meta_tail_col', start_blk, nblocks, 'old')) FROM meta_tail_pins;
SELECT sift._test_f2_reclaim('meta_tail_col');
SQL
check "meta_tail matches heap and passes sift.check" \
	test "$(sql tail "SET enable_seqscan = off" \
		"WITH idx AS MATERIALIZED (SELECT id, v FROM meta_tail WHERE id > 0),
		      hp AS MATERIALIZED (SELECT g AS id, g % 100 AS v FROM generate_series(1, 2000) g)
		 SELECT NOT EXISTS ((TABLE idx EXCEPT ALL TABLE hp) UNION ALL (TABLE hp EXCEPT ALL TABLE idx))
		    AND NOT EXISTS (SELECT FROM sift.check('meta_tail_col', true))")" = t
finish
