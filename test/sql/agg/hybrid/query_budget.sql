\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE TABLE samples (id int, score int, tags int[], body text) WITH (autovacuum_enabled = off);
INSERT INTO samples SELECT i, i % 41, ARRAY[i % 7], CASE WHEN i % 2 = 0 THEN 'alpha' ELSE 'beta' END FROM generate_series(1,8192) i;
CREATE INDEX samples_col ON samples USING sift_col (id, score, tags) WITH (key_order = 'id', array_lengths = on);
CREATE INDEX samples_text ON samples USING sift (body);
VACUUM ANALYZE samples;
SET sift.agg_force = on;
SET enable_seqscan = off;
SET enable_sort = off;
SET work_mem = '64kB';
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION measured(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, FORMAT JSON) ' || q INTO j;
    RETURN j;
END $$;
SELECT measured('SELECT id FROM samples ORDER BY score DESC, id LIMIT 2048') AS plan \gset
SELECT :'plan'::jsonb::text LIKE '%Sift Top-N%' AS topn,
       :'plan'::jsonb::text NOT LIKE '%Top-N Candidate Rows%' AS sorted;
SELECT array_agg(id ORDER BY pos) = (SELECT array_agg(id ORDER BY score DESC, id)
    FROM (SELECT i id, i % 41 score FROM generate_series(1,8192) i ORDER BY score DESC, id LIMIT 2048) s) AS exact
FROM (SELECT id, row_number() OVER () pos FROM (SELECT id FROM samples ORDER BY score DESC, id LIMIT 2048) s) t;
SET work_mem = '1MB';
RESET sift.agg_force;
RESET enable_seqscan;
RESET enable_sort;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET max_parallel_workers_per_gather = 2;
SELECT measured('SELECT sum(score) FROM samples WHERE body @@> ''alpha''') AS plan \gset
SELECT :'plan'::jsonb::text LIKE '%Sift Hybrid Aggregate%' AS hybrid,
       jsonb_path_query_first(:'plan', '$.**."Bridge Budget"')::int *
       (1 + jsonb_path_query_first(:'plan', '$.**."Workers Planned"')::int) BETWEEN 524286 AND 524288 AS bounded;
SELECT sum(score) = (SELECT sum(i % 41) FROM generate_series(1,8192) i WHERE i % 2 = 0) AS exact
FROM samples WHERE body @@> 'alpha';
SET work_mem = '64kB';
SET max_parallel_workers_per_gather = 0;
SELECT array_agg(i % 37) AS small, array_agg(i) AS large FROM generate_series(1,8192) i \gset
SELECT count(*) = 8192 AS repeated FROM samples WHERE body @@> 'alpha' OR tags && :'small'::int[];
SELECT count(*) = 8192 - 8192 / 14 AS distinct_values FROM samples WHERE body @@> 'alpha' OR tags && :'large'::int[];
SET sift.agg_force = on;
SET enable_seqscan = off;
SET enable_sort = off;
SET work_mem = '4MB';
SELECT measured('SELECT id FROM samples ORDER BY score DESC, id LIMIT 2048')::text LIKE '%Top-N Candidate Rows%' AS tournament;
SELECT count(*) = 3 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'agg.hybrid.arrays' AND unit = 'count' AND resource_id IN ('eval_array.visits', 'query_grow.visits', 'query_insert.visits');
SELECT count(*) = 1 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'agg.topn.winners' AND unit = 'count' AND resource_id IN ('win_add.visits');
DROP FUNCTION measured(text);
DROP TABLE samples;
DROP EXTENSION pg_sift_test, pg_sift;
