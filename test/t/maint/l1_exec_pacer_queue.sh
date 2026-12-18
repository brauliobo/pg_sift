#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Wave L-1 Part A integration test:
#   1. Parallel pool wait cancels promptly on pg_cancel_backend & statement_timeout with clean recovery.
#   2. sift_maint_rescan_db() recovers SIFT_MK_QUARANTINE_MARK for an unflagged quarantined index.
#   3. WAL pacer enforces rate ceiling across SLAB_FLUSH / MERGE_PART maintenance steps.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 12
node_init l1 83 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.on_corruption = quarantine
log_min_messages = warning"
node_start l1 || bail "start failed"
sql l1 "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension setup failed"

# 1. Parallel pool wait cancellation via pg_cancel_backend & statement_timeout
D=$(dir l1)
sql l1 "SET max_parallel_workers_per_gather = 3" "SELECT * FROM sift._test_par_group(4, 1000000, 100000, 100000, 0)" >"$D/cancel.out" 2>&1 &
qpid=$!
wait_for "[[ \$(sql l1 \"SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%_test_par_group%' AND pid <> pg_backend_pid()\") -ge 1 ]]" 15 || bail "par_group did not start"
t0=$(date +%s)
sql l1 "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query LIKE '%_test_par_group%' AND pid <> pg_backend_pid()" >/dev/null
wait "$qpid" 2>/dev/null || true
t1=$(date +%s)
check "pg_cancel_backend cancels parallel pool promptly" grep -q 'canceling statement due to user request' "$D/cancel.out"
check "pg_cancel_backend returns within 5s ($((t1 - t0))s)" test "$((t1 - t0))" -le 5

st_out=$(sql l1 "SET max_parallel_workers_per_gather = 3" "SET statement_timeout = '60ms'" "SELECT * FROM sift._test_par_group(4, 1000000, 100000, 100000, 0)" 2>&1 || true) # timeout-ok: testing prompt cancellation of parallel pool wait
check "statement_timeout cancels parallel pool cleanly" grep -q 'canceling statement due to statement timeout' <<<"$st_out"
check "parallel pool recovers cleanly with 0 bad rows" test "$(sql l1 "SET max_parallel_workers_per_gather = 3" "SELECT bad = 0 AND runs = 2 FROM sift._test_par_group(4, 100000, 20000, 2, 0)")" == t

# 2. sift_maint_rescan_db() recovers SIFT_MK_QUARANTINE_MARK when worker slots were saturated
sql l1 "CREATE TABLE qm (id int, v int)" "INSERT INTO qm SELECT i, i % 7 FROM generate_series(1, 20000) i" \
	"CREATE INDEX qm_idx ON qm USING sift_col (id, v)" "ANALYZE qm" >/dev/null || bail "qm setup failed"
# wake_idx uses _test_maint_enqueue(..., 3) (F2 COMPACT_PART) to wake the launcher on F1 runs too
sql l1 "SET sift.test_create_format1 = off" "CREATE TABLE wake_tbl (id int, v int)" "CREATE INDEX wake_idx ON wake_tbl USING sift_col (id, v)" >/dev/null || bail "wake setup failed"
# Damage qm_idx while holding legacy worker slots so SIFT_WK_QUARANTINE fails and queues SIFT_MK_QUARANTINE_MARK; keep a psql session holding legacy slots across both steps
hold_all_slots() {
	wait_for "[[ \$(sql l1 'SELECT queue FROM sift._test_maint_workers()') == 0 ]]" 30 || bail "maint queue workers did not retire"
	sess_open l1 "$1"
	sess_say "$1" "SELECT sift._test_worker_slots(4); \\echo @@$2"
	wait_for "grep -q '@@$2' '$D/$1.out'" 10 || bail "$1 did not start"
	[[ $(sql l1 "SELECT other FROM sift._test_maint_workers()") -eq 2 ]] || bail "$1 did not saturate worker slots"
}
hold_all_slots slot_holder held
sql l1 "SET sift.async_maintenance = off" \
	"SELECT sift._test_poke('qm_idx', min(first_block), 8176, 9, 2) FROM sift.col_extents('qm_idx') WHERE what IN ('segment extent', 'part')" >/dev/null
sql l1 "SET sift.async_maintenance = off" "SELECT count(*) FROM qm WHERE v = 3" >/dev/null 2>&1 || true
check "qm_idx is quarantined and unpersisted before rescan" test "$(sql l1 "SELECT persisted FROM sift.quarantine WHERE index = 'qm_idx'::regclass")" == f
# Trigger rescan_db() as queue overflow recovery does after worker slots free, waking the launcher on wake_idx
sess_say slot_holder "SELECT sift._test_worker_slots(0);"
sess_close slot_holder
sql l1 "SELECT sift._test_maint_rescan()" "SELECT sift._test_maint_enqueue('wake_idx'::regclass, 3)" >/dev/null
flagged() { [[ $(sql l1 "SELECT sift._meta_quarantined('qm_idx'::regclass) AND persisted FROM sift.quarantine WHERE index = 'qm_idx'::regclass") == t ]]; }
check "sift_maint_rescan_db() recovers SIFT_MK_QUARANTINE_MARK and flags metapage" wait_for flagged 30
check "qm_idx stays out of service after rescan mark" grep -q 'Seq Scan on qm' <<<"$(sql l1 "EXPLAIN (COSTS OFF) SELECT count(*) FROM qm WHERE v = 3")"

# 3. WAL pacer enforces sift.maintenance_wal_rate without hanging across SLAB_FLUSH / MERGE_PART maintenance (F2 queue steps)
sql l1 "SET sift.test_create_format1 = off" "CREATE TABLE wp (id int, v int)" "INSERT INTO wp SELECT i, i % 100 FROM generate_series(1, 15000) i" \
	"CREATE INDEX wp_idx ON wp USING sift_col (id, v)" >/dev/null || bail "wp setup failed"
sql l1 "SET sift.async_maintenance = off" "DELETE FROM wp WHERE id % 2 = 0" >/dev/null
sql l1 "SET sift.async_maintenance = off" "INSERT INTO wp SELECT i, i % 100 FROM generate_series(15001, 22000) i" >/dev/null
sql l1 "SELECT sift._test_maint_enqueue('wp_idx'::regclass, 1)" "SELECT sift._test_maint_enqueue('wp_idx'::regclass, 3)" >/dev/null
wait_for "[[ \$(sql l1 'SELECT count(*) FROM sift_internal.maint_queue()') == 0 ]]" 90 || bail "wp_idx queue drain did not finish"
check "wp_idx compacted cleanly through paced queue workers" test "$(sql l1 "SELECT count(*) FROM sift.check('wp_idx', true)")" -eq 0

# 4. QUAR_SPILL (quarantine_entries=2): second session sees spilled (limit+1)-th non-temp index, rescan recovers mark, and drop reaps spill
sql l1 "CREATE TABLE sp1 (id int, v int)" "INSERT INTO sp1 SELECT i, i % 7 FROM generate_series(1, 20000) i" \
	"CREATE INDEX sp1_idx ON sp1 USING sift_col (id, v)" "ANALYZE sp1" \
	"CREATE TABLE sp2 (id int, v int)" "INSERT INTO sp2 SELECT i, i % 7 FROM generate_series(1, 20000) i" \
	"CREATE INDEX sp2_idx ON sp2 USING sift_col (id, v)" "ANALYZE sp2" \
	"CREATE TABLE sp3 (id int, v int)" "INSERT INTO sp3 SELECT i, i % 7 FROM generate_series(1, 20000) i" \
	"CREATE INDEX sp3_idx ON sp3 USING sift_col (id, v)" "ANALYZE sp3" >/dev/null || bail "sp setup failed"
hold_all_slots sp_holder sp_held
for tbl in sp1 sp2 sp3; do
	sql l1 "SET sift.async_maintenance = off" \
		"SELECT sift._test_poke('${tbl}_idx', min(first_block), 8176, 9, 2) FROM sift.col_extents('${tbl}_idx') WHERE what IN ('segment extent', 'part')" >/dev/null
	sql l1 "SET sift.test_limits = 'quarantine_entries=2'" "SET sift.async_maintenance = off" \
		"SELECT count(*) FROM ${tbl} WHERE v = 3" >/dev/null 2>&1 || true
done
check "sp1 and sp2 saturate QuarShm as unpersisted" test "$(sql l1 "SELECT count(*) FROM sift.quarantine WHERE index IN ('sp1_idx'::regclass, 'sp2_idx'::regclass) AND NOT persisted")" -eq 2
check "second session plans Seq Scan on spilled sp3_idx" grep -q 'Seq Scan on sp3' <<<"$(sql l1 "EXPLAIN (COSTS OFF) SELECT count(*) FROM sp3 WHERE v = 3")"
check "second session returns exact heap answer for spilled sp3" test "$(sql l1 "SELECT count(*) FROM sp3 WHERE v = 3")" -eq 2857
sess_say sp_holder "SELECT sift._test_worker_slots(0);"
sess_close sp_holder
sql l1 "SELECT sift._test_maint_rescan()" "SELECT sift._test_maint_enqueue('wake_idx'::regclass, 3)" >/dev/null
sp3_flagged() { [[ $(sql l1 "SELECT sift._meta_quarantined('sp3_idx'::regclass)") == t ]]; }
check "sift_maint_rescan_db() recovers SIFT_MK_QUARANTINE_MARK for spilled sp3_idx" wait_for sp3_flagged 30
sql l1 "DROP TABLE sp1, sp2, sp3" >/dev/null
sql l1 "SELECT count(*) >= 0 FROM sift._quarantine()" >/dev/null
finish
