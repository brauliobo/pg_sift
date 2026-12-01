-- Parallel 40 COUNT(DISTINCT) aggregates (ungrouped & grouped) and 2 SUM(float8) aggregates on compute threads and Gather, with exact parity against sift.enable_agg = off.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers = 8;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET sift.test_agg_par_min_rows = 0;
SET sift.test_limits = 'f2_granule_rows=2048';
SET extra_float_digits = 3;

CREATE TABLE facts AS
SELECT i,
       (i % 13)::int AS grp,
       (i % 40 + 1)::int AS k,
       (i * 17 % 997)::int AS v,
       ((i % 97) / 8.0)::float8 AS f1,
       ((i % 53) / 4.0)::float8 AS f2
FROM generate_series(1, 40960) AS i;

CREATE INDEX facts_col ON facts USING sift_col (grp, k, v, f1, f2);
VACUUM (ANALYZE, FREEZE) facts;

CREATE FUNCTION check_par_parity(q text, OUT parallel boolean, OUT same boolean) LANGUAGE plpgsql AS $f$
DECLARE
	pl text := '';
	ln text;
	par text;
	ref text;
	old_agg text := current_setting('sift.enable_agg');
	old_w text := current_setting('max_parallel_workers_per_gather');
BEGIN
	FOR ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		pl := pl || ln || E'\n';
	END LOOP;
	parallel := pl LIKE '%Gather%' AND pl LIKE '%Parallel Custom Scan (Sift Aggregate)%';
	EXECUTE 'SELECT string_agg(t::text, E''\n'') FROM (' || q || ') AS t' INTO par;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE 'SELECT string_agg(t::text, E''\n'') FROM (' || q || ') AS t' INTO ref;
	PERFORM set_config('sift.enable_agg', old_agg, true);
	PERFORM set_config('max_parallel_workers_per_gather', old_w, true);
	same := par IS NOT DISTINCT FROM ref;
END $f$;

DO $$
DECLARE
	aggs text := (
		SELECT string_agg(format('count(DISTINCT v) FILTER (WHERE k = %s) AS d%s', i, i), ', ')
		FROM generate_series(1, 40) AS i
	);
	r1 record;
	r2 record;
BEGIN
	SELECT * INTO r1 FROM check_par_parity('SELECT ' || aggs || ' FROM facts');
	IF NOT r1.parallel OR NOT r1.same THEN
		RAISE EXCEPTION 'ungrouped 40-COUNT(DISTINCT) failed: parallel=%, same=%', r1.parallel, r1.same;
	END IF;
	SELECT * INTO r2 FROM check_par_parity('SELECT grp, ' || aggs || ' FROM facts GROUP BY grp ORDER BY grp');
	IF NOT r2.parallel OR NOT r2.same THEN
		RAISE EXCEPTION 'grouped 40-COUNT(DISTINCT) failed: parallel=%, same=%', r2.parallel, r2.same;
	END IF;
END $$;
SELECT '40_distinct_ok' AS status;

-- 2 SUM(float8) under Gather
SELECT * FROM check_par_parity('SELECT grp, sum(f1), sum(f2) FROM facts GROUP BY grp ORDER BY grp');

-- 2 SUM(float8) on compute threads (default parallel_setup_cost > 0) on Format 2, plus parity
RESET parallel_setup_cost;
SET work_mem = '64MB';
DO $$
DECLARE
	q text := 'SELECT v, sum(f1), sum(f2) FROM facts GROUP BY v ORDER BY v';
	ln text;
	threaded int := 0;
	par text;
	ref text;
	f1_mode text := coalesce(current_setting('sift.test_create_format1', true), 'off');
BEGIN
	FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF ln ~ '\d+ folded by threads' THEN
			threaded := coalesce(substring(ln from '(\d+) folded by threads')::int, 0);
		END IF;
	END LOOP;
	IF f1_mode <> 'on' AND threaded = 0 THEN
		RAISE EXCEPTION 'expected compute threads for 2 SUM(float8) on Format 2 (folded by threads = %)', threaded;
	END IF;
	EXECUTE 'SELECT string_agg(t::text, E''\n'') FROM (' || q || ') AS t' INTO par;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE 'SELECT string_agg(t::text, E''\n'') FROM (' || q || ') AS t' INTO ref;
	IF par IS DISTINCT FROM ref THEN
		RAISE EXCEPTION '2 SUM(float8) parity mismatch';
	END IF;
END $$;
SELECT 'two_float8_threads_ok' AS status;

DROP FUNCTION check_par_parity(text);
DROP TABLE facts;
DROP EXTENSION pg_sift;
