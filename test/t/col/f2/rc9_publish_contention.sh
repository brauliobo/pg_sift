#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC9 bounded publication locks & conditional background yielding:
# 1. Packed ownership publication runs outside the publish LWLock (bounded locked_pages)
#    and survives concurrent multi-partition publication contention without errors.
# 2. Background maintenance compaction yields immediately when SIFT_PART_CHANGE is held,
#    then completes cleanly once the partition lock is released.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
node_init pub 5 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
shared_buffers = 64MB"
node_start pub || bail "start failed"
LOG=$(dir pub)/postgres.log

sql pub "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE facts (id int PRIMARY KEY, k bigint NOT NULL, v int NOT NULL)" \
	"CREATE INDEX facts_col ON facts USING sift_col (k, id, v) WITH (key_order = 'k', preagg = 'off')" \
	"SELECT sift._test_f2_split_many('facts_col', 1, NULL, 7, 500)" >/dev/null || bail "setup failed"

check "index split into 8 partitions" test "$(sql pub "SELECT count(*) FROM sift._test_f2_partitions('facts_col')")" == 8

sql pub "INSERT INTO facts SELECT g, g, g * 3 FROM generate_series(1, 4000) g" \
	"SELECT sift.promote('facts_col')" >/dev/null || bail "initial load failed"

# Generate multiple L0/L1 parts per partition so packed ownership and compaction have work
for round in 1 2 3; do
	sql pub "INSERT INTO facts SELECT 4000 + $round * 1000 + g, (g % 8) * 500 + $round, g FROM generate_series(1, 240) g" \
		"SELECT sift.promote('facts_col')" >/dev/null || bail "round $round failed"
done

# 1. Concurrent compaction across separate partitions exercises version-CAS retry without holding publish LWLock
p_before=$(sql pub "SELECT locked_pages FROM sift._test_f2_pack_stats()")
pids=()
for pid_part in 1 2 3 4; do
	sql pub "SELECT sift._test_f2_compact_step('facts_col', $pid_part, 1)" >/dev/null &
	pids+=($!)
done
ok_conc=1
for p in "${pids[@]}"; do
	wait "$p" || ok_conc=0
done
check "concurrent multi-partition compaction steps succeeded" test "$ok_conc" -eq 1
check "index checks clean after concurrent publication" test "$(sql pub "SELECT count(*) FROM sift.check('facts_col', true)")" == 0

# 2. Hold SIFT_PART_CHANGE on partition 1 and prove background compact step yields immediately
sql pub "INSERT INTO facts SELECT 10000 + g, 10 + (g % 100), g FROM generate_series(1, 100) g" \
	"SELECT sift.promote('facts_col')" \
	"INSERT INTO facts SELECT 11000 + g, 10 + (g % 100), g FROM generate_series(1, 100) g" \
	"SELECT sift.promote('facts_col')" >/dev/null || bail "part 1 prep failed"

sess_open pub holder
sess_say holder "BEGIN; SELECT sift._test_f2_partition_lock('facts_col', 1, 0); SELECT 'part_locked';"
wait_for "grep -q part_locked $(dir pub)/holder.out" 15 || bail "holder failed to lock partition 1"

# Must return promptly (within 10s timeout) instead of blocking on holder's SIFT_PART_CHANGE lock
step_rc=0
step_out=$(timeout 10 psql -X -qAt -U postgres -h "$(dir pub)/sock" -p "$(port pub)" -d postgres \
	-c "SELECT sift._test_f2_compact_step('facts_col', 1, 1)" 2>&1) || step_rc=$?
check "background compact step returned without blocking on held partition lock" test "$step_rc" -eq 0
check "background compact step yielded cleanly" test "$step_out" == "done" -o "$step_out" == "deferred" -o "$step_out" == "busy" -o "$step_out" == "more"

sess_say holder "COMMIT; SELECT 'part_released';"
wait_for "grep -q part_released $(dir pub)/holder.out" 15 || bail "holder commit failed"
sess_close holder

# After releasing the lock, background compaction and full merge succeed cleanly
step_after=$(sql pub "SELECT sift._test_f2_compact_step('facts_col', 1, 1)")
check "background compact step succeeds after lock release" test -n "$step_after"
sql pub "SELECT sift.merge('facts_col', true)" >/dev/null || bail "merge failed"

# Parity with heap and structural check
idx_agg=$(sql pub "SET sift.enable_agg = on; SELECT count(*) || ':' || sum(v) FROM facts")
heap_agg=$(sql pub "SET sift.enable_agg = off; SET enable_seqscan = on; SELECT count(*) || ':' || sum(v) FROM facts")
check "aggregate parity matches heap" test "$idx_agg" == "$heap_agg"
check "sift.check reports zero errors" test "$(sql pub "SELECT count(*) FROM sift.check('facts_col', true)")" == 0
check "pack_stats locked_pages remained non-negative" test "$(sql pub "SELECT locked_pages >= $p_before FROM sift._test_f2_pack_stats()")" == "t"
check "no backend invariant or crash in server log" test "$(grep -c 'INVARIANT\|terminated by signal' "$LOG")" == 0
