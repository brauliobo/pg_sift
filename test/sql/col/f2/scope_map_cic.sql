\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE TABLE links (entity int, tenant int, PRIMARY KEY (entity, tenant));
INSERT INTO links SELECT i, i % 4 FROM generate_series(0, 63) i;
CREATE TABLE facts (id int, entity int, day date, metrics jsonb);
INSERT INTO facts
SELECT i, i % 64, date '2025-01-01' + i / 256,
	(SELECT jsonb_object_agg('k' || k, i * k) FROM generate_series(1, 16) k WHERE (i + k) % 17 <> 0)
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) links;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_base ON facts USING sift_col (id, entity, day, metrics)
	WITH (key_order = 'day, id', time_slice = '1 day', paths = 'metrics.* float8', preagg = 'off', track_changes = 'ctid');
CREATE INDEX CONCURRENTLY facts_scope ON facts USING sift_scope (entity, day)
	WITH (pairs = 'links(entity, tenant) using links_pkey', measures = 'metrics.*');

CREATE TEMP VIEW totals AS
SELECT count(*), sum((metrics->>'k1')::float8) AS first_key, sum((metrics->>'k16')::float8) AS last_key
FROM facts WHERE entity IN (SELECT entity FROM links WHERE tenant = 1);
DO $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) CREATE TEMP TABLE actual AS TABLE totals' INTO p;
	IF NOT jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")') THEN
		RAISE EXCEPTION 'expected stored summary';
	END IF;
END $$;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;
SELECT NOT EXISTS (TABLE totals EXCEPT ALL TABLE actual)
   AND NOT EXISTS (TABLE actual EXCEPT ALL TABLE totals) AS same;
DROP VIEW totals;
DROP TABLE facts, links;
DROP EXTENSION pg_sift;
