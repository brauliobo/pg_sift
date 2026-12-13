\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET work_mem = '64kB';
SET statement_timeout = '30s';
SET enable_seqscan = off;

CREATE TABLE events (id int, tenant_id int, category_id int, status smallint, value_num int, label uuid, set_id int, label_a interval);
INSERT INTO events
SELECT id, nullif(id % 173, 0), id % 31, id % 7,
       CASE WHEN id < 12000 THEN id WHEN id <> 24000 THEN (id / 128) % 31 END,
       md5((id % 4093)::text)::uuid,
       CASE WHEN id < 2048 THEN id % 509 ELSE 10000 END,
       CASE WHEN id % 2 = 0 THEN (id % 4093) * interval '1 day' ELSE (id % 4093) * interval '24 hours' END
FROM generate_series(1, 24000) id;
CREATE INDEX events_col ON events USING sift_col (id, tenant_id, category_id, status, value_num, label, set_id, label_a) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) events;

CREATE TABLE facts (id int, tenant_id int, value_num int);
INSERT INTO facts SELECT id, 1, id % 97 FROM generate_series(1, 24000) id;
ANALYZE facts;
UPDATE facts SET tenant_id = CASE WHEN id <= 5000 THEN id % 4093 ELSE 5000 END;
CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, value_num) WITH (preagg = 'off');
VACUUM (FREEZE) facts;

CREATE FUNCTION pg_temp.spill_same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE want text; got text;
BEGIN
	SET LOCAL enable_seqscan = on;
	SET LOCAL sift.enable_agg = off;
	want := sift_helpers.sorted_rows(q);
	SET LOCAL enable_seqscan = off;
	SET LOCAL sift.enable_agg = on;
	got := sift_helpers.sorted_rows(q);
	RETURN got IS NOT DISTINCT FROM want;
END $$;

CREATE FUNCTION pg_temp.spill_plan(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	RETURN plan;
END $$;

CREATE TEMP TABLE cases (kind text PRIMARY KEY, label text, counter_a int);
INSERT INTO cases VALUES
	('frozen rows', 'SELECT tenant_id, jsonb_array_length(jsonb_agg(value_num)) FROM facts GROUP BY tenant_id', 480),
	('generic distinct', 'SELECT label, count(DISTINCT value_num), count(*) FROM events GROUP BY label', 1600),
	('generic equal keys', 'SELECT extract(epoch FROM label_a), count(DISTINCT category_id % 2) FROM events GROUP BY label_a', 1600),
	('cube', 'SELECT tenant_id, category_id, status, grouping(tenant_id, category_id, status), sum(value_num) FROM events GROUP BY CUBE (tenant_id, category_id, status)', 3800),
	('rollup', 'SELECT tenant_id, category_id, status, grouping(tenant_id, category_id, status), sum(value_num) FROM events GROUP BY ROLLUP (tenant_id, category_id, status)', 3400),
	('skew distinct', 'SELECT set_id, count(DISTINCT value_num), sum(id) FROM events GROUP BY set_id', 900),
	('distinct rows', 'SELECT DISTINCT tenant_id, status FROM events', 500);

WITH plans AS MATERIALIZED (SELECT *, pg_temp.spill_plan(label) AS doc FROM cases)
SELECT kind, pg_temp.spill_same(label) AS matching,
       doc #>> '{0,Plan,Custom Plan Provider}' = 'Sift Aggregate' AS pushed,
       (doc #>> '{0,Plan,Temp Written Blocks}')::int BETWEEN 1 AND counter_a
           AND (doc #>> '{0,Plan,Sift,I/O and Memory,Peak Memory}')::bigint <= 1048576
           AND (kind <> 'skew distinct' OR (doc #>> '{0,Plan,Sift,I/O and Memory,Spill Count}')::bigint < 24000) AS bounded
FROM plans ORDER BY kind;

SET max_parallel_workers_per_gather = 1;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET seq_page_cost = 100;
SET random_page_cost = 100;
SET work_mem = '512kB';

\set keeper 'SELECT tenant_id, count(*), sum(value_num) FROM facts GROUP BY tenant_id'
WITH plan AS MATERIALIZED (SELECT pg_temp.spill_plan(:'keeper') AS doc)
SELECT pg_temp.spill_same(:'keeper') AS matching,
       jsonb_path_exists(doc, '$.** ? (@."Parallel Strategy" == "Partial aggregation and merge")') AS two_stage,
       (doc #>> '{0,Plan,Temp Written Blocks}')::int <= 1000 AS bounded
FROM plan;

SET parallel_setup_cost = 1000;
SET work_mem = '16MB';
CREATE TABLE orders (id int, tenant_id int, value_num int, status smallint);
INSERT INTO orders
SELECT id, CASE WHEN id <> 50000 THEN id % 97 END, CASE WHEN id <> 50000 THEN (id / 32768) % 5 END, id % 3
-- Seventeen 8192-row granules let the threads fold sixteen when one contains the NULL key.
FROM generate_series(1, 132000) id;
CREATE INDEX orders_col ON orders USING sift_col (id, tenant_id, value_num, status) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) orders;

TRUNCATE cases;
INSERT INTO cases VALUES
	('parallel group null', 'SELECT tenant_id, count(*), sum(value_num) FROM orders GROUP BY tenant_id', 0),
	('parallel distinct null', 'SELECT tenant_id, count(*), count(DISTINCT value_num) FROM orders GROUP BY tenant_id', 0),
	('parallel distinct seal', 'SELECT tenant_id, status, count(DISTINCT value_num) FROM orders WHERE id <> 50000 GROUP BY tenant_id, status', 0);
WITH plans AS MATERIALIZED (SELECT *, pg_temp.spill_plan(label) AS doc FROM cases)
SELECT kind, pg_temp.spill_same(label) AS matching,
       (doc #>> '{0,Plan,Sift,Granules,Folded By Threads}')::int >= 16 AS threaded,
       (doc #>> '{0,Plan,Sift,Granules,Replayed After Threading}')::int = counter_a AS bounded
FROM plans ORDER BY kind;

DROP TABLE orders, facts, events;
DROP EXTENSION pg_sift_helpers, pg_sift;
