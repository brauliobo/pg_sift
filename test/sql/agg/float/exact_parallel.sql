SET client_min_messages = warning;
SET sift.agg_force = on;
SET sift.agg_exact_float = on;
SET sift.test_agg_par_min_rows = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET debug_parallel_query = on;

CREATE TABLE exact_values (g int, r float4, d float8);
INSERT INTO exact_values SELECT i % 7, i % 11, i % 13 FROM generate_series(1, 3000) i;
CREATE INDEX exact_values_col ON exact_values USING sift_col (g, r, d) WITH (key_order = 'off', preagg = 'off');
VACUUM (FREEZE, ANALYZE) exact_values;

\ir test/common/sql/agg/base.sql

CREATE FUNCTION exact_workers(q text) RETURNS TABLE (scan bool, serial bool, same bool) LANGUAGE plpgsql AS $$
DECLARE l text; plan text := ''; answer text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (VERBOSE, COSTS OFF) ' || q LOOP
		plan := plan || l || E'\n';
	END LOOP;
	scan := plan LIKE '%Custom Scan (Sift Aggregate)%';
	serial := plan NOT LIKE '%Gather%';
	answer := runq(q, true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	same := answer NOT LIKE 'ERR %' AND answer = runq(q, false);
	PERFORM set_config('max_parallel_workers_per_gather', '2', true);
	RETURN NEXT;
END $$;

\pset format unaligned
SELECT agg, w.* FROM (VALUES ('sum(r)'), ('avg(r)'), ('sum(DISTINCT d)'), ('avg(DISTINCT d)'),
	('sum(DISTINCT r)'), ('avg(DISTINCT r)')) v(agg),
	LATERAL exact_workers(format('SELECT g, %s FROM exact_values GROUP BY g', agg)) w
ORDER BY agg;

DROP TABLE exact_values;
DROP FUNCTION exact_workers(text), outcome, runq, runs_in_scan, pushed;
