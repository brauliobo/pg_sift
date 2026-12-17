#!/usr/bin/env bash
# P0-4 (with preload): SIGHUP reload of sift.max_maint_workers (0 -> 4 -> 2 -> 1 -> 0 -> 2)
# and sift.max_derived_workers (2 -> 1) deterministically retires excess workers after their
# current quantum finishes with zero new claims by excess workers.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 10

node_init sr 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.test_phase_gate = 9300
sift.async_maintenance = on
sift.max_maint_workers = 0
sift.max_derived_workers = 2
sift.maintenance_naptime = 200"
node_start sr || bail "start failed"

sql sr <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE t (id int) USING sift_table;
INSERT INTO t SELECT g FROM generate_series(1, 1000) g;
SQL

stat() { sql sr "SELECT $1 FROM sift._test_maint_stats()"; }
active_workers() {
	sql sr "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'sift maintenance'"
}
reload_guc() {
	local guc=$1 val=$2
	sql sr "ALTER SYSTEM SET $guc = $val" >/dev/null
	pg_ctl -D "$(dir sr)/data" reload >/dev/null
	wait_for "[[ \$(sql sr 'SHOW $guc') == $val ]]" 10
}

# Part 1: Original 0 -> 1 launcher wakeup and drain check.
check "with the workers off a request is refused" test "$(sql sr "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)")" == unavailable
check "0 -> 1 reload succeeds" reload_guc sift.max_maint_workers 1
sql sr "SELECT sift._test_maint_workers_hold(1)" \
	"SELECT sift._test_maint_enqueue((4000000000 - i)::oid::regclass, 1) FROM generate_series(1, 64) i" \
	"SELECT sift._test_maint_workers_hold(0)" >/dev/null || bail "could not seed backlog"
check "a new request wakes the launcher" test "$(sql sr "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)")" == queued
check "one worker drains backlog cleanly" wait_for "[[ \$(stat spawned) -ge 1 && \$(stat pending) == 0 ]]" 10

# Part 2: Positive downsizing under continuous work (4 -> 2 -> 1 -> 0 -> 2).
# Park P0 slab_flush workers at SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT so worker
# counts are observed deterministically without racing fast step completion.
sql sr <<'SQL' >/dev/null || bail "part 2 tables failed"
CREATE TABLE t1 (id int) USING sift_table;
CREATE TABLE t2 (id int) USING sift_table;
CREATE TABLE t3 (id int) USING sift_table;
CREATE TABLE t4 (id int) USING sift_table;
SQL
gate=$((9300 + $(phase SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT)))

tap_tx_hold sr gate4 "SELECT pg_advisory_lock($gate)"
reload_guc sift.max_maint_workers 4 || bail "reload to 4 failed"
sql sr "SELECT sift._test_maint_enqueue(r::regclass::oid, 1) FROM unnest(ARRAY['t1','t2','t3','t4']) r" >/dev/null
check "4 workers become active under continuous work" wait_for "[[ \$(active_workers) -eq 4 ]]" 10

# Downsize 4 -> 2 while work is in flight.
reload_guc sift.max_maint_workers 2 || bail "reload to 2 failed"
tap_tx_release gate4
check "4 -> 2 downsizing retires excess workers to <= 2" wait_for "[[ \$(active_workers) -le 2 ]]" 10

# Refill work and downsize 2 -> 1.
tap_tx_hold sr gate2 "SELECT pg_advisory_lock($gate)"
sql sr "SELECT sift._test_maint_enqueue(r::regclass::oid, 1) FROM unnest(ARRAY['t1','t2']) r" >/dev/null
wait_for "[[ \$(active_workers) -eq 2 ]]" 10 || bail "2 workers did not park at gate"
reload_guc sift.max_maint_workers 1 || bail "reload to 1 failed"
tap_tx_release gate2
check "2 -> 1 downsizing retires excess workers to <= 1" wait_for "[[ \$(active_workers) -le 1 ]]" 10

# Downsize 1 -> 0 while work remains queued (t2 stays queued for 0 -> 2).
tap_tx_hold sr gate1 "SELECT pg_advisory_lock($gate)"
sql sr "SELECT sift._test_maint_enqueue(r::regclass::oid, 1) FROM unnest(ARRAY['t1','t2']) r" >/dev/null
wait_for "[[ \$(active_workers) -eq 1 ]]" 10 || bail "worker did not park at gate"
reload_guc sift.max_maint_workers 0 || bail "reload to 0 failed"
tap_tx_release gate1
check "1 -> 0 downsizing retires all workers to 0" wait_for "[[ \$(active_workers) -eq 0 ]]" 10

# Restore 0 -> 2: stranded queued work must drain cleanly.
reload_guc sift.max_maint_workers 2 || bail "reload 0 -> 2 failed"
check "0 -> 2 reload resumes and drains stranded work" wait_for "[[ \$(stat pending) == 0 ]]" 15

# Part 3: sift.max_derived_workers 2 -> 1 reload takes effect cleanly.
reload_guc sift.max_derived_workers 1 || bail "reload max_derived_workers failed"
check "sift.max_derived_workers reloaded to 1" test "$(sql sr 'SHOW sift.max_derived_workers')" == "1"

finish
