\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET enable_seqscan = off;
SET sift.agg_force = on;
SET work_mem = '64kB';

CREATE TABLE items (id int, k1 text COLLATE "C", k2 text COLLATE "POSIX", payload text);
INSERT INTO items
SELECT i,
       'k' || (i % 17),
       'v' || (i % 23),
       repeat(chr(97 + (i % 13)), 3000) || (i % 29)
FROM generate_series(1, 20000) i;
CREATE INDEX items_ix ON items USING sift_col (id, k1, k2, payload);
VACUUM (FREEZE, ANALYZE) items;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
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

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE doc jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO doc;
	RETURN doc;
END $$;

CREATE TEMP TABLE facts (k1 text PRIMARY KEY, k2 text);
INSERT INTO facts VALUES
	('coll_string_agg', 'SELECT k2, string_agg(DISTINCT k1 COLLATE "C", '','' ORDER BY k1 COLLATE "C") FROM items GROUP BY k2'),
	('coll_jsonb_object_agg', 'SELECT id % 10, jsonb_object_agg(DISTINCT k1, k2) FROM items GROUP BY id % 10'),
	('spilled_mode', 'SELECT k1, left(mode() WITHIN GROUP (ORDER BY payload), 16), length(mode() WITHIN GROUP (ORDER BY payload)) FROM items GROUP BY k1'),
	('spilled_array_agg', 'SELECT k1, array_length(array_agg(DISTINCT payload), 1) FROM items GROUP BY k1');

WITH plans AS MATERIALIZED (SELECT k1, k2, pg_temp.plan_of(k2) AS doc FROM facts)
SELECT k1,
       pg_temp.same(k2) AS matching,
       doc #>> '{0,Plan,Custom Plan Provider}' = 'Sift Aggregate' AS pushed,
       (doc #>> '{0,Plan,Sift,I/O and Memory,Peak Memory}')::bigint <= 2097152 AS bounded
FROM plans ORDER BY k1;

DROP TABLE facts, items;
DROP EXTENSION pg_sift_helpers, pg_sift;
