#!/usr/bin/env bash
# A transaction cut off by a crash never committed, though nothing says it aborted: the deletes it had written to the pending log of a sift_table do not count. After the recovery the rows are
# there, an UPDATE and a DELETE find them, a key of them is a duplicate, and an index that makes room on a full page keeps their entries.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

ROWS=300
plan 8
node_init primary 2 "autovacuum = off
sift.async_maintenance = off"
node_start primary || bail "start failed"
sql primary "CREATE EXTENSION pg_sift" "CREATE TABLE d (k int PRIMARY KEY, v int) USING sift_table" "CREATE INDEX d_v ON d (v)" \
	"INSERT INTO d SELECT g, 0 FROM generate_series(1, $ROWS) g" >/dev/null || bail "setup failed"
tap_tx_hold primary deleter "BEGIN; DELETE FROM d; COPY d FROM PROGRAM 'echo 1000,0' (FORMAT csv)"
sql primary "CHECKPOINT" "SELECT pg_switch_wal()" >/dev/null
crash primary
tap_tx_release deleter
check "the server recovers" node_start primary

out=$(sql primary "SELECT count(*) || ' ' || sum(k) FROM d")
check "every row is there" test "$out" == "$ROWS $((ROWS * (ROWS + 1) / 2))"
out=$(sql primary "WITH u AS (UPDATE d SET v = 1 WHERE k BETWEEN 1 AND 10 RETURNING k) SELECT count(*) FROM u")
check "an UPDATE finds the rows" test "$out" == 10
out=$(sql primary "WITH u AS (DELETE FROM d WHERE k BETWEEN 11 AND 20 RETURNING k) SELECT count(*) FROM u")
check "a DELETE finds the rows" test "$out" == 10
out=$(sql primary "SELECT count(*) FROM (SELECT FROM d WHERE k BETWEEN 21 AND 30 FOR UPDATE) r")
check "a row lock finds the rows" test "$out" == 10
out=$(sql primary "INSERT INTO d VALUES (31, 0)" 2>&1)
check "a key of them is a duplicate" bash -c "[[ \$1 == *'duplicate key value violates unique constraint'* ]]" _ "$out"

sql primary "DO \$\$ BEGIN FOR i IN 1..2000 LOOP UPDATE d SET v = v + 1 WHERE k = 100 + i % 5; COMMIT; END LOOP; END \$\$" >/dev/null
by_index=$(sql primary "SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT count(*) FROM generate_series(1, $ROWS) g WHERE EXISTS (SELECT FROM d WHERE k = g OFFSET 0)" | tail -1)
check "every row that is left is found by its key" test "$by_index" == "$((ROWS - 10))"
by_scan=$(sql primary "SELECT count(*) FROM d")
check "and by a scan" test "$by_scan" == "$((ROWS - 10))"
finish
