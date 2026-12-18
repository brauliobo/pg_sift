\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '128MB';
SET sift.async_maintenance = off;

-- A summary whose stored runs split one merged part admits the overlay rows of the part once:
-- a lag at the 16,384-row floor reads the summary, one more row takes the join, and both answer like PostgreSQL.
CREATE TABLE split_links (m int NOT NULL, k int NOT NULL, active bool NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX split_direct ON split_links (m, k) WHERE active;
INSERT INTO split_links SELECT m, (m - 1) / 2048, true FROM generate_series(1, 32768) m;
CREATE TABLE split_events WITH (autovacuum_enabled = false) AS
SELECT i id, i m, date '2025-01-01' + i % 31 AS day, i % 5 kind, 'v' || i % 250 a, i % 19 y FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) split_events, split_links;
SET sift.test_limits = 'f2_granule_rows=128,rowbuf_rows=1024';
CREATE INDEX split_base ON split_events USING sift_col (id, m, day, kind, a, y)
	WITH (key_order = 'm,day', preagg = 'off', track_changes = 'ctid');
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX split_rollup ON split_events USING sift_scope (m, day)
	WITH (pairs = 'split_links(m,k) using split_direct', dims = 'kind,a', measures = 'y', refresh = 'manual');
UPDATE split_events SET y = y + 1 WHERE id IN (1, 8192, 16384, 32767);
SELECT status FROM sift.maintain('split_rollup') \g /dev/null
SELECT sift.merge('split_base', true) \g /dev/null
SELECT status FROM sift.maintain('split_rollup') \g /dev/null
SELECT 'parts', count(*), sum(rows) FROM sift.parts('split_base');

CREATE FUNCTION pg_temp.source() RETURNS text LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF, FORMAT JSON) SELECT a, count(*), sum(y) FROM split_events
		WHERE m IN (SELECT m FROM split_links WHERE active AND k = 0) GROUP BY a' INTO p;
	RETURN jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}';
END $$;
CREATE FUNCTION pg_temp.lag(n int) RETURNS void LANGUAGE sql AS $$
	INSERT INTO split_events SELECT id + 65536 + (SELECT count(*) FROM split_events WHERE id > 65536), m, day, kind, a, y
		FROM split_events WHERE id <= n;
	SELECT sift._test_f2_slab_flush('split_base', part_id, key_lo) FROM sift._test_f2_partitions('split_base') WHERE has_slab;
$$;
CREATE TEMP VIEW totals AS SELECT a, count(*) n, sum(y) s
	FROM split_events WHERE m IN (SELECT m FROM split_links WHERE active AND k = 0) GROUP BY a;

CREATE FUNCTION pg_temp.parity() RETURNS text LANGUAGE plpgsql AS $$
DECLARE live jsonb; plain jsonb;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	SELECT jsonb_agg(t ORDER BY a) INTO live FROM totals t;
	PERFORM set_config('sift.agg_force', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_scan', 'off', true);
	SELECT jsonb_agg(t ORDER BY a) INTO plain FROM totals t;
	RETURN concat_ws('|', live = plain, (SELECT sum((e->>'n')::int) FROM jsonb_array_elements(live) e));
END $$;

SET sift.agg_force = on;
SELECT pg_temp.lag(16384) \g /dev/null
SELECT 'lag', count(*), pg_temp.source(), pg_temp.parity() FROM split_events WHERE id > 65536;
SELECT pg_temp.lag(1) \g /dev/null
SELECT 'lag', count(*), pg_temp.source(), pg_temp.parity() FROM split_events WHERE id > 65536;
SELECT 'verified', NOT EXISTS (SELECT FROM sift.check('split_rollup', true));
DROP TABLE split_events, split_links CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
