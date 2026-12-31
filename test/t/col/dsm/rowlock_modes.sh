#!/usr/bin/env bash
# The rows of a sift_table are locked in a shared table, or in the lock manager of the server when there is no room to make that table. No transaction locks rows in the one way beside another
# that locks them in the other: a row that one session holds FOR UPDATE makes every other writer wait, whoever came first, after a rollback to a savepoint, from a parallel worker and after a
# PREPARE TRANSACTION too. A session that cannot attach the table the others use fails its statement.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 20

node_init rm 92 "autovacuum = off
dynamic_shared_memory_type = mmap
max_prepared_transactions = 4
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start rm || bail "start failed"
D=$(dir rm)
sql rm "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE t (id int PRIMARY KEY, v int) USING sift_table" "INSERT INTO t SELECT i, 0 FROM generate_series(1, 5) i" >/dev/null || bail "setup failed"

no_room="SET sift.test_dsm_fail = 'sift_rowlock';"
tables() { sql rm "SELECT count(*) FROM sift._test_dsm_entries() WHERE name = 'sift_rowlock'"; }
no_table() { [[ $(tables) == 0 ]]; }
fresh() { node_stop rm; node_start rm || bail "restart failed"; no_table || bail "the table of the row locks exists before the case asks for it"; }
update() { sql rm "SET lock_timeout = '1s'" "UPDATE t SET v = v + 1 WHERE id = 1 RETURNING 'updated'" 2>&1; } # timeout-ok: lock_timeout verifies a blocked writer waits on a held row lock
waits() { out=$(update); [[ $out == *"lock timeout"* ]]; }
works() { out=$(update); [[ $out == *updated* ]]; }
hold() { sess_open rm a; sess_say a "$1"; sess_say a "SELECT 'holds ' || id FROM t WHERE id = 1 FOR UPDATE;"; sess_wait a '^holds 1' 30 || bail "the session does not get its row: $(cat "$D/a.out")"; }

fresh
hold "$no_room BEGIN;"
check "a writer waits for a row that a session holds without the table" waits
check "and makes no table beside it" no_table
sess_say a "COMMIT;"
sess_close a
check "the writer goes on when the session ends" works
check "and makes the table then" test "$(tables)" == 1

fresh
hold "$no_room BEGIN; SAVEPOINT s; SELECT id FROM t WHERE id = 2 FOR UPDATE; ROLLBACK TO s;"
check "the same after a rollback to the savepoint in which the session began to do without the table" waits
check "and no table is made" no_table
sess_close a

fresh
hold "$no_room BEGIN;"
sess_say a "SET LOCAL sift.test_dsm_fail = ''; SET LOCAL debug_parallel_query = on; SELECT 'read ' || count(xmax::text) FROM t;"
sess_wait a '^read 5' 30 || bail "the parallel query failed: $(cat "$D/a.out")"
check "a parallel worker of the session makes no table" no_table
check "and a writer still waits" waits
sess_close a

fresh
sess_open rm a
sess_say a "$no_room" $'\nVACUUM t;\n' "SELECT 'read ' || count(xmax::text) FROM t;"
sess_wait a '^read 5' 30 || bail "the read failed: $(cat "$D/a.out")"
check "a session that only read and vacuumed without the table does not keep the others from making it" works
sess_say a "BEGIN; SELECT 'holds ' || id FROM t WHERE id = 1 FOR UPDATE;"
sess_wait a '^holds 1' 30 || bail "the session does not get its row: $(cat "$D/a.out")"
check "and locks its rows in it from its next transaction on" waits
sess_close a

fresh
works || bail "the first writer failed: $out"
hold "BEGIN;"
out=$(sql rm "$no_room" "SET lock_timeout = '1s'" "UPDATE t SET v = v + 1 WHERE id = 1 RETURNING 'updated'" 2>&1) # timeout-ok: lock_timeout verifies a blocked writer waits on a held row lock
check "a session that has no room to make the table uses the one that is there" grep -q 'lock timeout' <<<"$out"
file=$D/data/pg_dynshmem/mmap.$(sql rm "SELECT handle FROM sift._test_dsm_entries() WHERE name = 'sift_rowlock'")
mv "$file" "$D/away" || bail "the table of the row locks has no file"
out=$(update)
mv "$D/away" "$file"
check "a session that cannot attach the table fails" grep -q 'ERROR' <<<"$out"
check "with the reason" grep -q 'could not open shared memory segment' <<<"$out"
check "and has not changed the row" test "$(sql rm "SELECT v FROM t WHERE id = 1")" == "$(sql rm "SELECT max(v) FROM t")"
sess_close a
check "the next session attaches it" works

fresh
hold "$no_room BEGIN;"
sess_say a "PREPARE TRANSACTION 'p';"
sess_close a
check "a prepared transaction keeps the row it holds without the table" waits
check "and no table is made" no_table
crash rm
node_start rm || bail "start after the crash failed"
check "the same after a crash" waits
sql rm "COMMIT PREPARED 'p'" >/dev/null
check "the writer goes on when it is committed" works
check "and makes the table then" test "$(tables)" == 1
finish
