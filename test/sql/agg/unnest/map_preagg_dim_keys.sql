-- LATERAL jsonb_each of a map joined to a dimension and filtered by an IN list of the same column: a granule is answered from the cubes of the map's members only when
-- every key the pull proves it holds is a key of the dimension. An IN list of the statement proves nothing of a dimension that holds fewer keys (an empty one, one of
-- some of them, or one of more than 4096 keys, whose push is its range), serial, with a second dimension, or in parallel workers. Every query keeps the answer of
-- the normal plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/base.sql

CREATE TABLE events (entity_id int NOT NULL, id int NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
-- 64 entities of 1024 rows each, in the order of the index: a granule holds the rows of one entity or a few
INSERT INTO events SELECT (i - 1) / 1024, i, jsonb_build_object('m_a', (i % 13) + 0.5, 'm_b', i % 5) FROM generate_series(1, 65536) i;
CREATE INDEX events_col ON events USING sift_col (entity_id, id, metrics) WITH (paths = 'metrics.* float8', preagg = 'rollup(metrics.*)');
VACUUM (FREEZE, ANALYZE) events;

CREATE TABLE no_entities (entity_id int PRIMARY KEY) WITH (autovacuum_enabled = false);
-- entities 8..15 of the IN list of 8..23 only
CREATE TABLE some_entities (entity_id int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO some_entities SELECT g FROM generate_series(8, 15) g;
-- entities 8..15, and 5000 entities past the table: more keys than an IN list of the pull holds, a range [8, 6000] over entities 16..23 it does not hold
CREATE TABLE wide_entities (entity_id int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO wide_entities SELECT g FROM generate_series(8, 15) g UNION ALL SELECT g FROM generate_series(1001, 6000) g;
-- every entity of the IN list
CREATE TABLE all_entities (entity_id int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO all_entities SELECT g FROM generate_series(0, 63) g;
ANALYZE no_entities, some_entities, wide_entities, all_entities;

CREATE FUNCTION grans(q text, OUT pushed bool, OUT parallel bool, OUT answered int, OUT parity bool) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	pushed := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
	parallel := jsonb_path_exists(j, '$.** ? (@."Workers Launched" > 0)');
	answered := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Answered From Stored Aggregates"') x), 0);
	parity := outcome(q, true) = outcome(q, false);
END $$;

-- 1. A dimension of every key of the IN list: its granules from the cubes
SELECT 'all_keys' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN all_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;

-- 2. An empty dimension and a dimension of some of the keys: the IN list of the statement answers for neither
SELECT 'empty_dim' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN no_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;
SELECT 'some_keys' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN some_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;

-- 3. A dimension of more than 4096 keys pushes its range: entities 16..23 are in it, not in the dimension
SELECT count(*) > 4096 AS past_in_list FROM wide_entities;
SELECT 'wide_dim' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN wide_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;

-- 4. The IN list of a second dimension answers for it alone, not for the wide one
SELECT 'two_dims' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN all_entities a ON a.entity_id = e.entity_id JOIN wide_entities w ON w.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE a.entity_id BETWEEN 8 AND 23 GROUP BY m.key') g;

-- 5. Parallel workers read the units with no keys of the dimensions: the IN list of the statement answers for no dimension there either
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SET min_parallel_table_scan_size = 0;
SELECT 'par_empty_dim' AS c, g.pushed, g.parallel, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN no_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;
SELECT 'par_some_keys' AS c, g.pushed, g.parallel, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN some_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;
SELECT 'par_wide_dim' AS c, g.pushed, g.parallel, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN wide_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;
SELECT 'par_all_keys' AS c, g.pushed, g.parallel, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN all_entities d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23) GROUP BY m.key') g;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;

DROP FUNCTION grans(text);
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP TABLE events, no_entities, some_entities, wide_entities, all_entities;
