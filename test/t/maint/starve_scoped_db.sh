#!/usr/bin/env bash
# A job of a higher tier that finds no worker cuts short the steps of its own database only: a worker there takes it next. A worker of another database ends its step as before
# and leaves at the end of it, so its tail cut still waits for its lock, and its VACUUM still completes, while the first database stays starved.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

GATE=7303
plan 6
node_init sd 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=2048'
sift.async_maintenance = off
sift.max_maint_workers = 2
sift.maintenance_naptime = 200"
node_start sd || bail "start failed"
D=$(dir sd)
dbsql() { local db=$1; shift; PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock sd)" -p "$(port sd)" -U postgres -d "$db" "${@/#/--command=}"; }
for db in a b; do
	sql sd "CREATE DATABASE $db" >/dev/null && dbsql $db "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup of $db"
done
dbsql b "CREATE TABLE sh (id int, v int)" "INSERT INTO sh SELECT g, g FROM generate_series(1, 2048) g" "CREATE INDEX sh_ix ON sh USING sift_col (id, v)" \
	"SELECT sift._test_f2_bulk_extent('sh_ix', 64)" "CREATE TABLE st (id int8 PRIMARY KEY, v int8) USING sift_table" \
	"INSERT INTO st SELECT g, g FROM generate_series(1, 4096) g" "DELETE FROM st WHERE id % 4 = 0" >/dev/null || bail "setup of b"
blocks=$(dbsql b "SELECT relation_blocks FROM sift.space('sh_ix')") || bail "read the file size before the cut"

# A job of tier 0 of database a found no worker (an hour from now: for the whole test)
starve() { dbsql a "SELECT sift._test_pacer_starve(0, ((extract(epoch FROM clock_timestamp()) - 946684800) * 1e6)::int8 + 3600000000)" >/dev/null; }
spent() { dbsql "$1" "SELECT sift._test_maint_step_spent(1, 8, 1048576)"; }
starve || bail "starve"
check "a step of tier 1 of the starved database stops once it wrote" test "$(spent a)" == t
check "a step of tier 1 of another database goes on" test "$(spent b)" == f

said() { wait_for "grep -q '^$2\$' '$D/$1.out'" 30 || bail "the session $1 did not reach $2"; }
waiters() { dbsql b "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $GATE"; }
sess_db() { sess_open sd "$1"; sess_say "$1" "\\c b"; }
sess_db rd
sess_say rd "BEGIN; SELECT count(*) FROM sh WHERE id < 0; \\echo held"
said rd held
sess_db gate
sess_say gate "SELECT pg_advisory_lock($GATE); \\echo gated"
said gate gated
sql sd "ALTER SYSTEM SET sift.async_maintenance = on" "ALTER SYSTEM SET sift.test_tail_wait_gate = $GATE" "SELECT pg_reload_conf()" >/dev/null || bail "reload"
wait_for "[[ \$(sql sd 'SHOW sift.test_tail_wait_gate') == $GATE ]]" 10 || bail "the gate was not set"
starve && dbsql b "SELECT sift._test_maint_enqueue('sh_ix', 8)" >/dev/null || bail "starve and enqueue"
check "the tail cut of the other database waits to try its lock again" wait_for "[[ \$(waiters) == 1 ]]" 60

starve || bail "keep database a starved"
sess_say rd "COMMIT; \\echo released"
said rd released
sess_close rd
sess_close gate
tail_was_cut() { [[ $(dbsql b "SELECT relation_blocks < $blocks FROM sift.space('sh_ix')") == t ]]; }
check "and cuts the free tail" wait_for tail_was_cut 30
dbsql b "VACUUM st" >/dev/null || bail "VACUUM of database b"
check "the VACUUM of a table of the other database completes" test "$(dbsql b "SELECT sum(dead_rows) FROM sift.parts('st')")" == 0
check "the starved database still asks its steps to stop" test "$(spent a)" == t
finish
