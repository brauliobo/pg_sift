#!/usr/bin/env bash
# Draining the last queued P0 job of database a clears database a's P0 starvation mark even while database b still has a P0 job queued.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 4
node_init sc 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 1
sift.maintenance_naptime = 200"
node_start sc || bail "start failed"
D=$(dir sc)
dbsql() { local db=$1; shift; PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock sc)" -p "$(port sc)" -U postgres -d "$db" "${@/#/--command=}"; }
for db in a b; do
	sql sc "CREATE DATABASE $db" >/dev/null && dbsql $db "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup of $db"
done
dbsql a "CREATE TABLE ta (id int PRIMARY KEY, v int NOT NULL)" "INSERT INTO ta SELECT g, g FROM generate_series(1, 2048) g" \
	"CREATE INDEX ta_ix ON ta USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id')" >/dev/null || bail "setup of ta"
dbsql b "CREATE TABLE tb (id int PRIMARY KEY, v int NOT NULL)" "INSERT INTO tb SELECT g, g FROM generate_series(1, 2048) g" \
	"CREATE INDEX tb_ix ON tb USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id')" >/dev/null || bail "setup of tb"

# Hold tb_ix locked so the worker cannot drain b's P0 job, then enqueue b's P0 job.
sess_open sc holdb
sess_say holdb "\\c b"
sess_say holdb "BEGIN; LOCK TABLE tb IN ACCESS EXCLUSIVE MODE; \\echo held"
wait_for "grep -q '^held\$' '$D/holdb.out'" 30 || bail "holdb did not lock tb"

dbsql b "SET sift.async_maintenance = on" "SELECT sift._test_maint_enqueue('tb_ix', 1)" >/dev/null || bail "enqueue b"
check "database b has a queued P0 job" test "$(dbsql b "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'tb_ix'::regclass")" == 1

# Stamp P0 starvation on database a and verify a tier-1 step yields.
dbsql a "SELECT sift._test_pacer_starve(0, ((extract(epoch FROM clock_timestamp()) - 946684800) * 1e6)::int8)" >/dev/null || bail "starve a"
spent() { dbsql "$1" "SELECT sift._test_maint_step_spent(1, 8, 1048576)"; }
check "database a yields while P0 is starved" test "$(spent a)" == t

# Drain a's P0 job while b's stays queued behind holdb's lock.

target=$(( $(dbsql a "SELECT completed FROM sift._test_maint_stats()") + 1 ))
dbsql a "SET sift.async_maintenance = on" "SELECT sift._test_maint_enqueue('ta_ix', 1)" >/dev/null || bail "enqueue a"
drained_a() { [[ $(dbsql a "SELECT completed >= $target FROM sift._test_maint_stats()") == t ]]; }
check "database a drains its P0 job while b's stays queued" wait_for drained_a 30

check "database a stops yielding after its P0 queue drains" test "$(spent a)" == f

sess_say holdb "ROLLBACK; \\echo done"
wait_for "grep -q '^done\$' '$D/holdb.out'" 30 || bail "holdb did not release"
sess_close holdb
finish
