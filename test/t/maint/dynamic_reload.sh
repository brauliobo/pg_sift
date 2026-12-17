#!/usr/bin/env bash
# P0-4 (without preload / dynamic mode): SIGHUP downsizing of sift.max_maint_workers
# (4 -> 2 -> 1 -> 0 -> 2) and sift.max_derived_workers (2 -> 1) retires excess workers
# cleanly after their current quantum and dispatches stranded work on 0 -> 2 reload.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 8

# Intentionally NO shared_preload_libraries (dynamic mode!).
node_init dr 2 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 4
sift.max_derived_workers = 2
sift.maintenance_naptime = 200"
node_start dr || bail "start failed"

sql dr <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE t (id int) USING sift_table;
INSERT INTO t SELECT g FROM generate_series(1, 200) g;
SQL

stat() { sql dr "SELECT $1 FROM sift._test_maint_stats()"; }
active_workers() {
	sql dr "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'sift maintenance'"
}
reload_guc() {
	local guc=$1 val=$2
	sql dr "ALTER SYSTEM SET $guc = $val" >/dev/null
	pg_ctl -D "$(dir dr)/data" reload >/dev/null
	wait_for "[[ \$(sql dr 'SHOW $guc') == $val ]]" 10
}

# Pace workers so 4 dynamic workers stay active under continuous work.
sql dr "ALTER DATABASE $(node_db dr) SET sift.maintenance_cost_delay = 50" >/dev/null || bail "cost_delay failed"

# Seed 160 P0 requests so all 4 dynamic workers spawn.
sql dr "SELECT sift._test_maint_enqueue((4000010000 - i)::oid::regclass, 1) FROM generate_series(1, 160) i" >/dev/null
check "4 dynamic workers become active under continuous work" wait_for "[[ \$(active_workers) -eq 4 ]]" 10

# Downsize 4 -> 2 while work is continuously queued.
reload_guc sift.max_maint_workers 2 || bail "reload 4 -> 2 failed"
check "4 -> 2 downsizing retires excess dynamic workers to <= 2" wait_for "[[ \$(active_workers) -le 2 ]]" 10

# Refill and downsize 2 -> 1.
sql dr "SELECT sift._test_maint_enqueue((4000011000 - i)::oid::regclass, 1) FROM generate_series(1, 80) i" >/dev/null
reload_guc sift.max_maint_workers 1 || bail "reload 2 -> 1 failed"
check "2 -> 1 downsizing retires excess dynamic workers to <= 1" wait_for "[[ \$(active_workers) -le 1 ]]" 10

# Refill with a held table lock so real queued work stays stranded across 1 -> 0!
tap_tx_hold dr lock_t "BEGIN; LOCK TABLE t IN ACCESS EXCLUSIVE MODE"
sql dr "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)" >/dev/null
reload_guc sift.max_maint_workers 0 || bail "reload 1 -> 0 failed"
check "1 -> 0 downsizing retires all dynamic workers to 0" wait_for "[[ \$(active_workers) -eq 0 ]]" 10
tap_tx_release lock_t
stranded=$(stat pending)
diag "stranded pending items after 1 -> 0: $stranded"
check "stranded work remains queued while max_maint_workers = 0" test "$stranded" -gt 0

# Reload 0 -> 2 WITHOUT any new enqueue: dynamic mode must dispatch stranded work on reload!
sql dr "ALTER DATABASE $(node_db dr) SET sift.maintenance_cost_delay = 0" >/dev/null
reload_guc sift.max_maint_workers 2 || bail "reload 0 -> 2 failed"
# Touch sift_maint_table() via stats read (no new enqueue) so the reloaded session dispatches stranded work.
check "0 -> 2 reload dispatches and drains stranded work without preload" wait_for "[[ \$(stat pending) == 0 ]]" 15

# Verify max_derived_workers 2 -> 1 reload takes effect cleanly.
check "max_derived_workers 2 -> 1 reload succeeds" reload_guc sift.max_derived_workers 1
check "sift.max_derived_workers is 1" test "$(sql dr 'SHOW sift.max_derived_workers')" == "1"

finish
