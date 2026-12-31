#!/usr/bin/env bash
# sift.check(table, true) finds the index entries that a deleted row left behind: an index-only scan returns the row, and once a new row has its row id, every scan of the index returns that one. It also finds the rows that an index has no entry for, in btree and Sift indexes. REINDEX cures both.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 21
node_init cie 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off"
node_start cie || bail "start failed"
ONLY="SET enable_seqscan = off; SET enable_bitmapscan = off; SET sift.enable_scan = off; SET sift.enable_agg = off; SET sift.enable_col_scan = off"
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

# not_ready INDEX STATEMENT...: an INSERT writes no entry to an index that is not ready
not_ready() { sql cie "UPDATE pg_index SET indisready = false WHERE indexrelid = '$1'::regclass" "${@:2}" "UPDATE pg_index SET indisready = true WHERE indexrelid = '$1'::regclass" >/dev/null || bail "writing without $1 failed"; }
sql cie "CREATE INDEX t_part ON t (v) WHERE id > 20000" >/dev/null || bail "CREATE INDEX failed"
check "a partial index needs no entry for the other rows" test -z "$(problems true)"
not_ready t_v "INSERT INTO t SELECT g, g FROM generate_series(15001, 15007) g"
check "a query through the index misses the rows" test "$(sql cie "$ONLY" "SELECT count(*) FROM t WHERE v > 15000")" = 0
check "sift.check names the index and the number of rows, and no other problem" test "$(problems true | cut -d'|' -f1)" = 'index "t_v" has no entry for 7 rows of the table: REINDEX is required'
not_ready t_part "INSERT INTO t VALUES (15008, 15008), (20001, 20001)"
check "a partial index lacks only the row of its predicate" grep -q '^index "t_part" has no entry for 1 row of the table' <<<"$(problems true)"
sql cie "REINDEX INDEX t_v" "REINDEX INDEX t_part" >/dev/null || bail "REINDEX failed"
check "REINDEX adds the entries" test -z "$(problems true)"
sql cie "CREATE INDEX t_col ON t USING sift_col (id, v) WITH (track_changes = 'off')" >/dev/null || bail "CREATE INDEX failed"
not_ready t_col "INSERT INTO t VALUES (15009, 15009)"
check "the check of the table includes its Sift indexes" test "$(sql cie "SELECT DISTINCT index FROM sift.check('t', true)")" = t_col
check "only with heapallindexed" test -z "$(problems false)"

# a damaged btree page turns into a row instead of aborting the check, later indexes are still checked, and nothing is quarantined
not_ready t_part "INSERT INTO t VALUES (20002, 20002)"
tv_path="$(sql cie "SELECT current_setting('data_directory') || '/' || pg_relation_filepath('t_v')")"
node_stop cie
dd if=/dev/zero of="$tv_path" bs=1 seek=$((8192 + 16)) count=8 conv=notrunc 2>/dev/null || bail "corrupt t_v failed"
node_start cie || bail "restart failed"
out=$(sql cie "SET sift.on_corruption = quarantine" "SELECT problem FROM sift.check('t'::regclass, true)" 2>&1)
check "a damaged btree index becomes a row instead of an error" grep -q '^index "t_v" could not be compared with the table:' <<<"$out"
check "later btree indexes are still checked after a damaged one" grep -q '^index "t_part" has no entry for 1 row of the table: REINDEX is required$' <<<"$out"
check "sift.check does not quarantine after catching index damage" test "$(sql cie "SELECT count(*) FROM sift.quarantine")" = 0
check "check_raise still raises on the damaged btree index" grep -q '^ERROR:' <<<"$(sql cie "SELECT sift_internal.check_raise('t'::regclass, true)" 2>&1)"
finish
