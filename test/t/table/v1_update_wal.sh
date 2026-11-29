#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
[[ -n ${SIFT_TESTING:-} ]] || { skip 10 "needs Format 1 table creation"; finish; }
node_init uw 1 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = on
wal_consistency_checking = 'generic'"
node_start uw || bail "start failed"
out=$(sql uw <<'SQL'
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_walinspect;
CREATE TABLE grow (v text) USING sift_table;
INSERT INTO grow SELECT repeat('x', 3000) FROM generate_series(1, 2);
SELECT pg_current_wal_insert_lsn() AS from_lsn, pg_relation_size('grow') AS bytes \gset
INSERT INTO grow VALUES (repeat('x', 3000));
SELECT pg_relation_size('grow') = :bytes + current_setting('block_size')::bigint, count(*)
FROM pg_get_wal_block_info(:'from_lsn', pg_current_wal_insert_lsn(), false)
WHERE resource_manager = 'XLOG' AND record_type = 'FPI' AND relfilenode = pg_relation_filenode('grow');
SELECT count(*) = 1 AND max(delta) <= 100
FROM (
  SELECT sum(block_data_length) AS delta
  FROM pg_get_wal_block_info(:'from_lsn', pg_current_wal_insert_lsn(), false)
  WHERE resource_manager = 'Generic' AND relfilenode = pg_relation_filenode('grow')
  GROUP BY start_lsn HAVING count(*) = 3
) AS growth;
CREATE TABLE hot (id bigint PRIMARY KEY, grp int, v bigint, body text) USING sift_table;
INSERT INTO hot VALUES (1, 1, 9, '');
UPDATE hot SET v = 9 WHERE id = 1;
SELECT pg_current_wal_insert_lsn() AS from_lsn \gset
UPDATE hot SET v = 10 WHERE id = 1;
SELECT pg_current_wal_insert_lsn() AS update_lsn \gset
SELECT id FROM hot WHERE id = 1 FOR UPDATE \gset
SELECT pg_current_wal_insert_lsn() AS lock_lsn \gset
SELECT count(DISTINCT start_lsn) = 1 AND count(*) = 3 AND sum(block_data_length) <= 130
FROM pg_get_wal_block_info(:'from_lsn', :'update_lsn', false)
WHERE resource_manager = 'Generic' AND relfilenode = pg_relation_filenode('hot');
SELECT count(DISTINCT start_lsn) = 1 AND count(*) = 2 AND sum(block_data_length) <= 45
FROM pg_get_wal_block_info(:'update_lsn', :'lock_lsn', false)
WHERE resource_manager = 'Generic' AND relfilenode = pg_relation_filenode('hot');
CHECKPOINT;
SELECT pg_current_wal_insert_lsn() AS from_lsn \gset
UPDATE hot SET v = 11 WHERE id = 1;
SELECT count(DISTINCT start_lsn), count(*)
FROM pg_get_wal_block_info(:'from_lsn', pg_current_wal_insert_lsn(), false)
WHERE resource_manager = 'Generic' AND relfilenode = pg_relation_filenode('hot');
SQL
) || bail "WAL inspection failed"
{
	IFS= read -r extension
	IFS= read -r growth_delta
	IFS= read -r update_delta
	IFS= read -r lock_delta
	IFS= read -r atomic_update
} <<<"$out"
check "single-page extensions initialize their pages in the extension record" test "$extension" = "t|0"
check "the page link omits zero-filled row slots" test "$growth_delta" = "t"
check "the update delta omits zero padding and unchanged bytes" test "$update_delta" = "t"
check "the lock delta omits zero padding and unchanged bytes" test "$lock_delta" = "t"
check "the replacement row and both tombstone pages share one WAL record" test "$atomic_update" = "1|3"

crash uw
node_start uw || bail "recovery failed"
check "the primary key finds the replacement after replay" \
	test "$(sql uw "SET enable_seqscan = off" "SELECT v FROM hot WHERE id = 1")" = 11
check "the recovered table has exactly one visible version" test "$(sql uw "SELECT count(*) FROM hot")" = 1

sess_open uw reader
reader="$(dir uw)/reader.out"
sess_say reader "SET enable_seqscan = off; BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 'before ' || v FROM hot WHERE id = 1;"
wait_for "grep -q '^before 11$' '$reader'" 30 || bail "reader did not prime the tombstone cache"
sql uw "DO \$\$ BEGIN FOR i IN 1..300 LOOP UPDATE hot SET v = v + 1 WHERE id = 1; END LOOP; END \$\$" >/dev/null ||
	bail "updates did not cross a tombstone page"
sess_say reader "SELECT 'same snapshot ' || v FROM hot WHERE id = 1; COMMIT; SELECT 'new snapshot ' || v FROM hot WHERE id = 1;"
check "the cached reader keeps the old version for the repeatable snapshot" wait_for "grep -q '^same snapshot 11$' '$reader'" 30
check "the next snapshot follows the cached tail across page growth" wait_for "grep -q '^new snapshot 311$' '$reader'" 30
sql uw "VACUUM hot" >/dev/null || bail "vacuum failed"
sess_say reader "SELECT 'rewritten ' || v FROM hot WHERE id = 1;"
check "the cached reader follows the rewritten log" wait_for "grep -q '^rewritten 311$' '$reader'" 30
sess_close reader
finish
