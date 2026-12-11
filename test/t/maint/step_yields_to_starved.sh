#!/usr/bin/env bash
# The loops of a maintenance step (tail relocation, flushes, folds) stop when the step wrote its budget, or when it wrote something while a job of a higher tier waits for a
# worker: the worker is then free for that job (load_gate bp_burst_l0_starvation: a relocation of tier 1 kept its worker for seconds of paced naps while the compactions of
# level 0 waited). A step that wrote nothing goes on, so a starved queue never turns every step into one that does nothing.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 7
node_init sy 1 "shared_preload_libraries = 'pg_sift'
wal_level = replica
autovacuum = off"
node_start sy || bail "start failed"
sql sy "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE lock_target (id int)" >/dev/null || bail "setup"
spent() { sql sy "SELECT sift._test_maint_step_spent($1, $2, 1048576)"; }
lock_spent() { sql sy "SELECT sift._test_maint_step_spent(1, 0, $1, 'lock_target'::regclass)"; }

# A job of tier 0 found no worker (an hour from now: for the whole test)
sql sy "SELECT sift._test_pacer_starve(0, ((extract(epoch FROM clock_timestamp()) - 946684800) * 1e6)::int8 + 3600000000)" >/dev/null || bail "starve"
check "a step of tier 1 that wrote stops while a job of tier 0 waits" test "$(spent 1 8)" == t
check "one that wrote nothing goes on" test "$(spent 1 0)" == f
check "WAL for taking a lock leaves the step running" test "$(lock_spent 1048576)" == f
check "a step of tier 0 goes on" test "$(spent 0 8)" == f
sql sy "SELECT sift._test_pacer_reset()" >/dev/null || bail "pacer reset"
check "with no job waiting a step goes on to its budget" test "$(spent 1 8)" == f
check "and stops there" test "$(spent 1 2048)" == t
check "WAL counts toward the byte budget" test "$(lock_spent 1)" == t
finish
