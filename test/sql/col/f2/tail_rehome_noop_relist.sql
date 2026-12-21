\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE tail_rehome_items (
    id bigint NOT NULL,
    group_id int NOT NULL,
    ts date NOT NULL,
    k1 int NOT NULL,
    val int NOT NULL
) WITH (autovacuum_enabled = false);

-- 900 daily parts (~36 partlist pages, crossing the 32-page resume budget).
INSERT INTO tail_rehome_items
SELECT d, (d % 50) + 1, DATE '2021-01-01' + (d - 1), d % 2, d
FROM generate_series(1, 900) d;

VACUUM (FREEZE) tail_rehome_items;

CREATE INDEX tail_rehome_items_col ON tail_rehome_items USING sift_col (id, group_id, ts, k1, val)
    WITH (key_order = 'group_id, ts', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');

SELECT blocks_before AS initial_blocks FROM sift.maintain('tail_rehome_items_col') \gset

DELETE FROM tail_rehome_items WHERE ts < DATE '2021-01-01' + 150;
VACUUM tail_rehome_items;

SELECT pg_current_wal_insert_lsn() AS l_chg0 \gset
DO $$
DECLARE
    i int;
BEGIN
    FOR i IN 1..12 LOOP
        PERFORM sift.maintain('tail_rehome_items_col');
    END LOOP;
END $$;
SELECT pg_current_wal_insert_lsn() AS l_chg1 \gset

SELECT blocks_after < :initial_blocks AS tail_shrank
FROM sift.maintain('tail_rehome_items_col');

SELECT pg_current_wal_insert_lsn() AS l_noop0 \gset
SELECT status FROM sift.maintain('tail_rehome_items_col');
SELECT pg_current_wal_insert_lsn() AS l_noop1 \gset

SELECT pg_wal_lsn_diff(:'l_noop1', :'l_noop0') < pg_wal_lsn_diff(:'l_chg1', :'l_chg0') / 100
    OR pg_wal_lsn_diff(:'l_noop1', :'l_noop0') = 0 AS noop_wal_quiet;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT k1, count(*)::bigint AS cnt, sum(val)::bigint AS sum_v
FROM tail_rehome_items GROUP BY k1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT k1, count(*)::bigint AS cnt, sum(val)::bigint AS sum_v
FROM tail_rehome_items GROUP BY k1;

SELECT count(*) AS differences
FROM ((SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
      UNION ALL
      (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)) d;
COMMIT;

SELECT count(*) AS issues FROM sift.check('tail_rehome_items_col', true);

DROP TABLE tail_rehome_items;
DROP EXTENSION pg_sift;
RESET sift.test_create_format1;
RESET sift.async_maintenance;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
