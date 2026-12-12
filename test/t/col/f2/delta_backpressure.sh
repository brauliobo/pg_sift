#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 29
node_init fold 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 4"
node_start fold || bail "start fold node"
sql fold <<'SQL' >/dev/null || bail "build the index and its delta chain"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION dblink;
CREATE TABLE versions (id int PRIMARY KEY, payload text NOT NULL) WITH (fillfactor = 50);
INSERT INTO versions SELECT g, repeat('a', 32) FROM generate_series(1, 4096) g;
CREATE INDEX versions_idx ON versions USING sift_col (id, payload) WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) versions;
CREATE PROCEDURE churn(lo int, hi int) LANGUAGE plpgsql AS $$
BEGIN
  FOR i IN lo..hi LOOP
    UPDATE versions SET payload = repeat('b', 432) WHERE id = i;
    COMMIT;
  END LOOP;
END $$;
CALL churn(1, 85);
SQL

pages() { sql fold "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('versions_idx') WHERE what = 'col_delta' AND NOT pending"; }
setup_pin() {
	sql fold <<'SQL'
SELECT format('dbname=%L user=%L port=%L host=%L', current_database(), current_user, current_setting('port'),
              split_part(current_setting('unix_socket_directories'), ',', 1)) AS conn \gset
SELECT dblink_connect('pin', :'conn') AS connected \gset
SELECT dblink_exec('pin', 'BEGIN ISOLATION LEVEL REPEATABLE READ') AS began \gset
SELECT n FROM dblink('pin', 'SELECT count(*) FROM versions') AS pin(n bigint) \gset
SELECT (sift._test_f2_alloc('versions_idx', 256)).start AS start \gset
SELECT sift._test_f2_release('versions_idx', :start, 256, 'now') AS released \gset
SELECT pending_blocks >= 256 FROM sift.space('versions_idx');
SELECT sift._test_f2_compact_step('versions_idx', 0, 2);
SQL
}

initial=$(pages)
check "the first chain reaches the ordinary threshold" test "$initial" -ge 4
check "the first chain is below the high watermark" test "$initial" -lt 16
out=$(setup_pin) || bail "pin ordinary fold"
check "ordinary P2 fold defers under MVCC pressure" test "$out" = $'t\ndeferred'
check "ordinary P2 fold leaves the delta pages intact" test "$(pages)" = "$initial"
sql fold "CALL churn(86, 360)" >/dev/null || bail "grow the chain past the high watermark"
initial=$(pages)
check "the delta chain crosses the high watermark" test "$initial" -ge 16
out=$(setup_pin) || bail "pin high-watermark fold"
check "the high-watermark fold makes progress under MVCC pressure" test "$out" = $'t\nmore'
check "the high-watermark fold drains the delta pages" test "$(pages)" -lt 4
check "the folded index passes sift.check" test "$(sql fold "SELECT count(*) FROM sift.check('versions_idx', true)")" = 0

sql fold <<'SQL' >/dev/null || bail "prepare two partitions for foreground vacuum"
CREATE TABLE budget_rows (id int PRIMARY KEY, payload text NOT NULL) WITH (fillfactor = 50);
CREATE INDEX budget_idx ON budget_rows USING sift_col (id, payload) WITH (key_order = 'id', track_changes = 'id');
SELECT sift._test_f2_split_many('budget_idx', 1, NULL, 1, 5000);
INSERT INTO budget_rows SELECT g, repeat('a', 32) FROM generate_series(1, 9000) g;
SELECT sift._test_f2_slab_flush('budget_idx', 2, 5000);
CREATE PROCEDURE budget_churn(lo int, hi int, keep boolean) LANGUAGE plpgsql AS $$
BEGIN
  FOR i IN lo..hi LOOP
    UPDATE budget_rows SET payload = repeat('p', 432) WHERE id = i;
    IF keep THEN
      COMMIT;
    ELSE
      PERFORM sift._test_f2_stage_flush('budget_idx');
      ROLLBACK;
    END IF;
  END LOOP;
END $$;
SQL
tap_tx_hold fold delta_pin 'BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM budget_rows'
D=$(dir fold)
sess_open fold slots
sess_say slots 'SELECT sift._test_maint_workers_hold(4); \echo slots-held'
wait_for "grep -qx slots-held '$D/slots.out'" 10 || bail "hold scheduler worker slots"
grep -qx 4 "$D/slots.out" || bail "all scheduler slots were not held"

delta_pages() { sql fold "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('budget_idx') WHERE what = 'col_delta'"; }
priorities() { sql fold "SELECT string_agg(job, ',' ORDER BY part_id) FROM sift.activity() WHERE kind = 'queued' AND relation = 'budget_idx'::regclass AND job IN ('compact_l1', 'compact_l2')"; }
sql fold "SET sift.async_maintenance = on" "CALL budget_churn(100, 184, true)" >/dev/null || bail "write the first committed deltas"
queued=$(priorities)
check "an ordinary delta chain queues compaction at P2 ($queued)" test "$queued" = compact_l2

for lo in 100 5100; do
	sql fold <<SQL >/dev/null || bail "write aborted and committed deltas in partition for $lo"
SET sift.async_maintenance = on;
CALL budget_churn($((lo + 150)), $((lo + 550)), false);
CALL budget_churn($((lo + 122)), $((lo + 124)), true);
SQL
done
queued=$(priorities)
check "the first request promotes from P2 to P1 and the second is also P1 ($queued)" test "$queued" = compact_l1,compact_l1
before=$(delta_pages)
check "both partitions have high-watermark chains ($before pages)" test "$before" -ge 32
vacuum_budget() {
	sql fold "SET sift.test_limits = 'col_delta_fold_budget=1'" "VACUUM (TRUNCATE FALSE) budget_rows" >/dev/null
}
vacuum_budget || bail "first budgeted vacuum"
first=$(delta_pages)
check "the first GC rewrites its chain and keeps live records ($before to $first pages)" test "$first" -lt "$before" -a "$first" -ge 16
check "a GC rewrite that leaves deltas still charges the budget and queued P1 work survives vacuum" test "$(priorities)" = compact_l1,compact_l1
vacuum_budget || bail "second budgeted vacuum"
second=$(delta_pages)
check "the next vacuum shrinks the chain skipped by the first budget ($first to $second pages)" test "$second" -lt "$first" -a "$second" -gt 0
tap_tx_release delta_pin
sql fold "SET sift.async_maintenance = on" "CALL budget_churn(800, 1150, true)" "CALL budget_churn(5800, 6150, true)" >/dev/null ||
	bail "cross the high watermark again in both partitions"
vacuum_budget || bail "fold the first partition after the horizon advances"
remaining=$(sql fold "SELECT part_id FROM sift.activity()
    WHERE kind = 'queued' AND relation = 'budget_idx'::regclass AND job = 'compact_l1'")
check "vacuum retires the finished P1 request and retains partition 2 ($remaining)" \
	test "$remaining" = 2 -a "$(delta_pages)" -ge 16
sql fold "VACUUM (PARALLEL 0) budget_rows" >/dev/null || bail "finish folding once the horizon advances"
check "vacuum drains both chains when their writers become foldable" test "$(delta_pages)" = 0
check "vacuum clears the P1 requests it completed" test "$(sql fold "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'budget_idx'::regclass AND queued")" = 0
check "the vacuumed index verifies" test "$(sql fold "SELECT count(*) FROM sift.check('budget_idx', true)")" = 0
sql fold "DROP INDEX budget_idx" \
	"CREATE INDEX budget_idx ON budget_rows USING sift_col (id, payload) WITH (key_order = 'id', track_changes = 'id')" >/dev/null || bail "build a fresh index for the vacuum race"
delete_queued() { sql fold "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'budget_idx'::regclass AND queued AND job = 'pend_del'"; }
pending() { sql fold "SELECT sift._test_f2_pending('budget_idx', 1, NULL)"; }
sql fold "DELETE FROM budget_rows WHERE id = 7999" >/dev/null || bail "create a dead heap tuple for bulk delete"
sql fold "SET sift.async_maintenance = on" "SELECT sift._test_maint_enqueue('budget_idx', 2)" >/dev/null || bail "queue a fold before bulk delete"
tap_tx_hold fold bulk_settled "SELECT pg_advisory_lock($((8200 + $(phase SIFT_F2_GATE_VACUUM_BULK_SETTLED))))"
sess_open fold bulk_vacuum
sess_say bulk_vacuum 'SET sift.test_phase_gate = 8200; VACUUM (PARALLEL 0, INDEX_CLEANUP ON, TRUNCATE FALSE) budget_rows; \echo bulk-vacuum-finished'
tap_tx_wait_blocked fold || bail "vacuum did not finish bulk delete"
check "bulk delete finished before the concurrent delete" test "$(pending)" = 'recs=0 pages=0'
sql fold "SET sift.async_maintenance = on" "DELETE FROM budget_rows WHERE id = 7998" || bail "commit after bulk delete"
check "the concurrent delete coalesces into the preexisting request" test "$(delete_queued)" = 1 -a "$(pending)" = 'recs=1 pages=1'
tap_tx_release bulk_settled
wait_for "grep -qx bulk-vacuum-finished '$D/bulk_vacuum.out'" 30 || bail "finish vacuum after bulk delete"
check "vacuum preserves the request refreshed after bulk delete" test "$(delete_queued)" = 1
sess_close bulk_vacuum
check "cleanup settles the concurrent delete after the bulk pass" test "$(pending)" = 'recs=0 pages=0'

sql fold "SET sift.async_maintenance = on" "SELECT sift._test_maint_enqueue('budget_idx', 2)" >/dev/null || bail "queue a fold before vacuum"
tap_tx_hold fold vacuum_checked "SELECT pg_advisory_lock($((8200 + $(phase SIFT_F2_GATE_VACUUM_COMPACTED))))"
sess_open fold vacuum
sess_say vacuum 'SET sift.test_phase_gate = 8200; VACUUM (TRUNCATE FALSE) budget_rows; \echo vacuum-finished'
tap_tx_wait_blocked fold || bail "vacuum did not finish checking the partitions"
check "the vacuum passed the partition before the high watermark" test "$(delta_pages)" = 0 -a -z "$(priorities)"
sql fold "SET sift.async_maintenance = on" "CALL budget_churn(6100, 6460, true)" >/dev/null || bail "cross the high watermark during vacuum"
check "the concurrent writer queues P1 after the vacuum check" test "$(priorities)" = compact_l1 -a "$(delta_pages)" -ge 16
sql fold "SET sift.async_maintenance = on" "DELETE FROM budget_rows WHERE id = 8000" >/dev/null || bail "commit a delete after vacuum settles"
check "the delete coalesces into the already queued fold and leaves a short chain" test "$(delete_queued)" = 1 -a "$(pending)" = 'recs=1 pages=1'
tap_tx_release vacuum_checked
wait_for "grep -qx vacuum-finished '$D/vacuum.out'" 30 || bail "finish the foreground vacuum"
check "vacuum preserves the concurrent high-watermark request" test "$(priorities)" = compact_l1
check "vacuum preserves the refreshed pending-delete request" test "$(delete_queued)" = 1
sess_close vacuum
sess_say slots 'SELECT sift._test_maint_workers_hold(0); \echo slots-released'
wait_for "grep -qx slots-released '$D/slots.out'" 10 || bail "release scheduler worker slots"
sess_close slots
check "the worker drains the short pending-delete chain" wait_for '[[ $(pending) == "recs=0 pages=0" ]]' 30
check "the worker drains the concurrent high-watermark request" wait_for '[[ $(delta_pages) -lt 16 && $(priorities) != *compact_l1* ]]' 30
finish
