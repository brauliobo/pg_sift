-- Ranged spill_merge builds reuse freed extents before extending the file.
-- Covers both CREATE INDEX and REINDEX INDEX CONCURRENTLY.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '16MB';
SET client_min_messages = warning;

CREATE TABLE build_ext_reuse(
    id int PRIMARY KEY,
    k1 int NOT NULL,
    k2 date NOT NULL,
    tag text NOT NULL,
    val text NOT NULL
) WITH (autovacuum_enabled = false);

-- 250000 rows with maintenance_work_mem = 16MB crosses into multi-partition
-- ranged spill_merge with compressible payloads that trigger oversized extents.
INSERT INTO build_ext_reuse
SELECT g,
       1 + ((g * 7919) % 1000),
       date '2020-01-01' + (g % 1460),
       md5(g::text) || md5((g + 1)::text),
       repeat('blk_' || (g % 8)::text || '_', 24)
FROM generate_series(1, 250000) g; -- 250k rows force ranged spill_merge to allocate and reuse freed extents across builds

VACUUM (FREEZE, ANALYZE) build_ext_reuse;

CREATE INDEX build_ext_reuse_idx ON build_ext_reuse USING sift_col(id, k1, k2, tag, val)
    WITH (key_order = 'k1, k2');

SELECT partitions >= 2 AS ranged,
       free_bytes * 100 <= size_bytes * 10 AS free_bounded
  FROM sift.status('build_ext_reuse_idx');

SELECT count(*) AS check_issues FROM sift.check('build_ext_reuse_idx');

SELECT count(*) AS rows_idx,
       sum(id::bigint) AS sum_id
  FROM build_ext_reuse
 WHERE k1 BETWEEN 10 AND 50;

REINDEX INDEX CONCURRENTLY build_ext_reuse_idx;

SELECT partitions >= 2 AS ranged,
       free_bytes * 100 <= size_bytes * 10 AS free_bounded
  FROM sift.status('build_ext_reuse_idx');

SELECT count(*) AS check_issues FROM sift.check('build_ext_reuse_idx');

SELECT count(*) AS rows_reidx,
       sum(id::bigint) AS sum_id
  FROM build_ext_reuse
 WHERE k1 BETWEEN 10 AND 50;

SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) AS rows_seq,
       sum(id::bigint) AS sum_id
  FROM build_ext_reuse
 WHERE k1 BETWEEN 10 AND 50;
RESET enable_indexscan;
RESET enable_bitmapscan;

DROP TABLE build_ext_reuse;
RESET maintenance_work_mem;
RESET sift.async_maintenance;
RESET client_min_messages;
DROP EXTENSION pg_sift;
