#!/usr/bin/env bash
# Concurrent 50K-row disjoint UPDATEs on an unpartitioned sift_table without relation lock escalation,
# plus Format 2.1 log-manifest + custom-RMGR L0/pend_del WAL crash recovery check.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

node_init htap50k 92 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off"
node_start htap50k || bail "start failed"

sql htap50k "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
sql htap50k "
CREATE TABLE facts (id int, entity_id int, metric bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, g % 100, g FROM generate_series(1, 100000) g;
" >/dev/null || bail "fixture setup failed"

flag_dir="$(dir htap50k)/sync"
mkdir -p "$flag_dir"

# Session A updates 50,000 rows (id <= 50000) and holds its transaction open until Session B finishes.
psql -X -qAt -U postgres -h "$(dir htap50k)/sock" -p "$(port htap50k)" -d postgres >"$flag_dir/a.out" 2>"$flag_dir/a.err" <<SQL &
BEGIN;
UPDATE facts SET metric = metric + 10 WHERE id <= 50000;
SELECT count(*) FROM pg_locks
 WHERE relation = 'facts'::regclass
   AND mode IN ('ExclusiveLock', 'AccessExclusiveLock', 'ShareRowExclusiveLock');
\! touch "$flag_dir/a_ready"
\! bash -c 'until [[ -f "$flag_dir/b_done" ]]; do sleep 0.02; done'
COMMIT;
SQL
pid_a=$!

wait_for "test -f '$flag_dir/a_ready'" 30 || bail "session A did not finish 50K update"

# Session B concurrently updates the disjoint 50,000 rows (id > 50000) while Session A holds its row locks.
b_esc=$(sql htap50k "
BEGIN;
UPDATE facts SET metric = metric + 20 WHERE id > 50000;
SELECT count(*) FROM pg_locks
 WHERE relation = 'facts'::regclass
   AND mode IN ('ExclusiveLock', 'AccessExclusiveLock', 'ShareRowExclusiveLock');
COMMIT;
" | tail -n 1)
touch "$flag_dir/b_done"
wait "$pid_a" || bail "session A failed: $(cat "$flag_dir/a.err")"
a_esc=$(head -n 1 "$flag_dir/a.out")

# Immediate crash + WAL recovery after concurrent 50K updates + L0/pend_del + log manifest commits.
pg_ctl -D "$(dir htap50k)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start htap50k || bail "recovery start failed"

plan 5
check "session A 50K update had zero relation lock escalation" test "$a_esc" == "0"
check "session B concurrent 50K update had zero relation lock escalation" test "$b_esc" == "0"
check "all 100K rows preserved after crash recovery" test "$(sql htap50k "SELECT count(*) FROM facts")" == "100000"
check "exact sum preserved after concurrent 50K updates and crash recovery" test "$(sql htap50k "SELECT sum(metric) FROM facts")" == "5001550000"
check "sift.check reports 0 errors after recovery" test "$(sql htap50k "SELECT count(*) FROM sift.check('facts', true)")" == "0"

finish
