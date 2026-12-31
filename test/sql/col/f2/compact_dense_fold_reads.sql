\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE cd_dense (id int, g int, v bigint, cat text) WITH (autovacuum_enabled = false);
INSERT INTO cd_dense
SELECT i, i % 100, (i * 31) % 10000, 'c' || (i % 20)
FROM generate_series(1, 16384) i;
CREATE INDEX cd_dense_ix ON cd_dense USING sift_col (id, g, v, cat);
VACUUM (FREEZE, ANALYZE) cd_dense;

-- Update both granules densely (8,192 rows x 3 columns + tid remap > FOLD_WIN_MAX_PATCHES) so
-- compaction folds in bounded slices without first materializing a full-granule map.
UPDATE cd_dense SET v = v + 1, g = g + 1, cat = 'd' || (id % 20);

SELECT pg_stat_force_next_flush() AS f1, pg_stat_clear_snapshot() AS f2 \gset
SELECT coalesce(idx_blks_read + idx_blks_hit, 0) AS before_blks
FROM pg_statio_user_indexes WHERE indexrelname = 'cd_dense_ix' \gset

VACUUM cd_dense;

SELECT pg_stat_force_next_flush() AS f3, pg_stat_clear_snapshot() AS f4 \gset
SELECT 'dense_fold_reads_bounded',
       coalesce(idx_blks_read + idx_blks_hit, 0) - :before_blks < 1172
FROM pg_statio_user_indexes WHERE indexrelname = 'cd_dense_ix';

SET enable_seqscan = off;
SELECT 'exact_rows',
       count(*) = 16384
       AND sum(v) = (SELECT sum(((i * 31) % 10000) + 1) FROM generate_series(1, 16384) i)
       AND sum(g) = (SELECT sum((i % 100) + 1) FROM generate_series(1, 16384) i)
       AND count(*) FILTER (WHERE cat LIKE 'd%') = 16384
FROM cd_dense;
SET enable_seqscan = on;
SELECT 'valid', count(*) = 0 FROM sift.check('cd_dense_ix');

DROP TABLE cd_dense;
DROP EXTENSION pg_sift;
