CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET sift.test_agg_par_min_rows = 0;
SET sift.agg_force = on;
CREATE TABLE morsel_rows (id int, v int) USING sift_table;
-- Multiple full granules are needed on each side of the predicate.
INSERT INTO morsel_rows SELECT i, i FROM generate_series(1, 65536) i;
VACUUM (FREEZE, ANALYZE) morsel_rows;

CREATE FUNCTION pg_temp.morsel_plan() RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF)
		SELECT count(*), sum(id) FROM morsel_rows WHERE v <= 16000' INTO p;
	RETURN p;
END $$;
SELECT jsonb_path_exists(p, '$.**."Workers Planned" ? (@ > 0)') AS parallel,
       jsonb_path_exists(p, '$.**."Pruned By Zone Map" ? (@ > 0)') AS pruned
FROM pg_temp.morsel_plan() p;
SELECT count(*) = 16000 AND sum(id) = 128008000 AS exact
FROM morsel_rows WHERE v <= 16000;

DROP TABLE morsel_rows;
DROP EXTENSION pg_sift;
