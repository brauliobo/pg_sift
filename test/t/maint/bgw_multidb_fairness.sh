#!/usr/bin/env bash
# One database that always has maintenance work does not keep another from getting a worker: with one worker allowed (sift.max_maint_workers = 1) and requests of a hot database that never run out,
# the request of a quiet database is still served within a few naps. The hot database asks for steps of the first tier too, which find no free worker while the quiet one has it: the compaction
# of the quiet database, of a lower tier the pacer asks to yield to them, still rewrites its dead rows, though every turn of the worker starts within the window the pacer remembers a starved tier.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

out=
plan 4
node_init bf 83 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
log_min_messages = warning"
node_start bf || bail "start failed"
sql bf "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
SOCK=$(dir bf)/sock
PORT=$(port bf)
D=$(dir bf)
dbsql() { local db=$1; shift; PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$SOCK" -p "$PORT" -U postgres -d "$db" "${@/#/--command=}"; }
for db in hot cold; do
	sql bf "CREATE DATABASE $db" >/dev/null || bail "create $db failed"
	dbsql $db "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE w (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = false)" \
		"CREATE INDEX w_col ON w USING sift_col (id, k, v)" "INSERT INTO w SELECT g, g % 10, g FROM generate_series(1, 1000) g" >/dev/null || bail "setup of $db failed"
done
ENQ="SELECT sift._test_maint_enqueue('w_col', 3)"
# a request of the first tier for a relation of an oid no other has, every 5 ms: each is queued apart and wakes the launcher, which finds no free worker while the quiet database has it
p0() { echo "DO \$\$ BEGIN FOR i IN 1..40 LOOP PERFORM sift._test_maint_enqueue((4000000000::int8 - $1 * 40 - i)::oid::regclass, 1); PERFORM pg_sleep(0.005); END LOOP; END \$\$"; }
{
	for n in $(seq 1 30000); do
		[[ -e $D/stop ]] && break
		dbsql hot "$ENQ" "$(p0 "$n")" >/dev/null
	done
} &
writer=$!
completed() { sql bf "SELECT completed FROM sift._test_maint_stats()"; }
busy() { [[ $(completed) -ge 3 ]]; }
check "the worker serves the hot database" wait_for busy 30
[[ $(dbsql cold "$ENQ") == queued ]] || bail "the request of the quiet database was not queued"
served() { [[ $(dbsql cold "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'w_col'::regclass") -eq 0 ]]; }
check "the request of the quiet database gets a worker while the hot one keeps asking" wait_for served 20
dbsql cold "DELETE FROM w WHERE id % 3 = 0" >/dev/null || bail "the delete of the quiet database failed"
compacted() { [[ $(dbsql cold "SELECT dead_rows FROM sift.status() WHERE relation = 'w_col'::regclass") -eq 0 ]]; }
check "the compaction of the quiet database rewrites its dead rows while the hot one keeps asking for a higher tier" wait_for compacted 20
check "the hot database was still asking" kill -0 "$writer"
touch "$D/stop"
wait "$writer"
finish
