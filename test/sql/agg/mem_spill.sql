-- An aggregate whose groups the planner underestimates by more than hash memory allows (statistics that predate a bulk load) returns the rows the
-- normal plan returns: the groups of its table, or the rows of the groups it has no room for, go to partitions on disk (grouping sets, a generic aggregate
-- with a combine function, an ordered scan on a text key, an ordered-set aggregate, an aggregate that sorts its input).
CREATE EXTENSION pg_sift;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE stale (id int, g int, v int);
ALTER TABLE stale SET (autovacuum_enabled = false);
INSERT INTO stale SELECT i, i % 10, i % 100 FROM generate_series(1, 400) i;
CREATE INDEX stale_col ON stale USING sift_col (id, g, v);
VACUUM (FREEZE, ANALYZE) stale;
-- 20,000 groups where the statistics say 10
INSERT INTO stale SELECT i, i, i % 100 FROM generate_series(401, 20400) i;

SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
SET sift.agg_force = on;

-- one statement: the plan it gets, whether its table spilled, and the rows of the scan against the rows of the normal plan
CREATE FUNCTION stale_case(q text) RETURNS TABLE (shape text, spilled boolean, rows bigint, differ bigint) LANGUAGE plpgsql AS $$
DECLARE l text; scan boolean := false; sp boolean := false;
BEGIN
	DROP TABLE IF EXISTS got;
	DROP TABLE IF EXISTS want;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		scan := scan OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)';
		sp := sp OR l ~ 'I/O and Memory: .* [1-9][0-9]* spills?';
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE got AS ' || q;
	SET sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE want AS ' || q;
	RESET sift.enable_agg;
	RETURN QUERY SELECT CASE WHEN scan THEN 'SiftAgg' ELSE 'heap' END, sp, (SELECT count(*) FROM got),
		(SELECT count(*) FROM (SELECT * FROM got EXCEPT ALL SELECT * FROM want UNION ALL SELECT * FROM want EXCEPT ALL SELECT * FROM got) d);
END $$;

-- grouping sets spill: the groups of every set, the total included, are the heap's
SELECT * FROM stale_case('SELECT g, count(*) AS n, sum(v) AS s FROM stale GROUP BY GROUPING SETS ((g), ())');
SELECT * FROM stale_case('SELECT g, v, count(*) AS n, min(id) AS m, avg(v) AS a FROM stale GROUP BY GROUPING SETS ((g, v), (g), ())');
SELECT * FROM stale_case('SELECT g, v, count(*) AS n, sum(v::float8) AS s FROM stale GROUP BY GROUPING SETS ((g), (v), ())');
SELECT * FROM stale_case('SELECT g, count(*) AS n, grouping(g) AS gr FROM stale GROUP BY GROUPING SETS ((g), ()) ORDER BY g');
SELECT * FROM stale_case('SELECT g, count(*) AS n FROM stale WHERE id < 0 GROUP BY GROUPING SETS ((g), ())');
-- a generic aggregate with a combine function spills its states: the states of a group met in two tables are combined
SELECT * FROM stale_case('SELECT g, bit_or(v) AS b FROM stale GROUP BY g');
SELECT * FROM stale_case('SELECT g, bit_and(v) AS b, bool_or(v > 50) AS o FROM stale GROUP BY g');

-- a text key in order, an ordered-set aggregate and an aggregate that sorts its input
SELECT * FROM stale_case('SELECT g::text AS g, count(*) AS n FROM stale GROUP BY g::text ORDER BY 1');
SELECT * FROM stale_case('SELECT g, percentile_cont(0.5) WITHIN GROUP (ORDER BY v) AS p FROM stale GROUP BY g');
SELECT * FROM stale_case('SELECT g, string_agg(v::text, '','' ORDER BY v) AS s FROM stale GROUP BY g');

-- the rows reach the client once (extended protocol, a parameter, a limit)
SELECT g::text AS g, count(*) AS n FROM stale WHERE v >= $1 GROUP BY g::text ORDER BY 1 LIMIT 3 \bind 0 \g
SELECT g::text AS g, count(*) AS n FROM stale GROUP BY g::text ORDER BY 1 LIMIT 3;

-- a prepared statement: the generic plan is the one that meets the table, run twice
SET plan_cache_mode = force_generic_plan;
PREPARE q AS SELECT g::text AS g, count(*) AS n FROM stale GROUP BY g::text ORDER BY 1;
PREPARE s AS SELECT g, count(*) AS n, sum(v) AS s FROM stale GROUP BY GROUPING SETS ((g), ());
CREATE TEMP TABLE prep_got AS EXECUTE q;
CREATE TEMP TABLE prep_again AS EXECUTE q;
CREATE TEMP TABLE prep_gotsets AS EXECUTE s;
SET sift.enable_agg = off;
CREATE TEMP TABLE prep_want AS SELECT g::text AS g, count(*) AS n FROM stale GROUP BY g::text;
CREATE TEMP TABLE prep_wantsets AS SELECT g, count(*) AS n, sum(v) AS s FROM stale GROUP BY GROUPING SETS ((g), ());
RESET sift.enable_agg;
SELECT (SELECT count(*) FROM prep_got) AS rows,
       (SELECT count(*) FROM (TABLE prep_got EXCEPT ALL TABLE prep_want UNION ALL TABLE prep_want EXCEPT ALL TABLE prep_got) d) AS differ,
       (SELECT count(*) FROM (TABLE prep_again EXCEPT ALL TABLE prep_want UNION ALL TABLE prep_want EXCEPT ALL TABLE prep_again) d) AS differ_again,
       (SELECT count(*) FROM (TABLE prep_gotsets EXCEPT ALL TABLE prep_wantsets UNION ALL TABLE prep_wantsets EXCEPT ALL TABLE prep_gotsets) d) AS differ_sets;
DEALLOCATE q;
DEALLOCATE s;
RESET plan_cache_mode;

-- a cursor whose first fetch meets the table
BEGIN;
DECLARE c CURSOR FOR SELECT g::text AS g, count(*) AS n FROM stale GROUP BY g::text ORDER BY 1;
FETCH 3 FROM c;
MOVE FORWARD ALL IN c;
COMMIT;

-- percentile_cont of a group of more values than hash memory (300,000 among 30,000 small groups): the values of the group merged from the partitions go to a sort, so that the
-- groups hold no more than their memory at any step (0.15 of the allowance of the test build), with or without keys of grouping sets and a COUNT(DISTINCT) beside it
CREATE TABLE hot (id int, g int, k int, v float8) WITH (autovacuum_enabled = false);
INSERT INTO hot SELECT i, CASE WHEN i % 11 = 0 THEN i ELSE 0 END, i % 7, (i::bigint * 7919 % 100003)::float8 FROM generate_series(1, 400) i;
CREATE INDEX hot_col ON hot USING sift_col (id, g, k, v);
VACUUM (FREEZE, ANALYZE) hot;
-- Keep the small group estimate while adding 300,000 values to group 0 and 30,000 groups that drive the spill.
INSERT INTO hot SELECT i, CASE WHEN i % 11 = 0 THEN i ELSE 0 END, i % 7, (i::bigint * 7919 % 100003)::float8 FROM generate_series(401, 330000) i;
SET sift.test_mem_budget_scale = 0.15;
SELECT * FROM stale_case('SELECT g, percentile_cont(0.5) WITHIN GROUP (ORDER BY v) AS p FROM hot GROUP BY g');
SELECT * FROM stale_case('SELECT g, count(*) AS n, percentile_cont(0.25) WITHIN GROUP (ORDER BY v) AS p FROM hot GROUP BY ROLLUP (g)');
SELECT * FROM stale_case('SELECT g, count(DISTINCT k) AS d, percentile_cont(0.5) WITHIN GROUP (ORDER BY v) AS p FROM hot GROUP BY g');
RESET sift.test_mem_budget_scale;
DROP TABLE hot;

DROP FUNCTION stale_case(text);
DROP TABLE stale;
DROP EXTENSION pg_sift;
