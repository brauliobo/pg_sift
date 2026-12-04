-- A count(DISTINCT) of no keys beside an aggregate whose state does not fit an accumulator (array_agg, percentile_cont, mode, string_agg) runs in one process: the parallel plan that
-- hands the distinct values to the partitions by hash keeps each participant's other states in a slot of fixed size. Each statement answers as the heap does; plan prints the shape.
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=2048';
SET client_min_messages = warning;
SET max_parallel_workers = 8;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 3;
CREATE TABLE dt AS
SELECT i, (i * 31 % 1000)::int8 AS v, (i % 97)::int AS x, (i % 50)::float8 AS f, 's' || (i % 7) AS t FROM generate_series(1::int8, 48000::int8) AS i;
CREATE INDEX dt_col ON dt USING sift_col (v, x, f, t);
VACUUM (ANALYZE, FREEZE) dt;
SET sift.agg_force = on;
CREATE FUNCTION plan(q text) RETURNS text LANGUAGE plpgsql AS $f$
DECLARE line text; out text := '';
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line ~ 'Gather|Sift Aggregate|Parallel Strategy' THEN out := out || trim(line) || '; '; END IF;
	END LOOP;
	RETURN out;
END $f$;
CREATE FUNCTION answer(q text, sift boolean) RETURNS text LANGUAGE plpgsql AS $f$
DECLARE a text;
BEGIN
	PERFORM set_config('sift.enable_agg', sift::text, true);
	EXECUTE 'SELECT string_agg(r::text, '','') FROM (' || q || ') AS r' INTO a;
	RETURN a;
END $f$;
CREATE TABLE dq (n int, q text);
INSERT INTO dq VALUES
	(1, 'SELECT count(DISTINCT v), array_length(array_agg(x), 1) FROM dt'),
	(2, 'SELECT count(DISTINCT v), percentile_cont(0.5) WITHIN GROUP (ORDER BY f) FROM dt'),
	(3, 'SELECT count(DISTINCT v), mode() WITHIN GROUP (ORDER BY x) FROM dt'),
	(4, 'SELECT count(DISTINCT v), length(string_agg(t, '','')) FROM dt'),
	(5, 'SELECT count(DISTINCT v), sum(x) FROM dt');
SELECT n, answer(q, true) = answer(q, false) AS same, plan(q) FROM dq ORDER BY n;
DROP TABLE dq, dt;
DROP FUNCTION plan(text), answer(text, boolean);
