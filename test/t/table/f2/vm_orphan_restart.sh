#!/usr/bin/env bash
# The orphans an aborted writer left in the indexes of a sift_table are swept by the first VACUUM after a clean restart, a crash or the promotion of a standby, none of
# which keeps the counts in shared memory (table/f2/vm/orphan_count.c): a table is swept once in each server's life before VACUUM trusts its count. Each table has 1000
# rows and an index entry for each; the aborted row (5002, 4242) leaves one more entry. Kept, its TID comes back to a new row once the table is emptied and refilled,
# and an index scan for v = 4242 answers that row.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init vr 1 "shared_preload_libraries = 'pg_sift'
wal_level = replica
max_wal_senders = 4
sift.async_maintenance = off
autovacuum = off
max_parallel_workers_per_gather = 0
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start vr || bail "start failed"
sql vr "CREATE EXTENSION pg_sift" "CREATE EXTENSION pgstattuple" >/dev/null || bail "extension setup failed"

filled() {
	sql vr "CREATE TABLE $1 (id int, v int) USING sift_table" "CREATE INDEX ${1}_v ON $1 (v)" "CREATE UNIQUE INDEX ${1}_id ON $1 (id)" \
		"INSERT INTO $1 SELECT g, g FROM generate_series(1, 1000) g" "VACUUM $1" >/dev/null || bail "fill $1"
}
rollback="BEGIN; INSERT INTO %s VALUES (5002, 4242); ROLLBACK;"
entries() { sql "$1" "SELECT tuple_count + dead_tuple_count FROM pgstattuple('$2_v')"; }
swept() { sql "$1" "VACUUM $2" >/dev/null && [[ $(entries "$1" "$2") == 1000 ]]; }
no_ghost() {
	sql "$1" "DELETE FROM $2" "VACUUM $2" "VACUUM $2" "INSERT INTO $2 SELECT g, g FROM generate_series(20001, 24000) g" "VACUUM $2" >/dev/null &&
		[[ $(sql "$1" "SET enable_seqscan = off" "SET enable_bitmapscan = off" "SELECT count(*) FROM $2 WHERE v = 4242") == 0 ]]
}

filled ra
filled cr
filled pm
node_clone vr vs 2 ""
node_start vs || bail "standby start failed"
sql vr "$(printf "$rollback" ra)" "$(printf "$rollback" pm)" >/dev/null || bail "rollbacks failed"
catchup vr vs || bail "the standby did not catch up"

node_stop vr
node_start vr || bail "restart failed"
check "clean restart: VACUUM sweeps the entry of a rollback from before it" swept vr ra
check "clean restart: no index scan answers a row of a reused TID" no_ghost vr ra

sess_open vr w
sess_say w "BEGIN; INSERT INTO cr VALUES (5002, 4242); \\echo @@ins"
wait_for "grep -q '^@@ins\$' $(dir vr)/w.out" 30 || bail "the insert did not run"
sql vr "CHECKPOINT" >/dev/null || bail "checkpoint failed"
crash vr
sess_close w
node_start vr || bail "start after the crash failed"
check "crash: VACUUM sweeps the entry of a transaction in flight" swept vr cr
check "crash: no index scan answers a row of a reused TID" no_ghost vr cr

node_stop vr
node_promote vs || bail "promotion failed"
check "promotion: VACUUM sweeps the entry of a rollback on the old primary" swept vs pm
check "promotion: no index scan answers a row of a reused TID" no_ghost vs pm
check "sift.check finds nothing" test "$(sql vs "SELECT count(*) FROM sift.check('pm')")" = 0

node_start vr || bail "restart failed"
filled am
sql vr "$(printf "$rollback" am)" "ALTER TABLE am SET ACCESS METHOD heap" "DROP TABLE am" >/dev/null || bail "access method change failed"
for i in 1 2 3; do
	sql vr "CREATE DATABASE d$i" >/dev/null || bail "create database failed"
	psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock vr)" -p "$(port vr)" -U postgres -d "d$i" -c "CREATE EXTENSION pg_sift" \
		-c "CREATE TABLE t (v int) USING sift_table" -c "INSERT INTO t VALUES (1)" >/dev/null || bail "write in d$i failed"
	sql vr "DROP DATABASE d$i" >/dev/null || bail "drop database failed"
done
check "writes go on after tables leave the access method and databases are dropped" sql vr "INSERT INTO cr VALUES (1, 1)"
check "sift.check finds nothing" test "$(sql vr "SELECT count(*) FROM sift.check('cr')")" = 0
finish
