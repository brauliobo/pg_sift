\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '1MB';
SET sift.test_limits = 'scope_build_mem_min=524288,f2_granule_rows=64,scope_pool_inline=4096';

CREATE TABLE membership (item int, grp int, PRIMARY KEY (item, grp));
CREATE TABLE readings (item int, d date, v int);
INSERT INTO membership SELECT i, 1 FROM generate_series(1, 40000) i;
INSERT INTO membership VALUES (1, 2);
INSERT INTO readings SELECT i, date '2020-01-01' + i % 8, i % 67 FROM generate_series(1, 40000) i;
VACUUM (FREEZE, ANALYZE) membership, readings;
CREATE TABLE reference AS SELECT * FROM readings;
CREATE INDEX readings_idx ON readings USING sift_col (item, d, v)
    WITH (key_order = 'item, d', scope = 'grp: item -> membership(item, grp)');
SELECT count(*) FROM sift._test_mem_highwater(true) \gset
SELECT sift._test_f2_scope_rebuild('readings_idx') = 0 AS rebuilt;
SELECT clustered, dirty_keys = 0 AS clean FROM sift.scope_stats('readings_idx');
SELECT bool_and(peak <= budget * 3 / 2) AS routes_bounded FROM sift._test_mem_highwater() WHERE scope = 'scope_build';
CREATE VIEW actual AS SELECT grp, count(*), sum(v) FROM readings JOIN membership USING (item) GROUP BY grp;
CREATE VIEW wanted AS SELECT grp, count(*), sum(v) FROM reference JOIN membership USING (item) GROUP BY grp;
SELECT NOT EXISTS ((TABLE actual EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE actual)) AS exact;

DROP INDEX readings_idx;
TRUNCATE readings, reference, membership;
INSERT INTO membership SELECT i, i FROM generate_series(1, 256) i;
INSERT INTO membership VALUES (257, 1);
INSERT INTO readings SELECT 1, date '2000-01-01' + i, i % 67 FROM generate_series(1, 8192) i;
INSERT INTO readings SELECT i, date '2000-01-01', i % 67 FROM generate_series(2, 257) i;
INSERT INTO reference TABLE readings;
VACUUM (FREEZE, ANALYZE) membership, readings;
CREATE INDEX readings_idx ON readings USING sift_col (item, d, v)
    WITH (key_order = 'item, d', scope = 'grp: item -> membership(item, grp)');
SELECT count(*) FROM sift._test_mem_highwater(true) \gset
SELECT FROM sift._test_f2_scope_build_stats(true);
SELECT sift._test_f2_scope_rebuild('readings_idx') = 0 AS rebuilt;
SELECT runs >= 2 AS merged FROM sift._test_f2_scope_build_stats(true);
SELECT bool_and(peak <= budget * 3 / 2) AS hot_key_bounded FROM sift._test_mem_highwater() WHERE scope = 'scope_build';
SELECT NOT EXISTS ((TABLE actual EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE actual)) AS exact;
WITH by_month AS (
    SELECT date_trunc('month', d), count(*), sum(v) FROM readings JOIN membership USING (item)
    WHERE grp = 1 AND d BETWEEN date '2001-02-07' AND date '2021-09-13' GROUP BY 1
), expected AS (
    SELECT date_trunc('month', d), count(*), sum(v) FROM reference JOIN membership USING (item)
    WHERE grp = 1 AND d BETWEEN date '2001-02-07' AND date '2021-09-13' GROUP BY 1
)
SELECT NOT EXISTS ((TABLE by_month EXCEPT ALL TABLE expected) UNION ALL
                   (TABLE expected EXCEPT ALL TABLE by_month)) AS exact_time_range;
SELECT count(*) = 0 AS valid FROM sift.check('readings_idx', true);
SELECT count(*) = 14 AND bool_and(backend_visits > 0) AS exercised
FROM sift._test_phases()
WHERE phase_id = 'scope.build.windows' AND unit = 'count'
    AND resource_id IN ('build_end_emit.visits',
                    'emit_key_nodes_coalesced_pool.visits',
                    'fold_key.visits',
                    'save_time.visits',
                    'merge_time.visits',
                    'sbld_key_reset_cb.visits',
                    'sbld_unspill.visits',
                    'sort_batch.visits',
                    'sort_grow.visits',
                    'sort_merge.visits',
                    'scsort_finish.visits',
                    'scsort_put.visits',
                    'homes_keep_part.visits',
                    'remap_arrival.visits');
DROP VIEW actual, wanted;
DROP TABLE membership, readings, reference;
RESET sift.test_limits;
RESET maintenance_work_mem;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
