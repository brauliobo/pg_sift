-- Rewrites that change targetlist/HAVING shapes (CASE-to-FILTER, null-measure rewrites, offset sums) keep outputs as written on the parallel Gather path so Gather and
-- enclosing nodes find every expression by equal(), while running Parallel Sift Aggregate with workers and matching the normal plan across NULL, unmatched-group, and empty-input cases.
SET client_min_messages = warning;
SET sift.async_maintenance = off;
CREATE TABLE pc (id int, g int, x int) WITH (autovacuum_enabled = false);
INSERT INTO pc
SELECT i,
       i % 5,
       CASE
           WHEN i % 5 = 2 THEN NULL
           WHEN i % 5 = 3 THEN 0
           WHEN i % 11 = 0 THEN NULL
           ELSE (i % 7) + 1
       END
FROM generate_series(1, 40000) i;
CREATE INDEX pc_col ON pc USING sift_col (id, g, x);
VACUUM ANALYZE pc;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET sift.agg_force = on;
CREATE FUNCTION co_rows(q text, push bool) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE r jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', push::text, true);
	EXECUTE format('SELECT jsonb_agg(to_jsonb(q) ORDER BY to_jsonb(q)::text) FROM (%s) q', q) INTO r;
	RETURN r;
END $$;
CREATE FUNCTION co_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; scan bool := false; gather bool := false;
BEGIN
	PERFORM set_config('sift.enable_agg', 'true', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		scan := scan OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)';
		gather := gather OR l LIKE '%Gather%';
	END LOOP;
	RETURN CASE WHEN NOT scan THEN 'normal' WHEN gather THEN 'parallel' ELSE 'serial' END;
END $$;
SELECT n, co_plan(q) AS plan, co_rows(q, true) = co_rows(q, false) AS same
FROM (VALUES
	('01 case else 0',         'SELECT sum(CASE WHEN g = 1 THEN x ELSE 0 END) FROM pc'),
	('02 case else 0 groups',  'SELECT g, sum(CASE WHEN g = 1 THEN x ELSE 0 END) FROM pc GROUP BY g'),
	('03 case no else',        'SELECT g, sum(CASE WHEN id % 3 = 0 THEN x END), count(CASE WHEN x > 2 THEN 1 END) FROM pc GROUP BY g'),
	('04 case in an order',    'SELECT g, sum(CASE WHEN g = 1 THEN x ELSE 0 END) s FROM pc GROUP BY g ORDER BY s, g'),
	('05 offset sum',          'SELECT g, sum(x + 1) FROM pc GROUP BY g'),
	('06 as written',          'SELECT g, sum(x), count(*) FILTER (WHERE x > 3) FROM pc GROUP BY g'),
	('07 case all-null group', 'SELECT g, sum(CASE WHEN g = 2 THEN x ELSE 0 END), sum(CASE WHEN g = 2 THEN x END), count(CASE WHEN g = 2 THEN 1 END) FROM pc GROUP BY g'),
	('08 case empty input',    'SELECT sum(CASE WHEN x > 2 THEN x ELSE 0 END), sum(CASE WHEN x > 2 THEN x END), count(CASE WHEN x > 2 THEN 1 END) FROM pc WHERE id % 5 = 9'),
	('09 case expr + having',  'SELECT g, sum(CASE WHEN x > 2 THEN x ELSE 0 END) + 1 FROM pc GROUP BY g HAVING sum(CASE WHEN x > 2 THEN x ELSE 0 END) > 0')
) v(n, q)
ORDER BY n;
DROP FUNCTION co_rows(text, bool), co_plan(text);
DROP TABLE pc;
