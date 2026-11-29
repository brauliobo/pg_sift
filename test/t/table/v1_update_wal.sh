#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
[[ -n ${SIFT_TESTING:-} ]] || { skip 4 "needs Format 1 table creation"; finish; }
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
CREATE TABLE hot (id int PRIMARY KEY, v int) USING sift_table;
INSERT INTO hot VALUES (1, 9);
UPDATE hot SET v = 10 WHERE id = 1;
CHECKPOINT;
SELECT pg_current_wal_insert_lsn() AS from_lsn \gset
UPDATE hot SET v = 11 WHERE id = 1;
SELECT count(DISTINCT start_lsn), count(*)
FROM pg_get_wal_block_info(:'from_lsn', pg_current_wal_insert_lsn(), false)
WHERE resource_manager = 'Generic' AND relfilenode = pg_relation_filenode('hot');
SQL
) || bail "WAL inspection failed"
check "single-page extensions initialize their pages in the extension record" test "${out%%$'\n'*}" = "t|0"
check "the replacement row and both tombstone pages share one WAL record" test "${out#*$'\n'}" = "1|3"

crash uw
node_start uw || bail "recovery failed"
check "the primary key finds the replacement after replay" \
	test "$(sql uw "SET enable_seqscan = off" "SELECT v FROM hot WHERE id = 1")" = 11
check "the recovered table has exactly one visible version" test "$(sql uw "SELECT count(*) FROM hot")" = 1
finish
