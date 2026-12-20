#!/usr/bin/env bash
# With sift.async_maintenance off server-wide and on only in the sessions that queue work, the worker those sessions start keeps
# draining the paced queue through its idle moments instead of leaving after each unit for a new worker to take the next one.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init sad 13 "autovacuum = off
log_min_messages = debug1
sift.test_create_format1 = off
sift.async_maintenance = off
sift.maintenance_naptime = 200"
node_start sad || bail "start failed"
sql sad "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
sql sad "ALTER DATABASE $(node_db sad) SET sift.maintenance_cost_delay = 30" >/dev/null || bail "pacing failed"

ROWS=$(knob SIFT_SESSION_ASYNC_ROWS 20000 8192)
sql sad "CREATE TABLE lk (id int, v int)" "CREATE INDEX lk_col ON lk USING sift_col (id, v)" >/dev/null || bail "setup lk failed"
for k in 1 2 3 4; do sql sad "INSERT INTO lk SELECT g, g FROM generate_series($((k * ROWS)), $(((k + 1) * ROWS - 1))) g" >/dev/null || bail "insert failed"; done
sql sad "DELETE FROM lk WHERE id % 2 = 0" >/dev/null || bail "delete failed"

dead() { sql sad "SELECT coalesce(sum(dead_rows), 0) FROM sift.parts('lk_col')"; }
starts() { node_log sad | grep -c 'starting background worker process "sift maintenance of database' || true; }
worker_pid() { sql sad "SELECT coalesce((SELECT pid FROM pg_stat_activity WHERE datname = current_database() AND backend_type = 'sift maintenance' LIMIT 1), 0)"; }
check "the deleted rows wait for a compaction" test "$(dead)" -gt 0
BEFORE=$(starts)
sess_open sad holder
sess_say holder "BEGIN; LOCK TABLE lk IN SHARE MODE; \\echo @@held"
wait_for "grep -q '@@held' '$(dir sad)/holder.out'" 30 || bail "the lock was not taken"
sql sad "SET sift.async_maintenance = on" \
	"SELECT sift._test_f2_maint_enqueue_part('lk_col', 3, part_id, key_lo) FROM sift._test_f2_partitions('lk_col')" >/dev/null ||
	bail "enqueue failed"
wait_for "[[ \$(worker_pid) -gt 0 ]]" 30 || bail "session-launched worker did not start"
WPID=$(worker_pid)
sql sad "ALTER SYSTEM SET sift.maintenance_naptime = 250" "SELECT pg_reload_conf()" >/dev/null || bail "unrelated reload failed"
sleep 0.8	# sleep-ok: observation window across worker naps after an unrelated reload
check "the session-launched worker survives an unrelated reload" test "$(sql sad "SELECT count(*) FROM pg_stat_activity WHERE pid = $WPID")" == 1
sess_say holder "COMMIT;"
sess_close holder
check "the session-started worker compacts every part" wait_for "[[ \$(dead) == 0 ]]" 120
STARTS=$(($(starts) - BEFORE))
diag "$STARTS maintenance worker starts to compact $(sql sad "SELECT count(*) FROM sift._test_f2_partitions('lk_col')") parts"
check "a few workers drain the queue, not one for each paced unit" test "$STARTS" -le 3
finish
