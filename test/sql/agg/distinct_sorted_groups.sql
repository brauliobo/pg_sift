-- A COUNT(DISTINCT) of groups whose keys the set compares by their values, not their bytes (a numeric of several scales: 1.0 is 1.00), that spills past work_mem: the partitions
-- too big for a table are counted by a sort, which counts a value once in each group however its key is written. The counts are the heap's.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
CREATE TABLE facts (id int, value_num numeric, counter_a int);
-- 60000 rows of 40000 values: the distinct values of a group outgrow a work_mem of 64kB several times
INSERT INTO facts SELECT i, CASE WHEN i % 2 = 0 THEN (i % 5)::numeric ELSE round((i % 5)::numeric, 2) END, i % 40000 FROM generate_series(1, 60000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, value_num, counter_a);
VACUUM ANALYZE facts;

CREATE FUNCTION answer(sql text, scan bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text; BEGIN
	PERFORM set_config('sift.enable_agg', scan::text, true);
	EXECUTE 'SELECT string_agg(t::text, '';'' ORDER BY t::text) FROM (' || sql || ') t' INTO r;
	RETURN r;
END $$;
SET work_mem = '64kB';
SET sift.agg_force = on;
SELECT answer(q, true) = answer(q, false) AS same, answer(q, true) AS counts
FROM (SELECT 'SELECT value_num::float8 AS g, count(DISTINCT counter_a) FROM facts GROUP BY value_num' AS q) x;
RESET work_mem;
RESET sift.agg_force;
DROP FUNCTION answer(text, bool);
DROP TABLE facts;
