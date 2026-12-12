#!/usr/bin/env bash
# tap: pooled
# DROP INDEX CONCURRENTLY of a sift_col index that tracks its changes, beside writers (an update, a delete and an insert-on-conflict in each transaction), and when it fails.
# The index depends on its triggers (Format 1: one for UPDATE and one for DELETE, Format 2: one for both) and the transaction that deletes it removes them
# (src/col/f1/track/track.c), so the drop needs no ACCESS EXCLUSIVE lock before its last step and
# finds no transaction id. The writers beside it must not fail or deadlock (they skip an index the drop has marked dead, whose lock it holds), the copy of a swap must keep the
# triggers of the index that stays, a drop that times out waiting for a writer leaves a valid-looking tracked table (the index invalid, its triggers in place) that drops on the next try,
# and no run leaves a trigger that no index depends on.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 16

SECS=$(knob SIFT_DC_SECS 12 3)
ROWS=$(knob SIFT_DC_ROWS 20000 4000)
node_init n 41 "autovacuum = off
sift.async_maintenance = off"
node_start n || bail "start failed"
D=$(dir n)
sql n "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE h (id int PRIMARY KEY, g int NOT NULL, v int NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = false, fillfactor = 70)" \
	"INSERT INTO h SELECT i, i % 10, i, repeat('x', 60) FROM generate_series(1, $ROWS) i" "CREATE INDEX h_x ON h USING sift_col (id, g, v)" "VACUUM (FREEZE, ANALYZE) h" >/dev/null || bail "setup failed"
cat >"$D/w.sql" <<EOF
\set id random(1, $((ROWS * 2)))
BEGIN;
UPDATE h SET v = v + 1 WHERE id = :id;
DELETE FROM h WHERE id = :id + 1;
INSERT INTO h VALUES (:id + 1, (:id + 1) % 10, :id, 'y') ON CONFLICT (id) DO UPDATE SET v = h.v + 1;
COMMIT;
EOF
Q="SELECT string_agg(g || ':' || n || ':' || s, ' ' ORDER BY g) FROM (SELECT g, count(*) n, sum(v) s FROM h GROUP BY g) q"
ans() { sql n "SET max_parallel_workers_per_gather = 0" "SET sift.enable_agg = $([[ $1 == heap ]] && echo off || echo on)" "SET sift.test_no_heapfree = $([[ $1 == checked ]] && echo on || echo off)" "$Q" | tail -n 1; }
differential() { [[ $(ans free) == $(ans heap) && $(ans checked) == $(ans heap) ]]; }
ntrig() { sql n "SELECT count(*) FROM pg_trigger WHERE tgrelid = 'h'::regclass AND tgname LIKE 'sift_track_%'"; }
orphans() { sql n "SELECT count(*) FROM pg_trigger g WHERE g.tgname LIKE 'sift_track_%' AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.refclassid = 'pg_trigger'::regclass AND d.refobjid = g.oid AND d.classid = 'pg_class'::regclass)"; }
deadlocks() { node_log n | grep -c 'deadlock detected'; }
failed() { sed -n 's/^number of failed transactions: \([0-9]*\).*/\1/p' "$D/pgbench.log" | head -n 1; }

# the triggers of one tracked index, as the build of h_x made them
TRIG=$(ntrig)
((TRIG > 0)) || bail "h_x has no trigger"
# At the trigger gate the final drop transaction owns the heap cleanup lock. A new writer must still be able to enter.
sql n "CREATE INDEX h_gate ON h USING sift_col (id, g, v)" >/dev/null || bail "gate index setup failed"
tap_tx_hold n gate "SELECT pg_advisory_lock(20983, 9)"
sess_open n dropping
sess_say dropping "SET application_name = 'tracked_drop'; SET sift.test_drop_gate = on; SELECT events FROM sift._test_col_drop_stats(true);"
sess_say dropping "DROP INDEX CONCURRENTLY h_gate;"
tap_tx_wait_blocked n || bail "drop did not reach the trigger gate"
check "only the deleting transaction cleans the heap" test "$(sql n "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
	WHERE a.application_name = 'tracked_drop' AND l.locktype = 'object' AND l.classid = 'pg_class'::regclass
	AND l.objid = 'h'::regclass AND l.granted AND l.mode = 'ExclusiveLock'")" = 1
tap_tx_hold n writer "BEGIN; UPDATE h SET v = v + 1 WHERE id = 1"
tap_tx_release gate
sess_say dropping "SELECT events, owners, deferred, unique_heaps, cleanups, outstanding FROM sift._test_col_drop_stats();"
sess_close dropping
tap_tx_release writer
check "the concurrent drop was deferred exactly once, with no event left" grep -qx '1|1|1|1|1|0' "$D/dropping.out"
wait_for '[[ $(orphans) == 0 && $(ntrig) == $TRIG ]]' 120 || bail "orphan after deferred cleanup"

# Cancel the wait for a conflicting writer and reuse the same backend.
sql n "CREATE INDEX h_cancel ON h USING sift_col (id, g, v)" >/dev/null || bail "cancel index setup failed"
tap_tx_hold n writer "BEGIN; LOCK TABLE h IN ROW EXCLUSIVE MODE"
sess_open n cancelling
sess_say cancelling "SET application_name = 'cancel_drop'; SELECT events FROM sift._test_col_drop_stats(true);"
sess_say cancelling "DROP INDEX CONCURRENTLY h_cancel;"
tap_tx_wait_blocked n 1 virtualxid || bail "drop did not wait for the writer"
sql n "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'cancel_drop'" >/dev/null
sess_say cancelling "SELECT deferred, cleanups, outstanding FROM sift._test_col_drop_stats(true);"
sess_close cancelling
tap_tx_release writer
check "cancelling an outstanding drop leaves no cleanup for the next transaction" grep -qx '1|0|0' "$D/cancelling.out"
sql n "DROP INDEX CONCURRENTLY h_cancel" >/dev/null || bail "drop after cancellation failed"

# 1. a concurrent copy and DROP INDEX CONCURRENTLY of it, in a loop, under 8 writers
d0=$(deadlocks)
pgbench_bg n 8 "$((SECS + 2))" -f "$D/w.sql"
end=$((SECONDS + SECS)); rounds=0
while ((SECONDS < end)); do
	sql n "CREATE INDEX CONCURRENTLY h_y ON h USING sift_col (id, g, v)" >/dev/null 2>&1 && sql n "DROP INDEX CONCURRENTLY h_y" >/dev/null 2>&1 && rounds=$((rounds + 1))
done
wait "$PGBENCH_PID"
# a drop that finds the table in use leaves the removal of the triggers to a worker (it takes the table lock a moment at a time, and nothing queues behind it)
wait_for '[[ $(orphans) == 0 && $(ntrig) == $TRIG ]]' 120
check "CREATE and DROP INDEX CONCURRENTLY under 8 writers: at least 5 rounds ($rounds done), no failed transaction" test "$rounds" -ge 5 -a "$(failed)" == 0
check "... no deadlock was detected" test "$(($(deadlocks) - d0))" -eq 0
check "... the table keeps the triggers of h_x, no trigger is left without an index, no copy is left" \
	test "$(ntrig)|$(orphans)|$(sql n "SELECT count(*) FROM pg_class WHERE relname = 'h_y'")" == "$TRIG|0|0"
check "... the heap-free read, the checked read and the heap give one answer" differential

# 2. the tracked index itself, under the writers: its drop ends the triggers, the writers go on
d0=$(deadlocks)
pgbench_bg n 8 "$((SECS / 2 + 3))" -f "$D/w.sql"
pgbench_up n 8
sql n "DROP INDEX CONCURRENTLY h_x" >/dev/null 2>"$D/drop.err" || diag "$(cat "$D/drop.err")"
wait "$PGBENCH_PID"
wait_for '[[ $(ntrig) == 0 ]]' 120
check "DROP INDEX CONCURRENTLY of the tracked index under 8 writers: no trigger left, none without an index, no failed transaction, no deadlock" \
	test "$(ntrig)|$(orphans)|$(failed)|$(($(deadlocks) - d0))" == "0|0|0|0"

# 3. a drop that times out while a writer holds the table: the index is left invalid with its triggers, and the next drop removes both
sql n "CREATE INDEX h_y ON h USING sift_col (id, g, v)" >/dev/null
tap_tx_hold n writer "BEGIN; LOCK TABLE h IN ROW EXCLUSIVE MODE"
out=$(sql n "SET lock_timeout = '300ms'" "DROP INDEX CONCURRENTLY h_y" 2>&1)  # timeout-ok: the lock_timeout ends the wait for the writer, the failure checked
check "a DROP INDEX CONCURRENTLY that waits for a writer past lock_timeout fails" grep -q 'lock timeout' <<<"$out"
check "... the index is invalid and keeps its triggers, which no other index owns" \
	test "$(sql n "SELECT count(*) FROM pg_index WHERE indrelid = 'h'::regclass AND NOT indisvalid")|$(ntrig)|$(orphans)" == "1|$TRIG|0"
sql n "UPDATE h SET v = v + 1 WHERE id <= 10" "DELETE FROM h WHERE id = $ROWS" >/dev/null 2>&1
check "... writes on the table still work" test "$?" -eq 0
tap_tx_release writer
sql n "DROP INDEX CONCURRENTLY h_y" >/dev/null 2>&1
check "the next DROP INDEX CONCURRENTLY works: no index, no trigger" test "$(sql n "SELECT count(*) FROM pg_index WHERE indrelid = 'h'::regclass AND NOT indisprimary")|$(ntrig)|$(orphans)" == "0|0|0"

# 4. Phase 1 commits the invalid index before Phase 2 can get past the writer.
tap_tx_hold n writer "BEGIN; LOCK TABLE h IN ROW EXCLUSIVE MODE"
out=$(sql n "SET lock_timeout = '300ms'" "CREATE INDEX CONCURRENTLY h_y ON h USING sift_col (id, g, v) WITH (track_changes = 'off')" 2>&1)  # timeout-ok: fail the concurrent build before the AM initializes the file
tap_tx_release writer
check "the concurrent build fails before writing its metapage" grep -q 'lock timeout' <<<"$out"
check "the failed build leaves an invalid, unready, zero-byte index" \
	test "$(sql n "SELECT NOT indisvalid AND NOT indisready AND pg_relation_size(indexrelid) = 0 FROM pg_index WHERE indexrelid = 'h_y'::regclass")" = t
unset out
enable_failed_tracking() {
	sql n "ALTER INDEX h_y SET (track_changes = 'ctid')" && test "$(ntrig)" = 0
}
check "enabling tracking on the failed index succeeds without adding triggers" enable_failed_tracking
sql n "CREATE TRIGGER sift_track_stray AFTER DELETE ON h FOR EACH ROW EXECUTE FUNCTION sift.col_track_old_rows()" \
	"INSERT INTO pg_depend SELECT 'pg_class'::regclass, 'h_y'::regclass, 0, 'pg_trigger'::regclass, oid, 0, 'n'
	 FROM pg_trigger WHERE tgrelid = 'h'::regclass AND tgname = 'sift_track_stray'" >/dev/null || bail "stray trigger setup failed"
drop_failed_index() {
	sql n "ALTER INDEX IF EXISTS h_y SET (track_changes = 'off')" &&
		test "$(ntrig)" = 0 &&
		sql n "DROP INDEX CONCURRENTLY h_y"
}
check "disabling tracking on the failed index removes its stray trigger, then concurrent drop succeeds" drop_failed_index
finish
