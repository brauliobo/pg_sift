-- COUNT(DISTINCT) and the values of the groups across the states a small work_mem empties and reuses: a state recycled for the next partition of a spill keeps no string, value or generic key
-- of the one before (its counts would grow, or its memory with every partition), and a table that spills while its distinct pairs sit by group number counts each pair once, whether the run is
-- serial or parallel. Every answer is that of the query with sift.enable_agg off; the memory of each statement stays within its budget (the test library fails a statement over it).
SET client_min_messages = warning;
SET hash_mem_multiplier = 1;
SET sift.agg_force = on;

CREATE TABLE r92_events (grp int, v text, w int, m text) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO r92_events SELECT i % 5000, 'v' || (i * 7) % 61, (i * 13) % 997, 'm' || (i * 31) % 89 FROM generate_series(1, 50000) i;
CREATE INDEX r92_events_col ON r92_events USING sift_col (grp, v, w, m);
CREATE TABLE r92_items (id uuid, m text) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO r92_items SELECT md5((i % 20000)::text)::uuid, 'm' || i % 17 FROM generate_series(1, 50000) i;
CREATE INDEX r92_items_col ON r92_items USING sift_col (id, m);
CREATE TABLE r92_wide (grp int, v int, m int) WITH (autovacuum_enabled = false, parallel_workers = 2);
-- 50000 groups of 4 rows: the partitions of a parallel run spill past 64kB, and a group has several distinct values to count once
INSERT INTO r92_wide SELECT (i * 7919) % 50000, i % 4001, i FROM generate_series(1, 200000) i;
CREATE INDEX r92_wide_col ON r92_wide USING sift_col (grp, v, m);
VACUUM (FREEZE, ANALYZE) r92_events, r92_items, r92_wide;

-- spilled: the plan of Sift Aggregate went to its spill; differ: the rows its answer and the one of PostgreSQL do not share
CREATE FUNCTION r92_case(q text, wm text, workers int) RETURNS TABLE (spilled boolean, groups bigint, differ bigint) LANGUAGE plpgsql AS $$
DECLARE l text; sp boolean := false;
BEGIN
	PERFORM set_config('work_mem', wm, true);
	PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		sp := sp OR l ~ 'I/O and Memory: .* [1-9][0-9]* spills?';
	END LOOP;
	DROP TABLE IF EXISTS got;
	DROP TABLE IF EXISTS want;
	EXECUTE 'CREATE TEMP TABLE got AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE want AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN QUERY SELECT sp, (SELECT count(*) FROM got),
		(SELECT count(*) FROM ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got)) d);
END $$;

-- P0-1: the strings of a dictionary column with the text winners of 5000 groups, and the 20000 generic uuid keys of another, through the states a serial spill and the partitions of a
-- parallel run empty and reuse
SELECT 'dict_distinct_text_max' AS name, * FROM r92_case($q$SELECT grp, count(DISTINCT v), max(m) FROM r92_events GROUP BY grp$q$, '64kB', 0);
SELECT 'dict_distinct_text_max_par' AS name, * FROM r92_case($q$SELECT grp, count(DISTINCT v), max(m) FROM r92_events GROUP BY grp$q$, '64kB', 2);
SELECT 'uuid_generic_keys' AS name, * FROM r92_case($q$SELECT id, count(DISTINCT m), min(m) FROM r92_items GROUP BY id$q$, '64kB', 0);
SELECT 'uuid_generic_keys_par' AS name, * FROM r92_case($q$SELECT id, count(DISTINCT m), min(m) FROM r92_items GROUP BY id$q$, '64kB', 2);
-- P0-2: the pairs of 50000 groups of a parallel run and of a serial one with two distinct counts, one filtered, that open after the table spilled
SELECT 'par_distinct_max' AS name, * FROM r92_case($q$SELECT grp, count(DISTINCT v), max(m) FROM r92_wide GROUP BY grp$q$, '64kB', 2);
SELECT 'two_distinct_filter' AS name, * FROM r92_case($q$SELECT grp, count(DISTINCT v) FILTER (WHERE m % 3 = 0) AS a, count(DISTINCT v % 97) AS b FROM r92_wide GROUP BY grp$q$, '64kB', 0);
SELECT 'events_two_distinct' AS name, * FROM r92_case($q$SELECT grp, count(DISTINCT w) FILTER (WHERE w % 2 = 0) AS a, count(DISTINCT v) AS b FROM r92_events GROUP BY grp$q$, '64kB', 0);

DROP FUNCTION r92_case(text, text, int);
DROP TABLE r92_events, r92_items, r92_wide;
