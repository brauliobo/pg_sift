#!/usr/bin/env bash
# sift.check(table, true) finds the index entries that a deleted row left behind: an index-only scan returns the row, and once a new row has its row id, every scan of the index returns that one. REINDEX removes them.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
node_init cie 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off"
node_start cie || bail "start failed"
ONLY="SET enable_seqscan = off; SET enable_bitmapscan = off; SET sift.enable_col_scan = off"
problems() { sql cie "SELECT problem, detail FROM sift.check('t'::regclass, $1)" 2>&1; }

sql cie "CREATE EXTENSION pg_sift" "CREATE TABLE t (id int8 PRIMARY KEY, v int8) USING sift_table WITH (autovacuum_enabled = false)" "CREATE INDEX t_v ON t (v)" \
	"INSERT INTO t SELECT g, g FROM generate_series(1, 5000) g" "VACUUM (FREEZE) t" "DELETE FROM t WHERE id % 10 = 3" >/dev/null || bail "setup failed"
check "rows that wait for a VACUUM are no problem" test -z "$(problems true)"
# without_index STATEMENT...: VACUUM does not know an index that is not ready
without_index() { sql cie "UPDATE pg_index SET indisready = false WHERE indexrelid = 't_v'::regclass" "$@" "VACUUM t" "UPDATE pg_index SET indisready = true WHERE indexrelid = 't_v'::regclass" >/dev/null || bail "VACUUM without the index failed"; }
without_index
check "an index-only scan returns the deleted rows" test "$(sql cie "$ONLY" "SELECT count(*) FROM t WHERE v > 0")" = 5000
check "sift.check with heapallindexed names the index and the number of entries" grep -q '^index "t_v" has 500 entries of deleted rows: REINDEX is required|' <<<"$(problems true)"
check "and no other problem" test "$(problems true | wc -l)" = 1
check "sift.check alone does not read the indexes" test -z "$(problems false)"
without_index "DELETE FROM t"
sql cie "INSERT INTO t SELECT g, g FROM generate_series(10001, 15000) g" >/dev/null || bail "INSERT failed"
check "a new row answers for the value of a deleted one" test "$(sql cie "$ONLY" "SELECT id FROM t WHERE v = 14")" = 10014
check "sift.check finds the entries that lead to new rows" grep -Eq '^index "t_v" has [0-9]+ entries of deleted rows' <<<"$(problems true)"
check "the functions that raise the first problem name the index" grep -q 'ERROR:  index "t_v" has [0-9]* entries of deleted rows: REINDEX is required' <<<"$(sql cie "SELECT sift_internal.check_raise('t'::regclass, true)" 2>&1)"
sql cie "REINDEX INDEX t_v" >/dev/null || bail "REINDEX failed"
check "REINDEX removes the entries" test -z "$(problems true)"
check "an index-only scan returns the rows of the table" test "$(sql cie "$ONLY" "SELECT count(*) FROM t WHERE v > 0")" = 5000
finish
