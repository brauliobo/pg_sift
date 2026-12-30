#!/usr/bin/env bash
# tap: pooled
# The uniqueness probe of a sift_table asks whether the version it meets was deleted by a pending delete: the deletes the transaction holds in memory and the ones written to the chain of the
# partition. It asks the row by its address of the log of the partition, so a bulk UPDATE of a table with a primary key reads the chain a few times (when the transaction appends to it) and not once
# for each row: sift._test_pend_del_reads counts the reads, and 4 UPDATEs of 10,000 rows each in one transaction, which probe 40,000 times, read the chain fewer than 300 times; so does one UPDATE
# of 60,000 rows, whose deletes are written twice while it runs and whose probes and row locks name the chain by two heads (the log of each head is kept). The answers are the same as ever: the
# key of a row the transaction deleted (held in memory, or written) is free again for the transaction, a key that is alive is a duplicate, and the rows are exact.
# A row whose first delete rolled back and whose second committed is deleted for the writer of an older snapshot, with the chain in the cache of the backend and with no cache, probed page by page.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# The large UPDATE still exceeds rowlock escalation at 32,768 rows and spills pending deletes.
LARGE_ROWS=$(knob SIFT_PDEL_PROBE_ROWS 80000 48000)
UPDATE_ROWS=$((LARGE_ROWS * 3 / 4))
plan 13
node_init pp 60 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start pp || bail "start failed"
sql pp "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE u (k int PRIMARY KEY, v int) USING sift_table" \
	"CREATE TABLE t (k int PRIMARY KEY, v int) USING sift_table" \
	"CREATE TABLE w (k int PRIMARY KEY, v int) USING sift_table" \
	"CREATE TABLE z (k int PRIMARY KEY, v int) USING sift_table" \
	"INSERT INTO u SELECT g, 0 FROM generate_series(1, 20000) g" \
	"INSERT INTO t SELECT g, 0 FROM generate_series(1, 6000) g" \
	"INSERT INTO w SELECT g, 0 FROM generate_series(1, 6000) g" \
	"INSERT INTO z SELECT g, 0 FROM generate_series(1, $LARGE_ROWS) g" >/dev/null || bail "setup failed"

bump() { echo "UPDATE u SET v = v + 1 WHERE k <= 10000"; }
out=$(sql pp "BEGIN" "CREATE TEMP TABLE r AS SELECT sift._test_pend_del_reads() AS n" "$(bump)" "$(bump)" "$(bump)" "$(bump)" \
	"SELECT sift._test_pend_del_reads() - n < 300 FROM r" "COMMIT")
check "4 UPDATEs of 10,000 rows read the chain of pending deletes fewer than 300 times" test "$out" == "t"
out=$(sql pp "SELECT count(*) || ' ' || sum(v) FROM u")
check "the rows after the UPDATEs are exact" test "$out" == "20000 40000"
out=$(sql pp "BEGIN" "CREATE TEMP TABLE r AS SELECT sift._test_pend_del_reads() AS n" "UPDATE z SET v = v + 1 WHERE k <= $UPDATE_ROWS" "SELECT sift._test_pend_del_reads() - n < 300 FROM r" "COMMIT")
check "an UPDATE of $UPDATE_ROWS rows reads the chain of pending deletes fewer than 300 times" test "$out" == "t"
out=$(sql pp "SELECT count(*) || ' ' || sum(v) FROM z")
check "and changes each of them once" test "$out" == "$LARGE_ROWS $UPDATE_ROWS"

out=$(sql pp "BEGIN" "DELETE FROM t WHERE k = 1" "INSERT INTO t VALUES (1, 7)" "SELECT v FROM t WHERE k = 1" "COMMIT")
check "a key deleted by the transaction and held in memory is free for it" test "$out" == "7"
out=$(sql pp "BEGIN" "DELETE FROM w WHERE k <= 4000" "INSERT INTO w SELECT g, 5 FROM generate_series(1, 4000) g" "SELECT count(*) || ' ' || sum(v) FROM w" "COMMIT")
check "4,000 keys deleted by the transaction and written are free for it" test "$out" == "6000 20000"
out=$(sql pp "INSERT INTO t VALUES (5000, 1)" 2>&1)
check "a key that is alive is a duplicate" bash -c "[[ \$1 == *'duplicate key value violates unique constraint'* ]]" _ "$out"
out=$(sql pp "BEGIN" "DELETE FROM t WHERE k = 5000" "SAVEPOINT s" "INSERT INTO t VALUES (5000, 2)" "ROLLBACK TO s" "INSERT INTO t VALUES (5000, 3)" "SELECT v FROM t WHERE k = 5000" "COMMIT" 2>&1)
check "a key deleted by the transaction is free again after a savepoint rolled back" test "$out" == "3"
out=$(sql pp "BEGIN" "SAVEPOINT s" "DELETE FROM t WHERE k = 10" "ROLLBACK TO s" "INSERT INTO t VALUES (10, 1)" "COMMIT" 2>&1)
check "a delete a savepoint rolled back leaves the key a duplicate" bash -c "[[ \$1 == *'duplicate key value violates unique constraint'* ]]" _ "$out"
out=$(sql pp "SELECT (SELECT count(*) FROM t) || ' ' || (SELECT count(*) FROM w)")
check "the tables hold the rows that committed" test "$out" == "6000 6000"
sql pp "CREATE TABLE d (k int PRIMARY KEY, v int) USING sift_table" "INSERT INTO d SELECT g, 0 FROM generate_series(1, 100) g" >/dev/null || bail "setup failed"
delete_twice() {
	sql pp <<SQL 2>&1
SET sift.backend_cache_kb = '$2';
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) FROM d WHERE k = $1;
\\! printf 'BEGIN;\nSAVEPOINT s;\nDELETE FROM d WHERE k = $1;\nCOPY d FROM STDIN;\n1000\t0\n\\\\.\nROLLBACK TO s;\nDELETE FROM d WHERE k = $1;\nCOMMIT;\n' | psql -X -q -h $(node_sock pp) -p $(port pp) -U postgres -d $(node_db pp)
UPDATE d SET v = 1 WHERE k = $1;
ROLLBACK;
SQL
}
serialize_error() { [[ $1 == *'could not serialize access due to concurrent delete'* ]]; }
check "a row deleted again after a rolled back delete is deleted for an older snapshot" serialize_error "$(delete_twice 1 64MB)"
check "and so it is without a backend cache" serialize_error "$(delete_twice 2 0)"
check "no backend died" test "$(grep -ac 'terminated by signal' <(node_log pp))" -eq 0
finish
