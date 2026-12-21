--
-- Repeated compaction and fold passes must not immediately relocate parts
-- written in the same pass, and explicit shrink must still relocate them.
--
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

DROP TABLE IF EXISTS ctsg_col, ctsg_tbl, ctsg_ts CASCADE;

CREATE TABLE ctsg_col (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO ctsg_col
SELECT i, (i % 64) + 1, timestamptz '2025-01-01 00:00:00+00' + (i || ' seconds')::interval,
       i, repeat(md5(i::text), 4)
FROM generate_series(1, 16384) i;

CREATE INDEX ctsg_col_idx ON ctsg_col
    USING sift_col (entity_id, ts, val, t1)
    WITH (key_order = 'entity_id, ts');
VACUUM ctsg_col;

CREATE TEMP TABLE ctsg_metrics (label text, part_bytes bigint, wal_bytes bigint);

DELETE FROM ctsg_col WHERE id <= 2000;
INSERT INTO ctsg_col VALUES (16385, 1, '2025-01-01 00:00:01+00', 1, repeat(md5('16385'), 4));
SELECT pg_current_wal_lsn() AS c1_0 \gset
SELECT * FROM sift.maintain('ctsg_col_idx') \g /dev/null
SELECT pg_current_wal_lsn() AS c1_1 \gset
INSERT INTO ctsg_metrics
SELECT 'col_round1',
       (SELECT bytes FROM sift.col_segments('ctsg_col_idx') ORDER BY gen DESC LIMIT 1),
       pg_wal_lsn_diff(:'c1_1', :'c1_0');

DELETE FROM ctsg_col WHERE id > 2000 AND id <= 3900;
INSERT INTO ctsg_col VALUES (16386, 2, '2025-01-01 00:00:02+00', 2, repeat(md5('16386'), 4));
SELECT pg_current_wal_lsn() AS c2_0 \gset
SELECT * FROM sift.maintain('ctsg_col_idx') \g /dev/null
SELECT pg_current_wal_lsn() AS c2_1 \gset
INSERT INTO ctsg_metrics
SELECT 'col_round2',
       (SELECT bytes FROM sift.col_segments('ctsg_col_idx') ORDER BY gen DESC LIMIT 1),
       pg_wal_lsn_diff(:'c2_1', :'c2_0');

CREATE TABLE ctsg_tbl (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO ctsg_tbl SELECT * FROM ctsg_col;
VACUUM ctsg_tbl;

UPDATE ctsg_tbl SET val = val + 1 WHERE id = 6000;
INSERT INTO ctsg_tbl VALUES (16387, 3, '2025-01-01 00:00:03+00', 3, repeat(md5('16387'), 4));
SELECT pg_current_wal_lsn() AS t1_0 \gset
SELECT * FROM sift.maintain('ctsg_tbl') \g /dev/null
SELECT pg_current_wal_lsn() AS t1_1 \gset
INSERT INTO ctsg_metrics
SELECT 'tbl_fold1',
       (SELECT bytes FROM sift.table_segments('ctsg_tbl') ORDER BY gen DESC LIMIT 1),
       pg_wal_lsn_diff(:'t1_1', :'t1_0');

UPDATE ctsg_tbl SET val = val + 1 WHERE id = 6000;
INSERT INTO ctsg_tbl VALUES (16388, 4, '2025-01-01 00:00:04+00', 4, repeat(md5('16388'), 4));
SELECT pg_current_wal_lsn() AS t2_0 \gset
SELECT * FROM sift.maintain('ctsg_tbl') \g /dev/null
SELECT pg_current_wal_lsn() AS t2_1 \gset
INSERT INTO ctsg_metrics
SELECT 'tbl_fold2',
       (SELECT bytes FROM sift.table_segments('ctsg_tbl') ORDER BY gen DESC LIMIT 1),
       pg_wal_lsn_diff(:'t2_1', :'t2_0');

SELECT label,
       wal_bytes::numeric / greatest(part_bytes, 1) < 1.5 AS wal_ok
FROM ctsg_metrics
WHERE label IN ('col_round2', 'tbl_fold2')
ORDER BY label;

SELECT sift.check('ctsg_col_idx') AS col_check;
SELECT sift.check('ctsg_tbl') AS tbl_check;

-- Explicit shrink path keeps full relocation.
SELECT sift._test_f2_tail_shrink('ctsg_col_idx') IS NOT NULL AS shrink_ran;

-- Keep parity across col and table.
INSERT INTO ctsg_col VALUES (16387, 3, '2025-01-01 00:00:03+00', 3, repeat(md5('16387'), 4)),
                            (16388, 4, '2025-01-01 00:00:04+00', 4, repeat(md5('16388'), 4));
UPDATE ctsg_col SET val = val + 2 WHERE id = 6000;
SELECT count(*) AS parity_diff FROM (
    (SELECT id, entity_id, val FROM ctsg_col EXCEPT ALL SELECT id, entity_id, val FROM ctsg_tbl)
    UNION ALL
    (SELECT id, entity_id, val FROM ctsg_tbl EXCEPT ALL SELECT id, entity_id, val FROM ctsg_col)
) d;

DROP TABLE ctsg_col, ctsg_tbl CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
