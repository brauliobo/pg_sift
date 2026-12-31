-- Granules with as many keys as the one before them, but other keys: the compute threads of an unnest count each element under the key of its own granule.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET jit = off;
SET work_mem = '64MB';
SET parallel_setup_cost = 1e9;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 6, jsonb_build_object('a' || lpad((i / 8192)::text, 3, '0'), i % 5, 'b' || lpad((i / 8192)::text, 3, '0'), i % 3)
-- Ten full 8192-row granules force repeated dictionary changes after the worker slots have been reused.
FROM generate_series(0, 81919) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) facts;
CREATE FUNCTION outcome(workers int) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
	RETURN sift_helpers.agg_check_outcome($q$SELECT kv.key, count(*) AS n, sum(f.entity_id) AS total
		FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv WHERE f.entity_id > 0 GROUP BY 1$q$);
END $$;
SELECT outcome(0) AS serial, outcome(2) AS threads;
DROP FUNCTION outcome(integer);
DROP TABLE facts;
DROP EXTENSION pg_sift_helpers;
