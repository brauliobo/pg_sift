#!/usr/bin/env bash
# A maintenance worker whose cut of the end of a sift_col file finds the lock of the cut held tries it again, sleeping between the tries, but not while a job of a higher tier
# waits for a worker: the sleeps would hold the worker away from that job (load_gate bp_burst_l0_starvation: the compactions of level 0 waited behind cuts that slept).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

GATE=7302
plan 3
node_init sw 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=2048'
sift.async_maintenance = off
sift.max_maint_workers = 2
sift.maintenance_naptime = 200"
node_start sw || bail "start failed"
D=$(dir sw)
said() { wait_for "grep -q '^$2\$' '$D/$1.out'" 30 || bail "the session $1 did not reach $2"; }
waiters() { sql sw "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $GATE"; }
sql sw "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE sh (id int, v int)" "INSERT INTO sh SELECT g, g FROM generate_series(1, 2048) g" \
	"CREATE INDEX sh_ix ON sh USING sift_col (id, v)" "SELECT sift._test_f2_bulk_extent('sh_ix', 64)" >/dev/null || bail "setup"
blocks=$(sql sw "SELECT relation_blocks FROM sift.space('sh_ix')") || bail "read the file size before the cut"

sess_open sw rd
sess_say rd "BEGIN; SELECT count(*) FROM sh WHERE id < 0; \\echo held"
said rd held
sess_open sw gate
sess_say gate "SELECT pg_advisory_lock($GATE); \\echo gated"
said gate gated
# A job of tier 0 found no worker (an hour from now: for the whole test), so a worker of tier 3 leaves its wait: the cut ends kept by the lock without ever sleeping at the gate
starve() { sql sw "SELECT sift._test_pacer_starve(0, ((extract(epoch FROM clock_timestamp()) - 946684800) * 1e6)::int8 + 3600000000)" >/dev/null; }
starve || bail "starve"
sql sw "ALTER SYSTEM SET sift.async_maintenance = on" "ALTER SYSTEM SET sift.test_tail_wait_gate = $GATE" "SELECT pg_reload_conf()" >/dev/null || bail "reload"
wait_for "[[ \$(sql sw 'SHOW sift.test_tail_wait_gate') == $GATE ]]" 10 || bail "the gate was not set"

sql sw "SELECT sift._test_maint_enqueue('sh_ix', 8)" >/dev/null || bail "enqueue"
wait_for "[[ \$(sql sw \"SELECT shrink_blocked_by FROM sift.status('sh_ix')\") == lock || \$(waiters) != 0 ]]" 60 || bail "the cut did not run"
check "a worker does not wait to try the lock of the cut again while a job of a higher tier waits" test "$(waiters)" == 0

sql sw "SELECT sift._test_pacer_reset()" >/dev/null || bail "pacer reset"
wait_for "[[ \$(waiters) == 1 ]]" 60
check "with no job waiting it waits to try again" test "$(waiters)" == 1

starve || bail "restore tier-0 pressure"
sess_say rd "COMMIT; \\echo released"
said rd released
sess_close rd
sess_close gate
tail_was_cut() { [[ $(sql sw "SELECT relation_blocks < $blocks FROM sift.space('sh_ix')") == t ]]; }
check "the worker cuts the free tail while a tier-0 job waits" wait_for tail_was_cut 30
finish
