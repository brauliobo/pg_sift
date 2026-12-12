SET client_min_messages = warning;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts AS SELECT i AS id, i % 257 AS k, i % 17 AS v FROM generate_series(1,4096) i;
CREATE INDEX facts_col ON facts USING sift_col (id,k,v);
VACUUM (FREEZE, ANALYZE) facts;
SET max_parallel_workers_per_gather = 0;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE expected AS SELECT k, count(*), sum(v) FROM facts GROUP BY k;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.agg_force = on;
SET sift.test_agg_par_min_rows = 0;
SET max_parallel_workers_per_gather = 2;
SET parallel_leader_participation = on;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET hash_mem_multiplier = 1;
CREATE FUNCTION check_grants(kb int, OUT aggregate_plan boolean, OUT workers int, OUT mismatches int)
LANGUAGE plpgsql AS $$
DECLARE p json;
BEGIN
	PERFORM set_config('work_mem', kb || 'kB', true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS
		SELECT k, count(*), sum(v) FROM facts GROUP BY k' INTO p;
	aggregate_plan := p::text LIKE '%"Custom Plan Provider": "Sift Aggregate"%';
	workers := coalesce((p->0->'Plan'->>'Workers Launched')::int, 0);
	SELECT count(*) INTO mismatches FROM ((TABLE got EXCEPT ALL TABLE expected)
		UNION ALL (TABLE expected EXCEPT ALL TABLE got)) d;
	DROP TABLE got;
END $$;
\pset format unaligned
SELECT * FROM check_grants(512);
SELECT * FROM check_grants(8192);
DROP FUNCTION check_grants(int);
DROP TABLE facts;
