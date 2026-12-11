#!/usr/bin/env bash
# tap: pooled
# An ordinary CREATE INDEX of a connected sift_col index waits, as any CREATE INDEX does, when another session waits for an AccessExclusive lock of the parent table: a parallel
# pg_restore adds the parent's constraints while it builds the child's index. A reader holds the parent, a LOCK TABLE waits for it, and the build queues behind that request;
# when the reader commits, the LOCK TABLE ends and the build makes an index that verifies.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init pw 47 "autovacuum = off"
node_start pw || bail "start failed"
D=$(dir pw)
sql pw "CREATE EXTENSION pg_sift" "CREATE TABLE dims (dim_pk int PRIMARY KEY, label text)" "INSERT INTO dims SELECT g, 'l' || g FROM generate_series(1, 200) g" \
	"CREATE INDEX dims_c ON dims USING sift_col (dim_pk, label)" "CREATE TABLE facts (id int, dim_ref int)" \
	"INSERT INTO facts SELECT g, 1 + g % 200 FROM generate_series(1, 5000) g" >/dev/null || bail "setup failed"
lock_waiters() { sql pw "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid) WHERE l.relation = 'dims'::regclass AND NOT l.granted AND a.application_name = '$1'"; }

sess_open pw reader
sess_say reader "BEGIN; SELECT count(*) FROM dims; \\echo held"
wait_for "grep -qx held '$D/reader.out'" 20 || bail "the reader does not hold the parent"
sess_open pw locker
sess_say locker "SET application_name = 'locker'; BEGIN; LOCK TABLE dims IN ACCESS EXCLUSIVE MODE; COMMIT; \\echo locked"
wait_for '[[ $(lock_waiters locker) == 1 ]]' 20 || bail "the LOCK TABLE does not wait for the reader"
sess_open pw build
sess_say build '\set ON_ERROR_STOP on'
sess_say build "SET application_name = 'build'; CREATE INDEX facts_c ON facts USING sift_col (id, dim_ref) WITH (connect = 'dim_ref -> dims(dim_pk)'); \\echo built"
wait_for '[[ $(lock_waiters build) == 1 ]] || [[ -s $D/build.out ]]' 20
out=$(cat "$D/build.out") check "the build waits behind the queued AccessExclusive request of the parent" test "$(lock_waiters build)" == 1

sess_say reader "COMMIT;"
sess_close reader
wait_for "grep -qx locked '$D/locker.out'" 20
sess_close locker
wait_for "grep -qx built '$D/build.out'" 20
sess_close build
out=$(cat "$D/build.out") check "the build ends once the parent is free" grep -qx built "$D/build.out"
check "the connected index verifies" sql pw "SELECT sift.verify('facts_c', true)"
finish
