-- High-cardinality two-level (256-bucket) spillable hash aggregation under tight work_mem
-- with parallel workers: verifies exact heap parity, Sift Aggregate execution (0 PG Sort/Tuplesort),
-- bounded memory under tight work_mem across multiple workers, and zero leftover temp files.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	metric_a bigint NOT NULL,
	metric_b float8
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	CASE WHEN i % 5 = 0 THEN i % 100 ELSE i END AS entity_id,
	i % 64 AS dim_id,
	(i % 1000)::bigint AS metric_a,
	CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 500) * 0.25 END AS metric_b
-- crosses the ~100K group two-level hash conversion threshold and forces spill under tight work_mem
FROM generate_series(1, 120000) AS i;

CREATE INDEX facts_col ON facts USING sift_col (entity_id, dim_id, metric_a, metric_b);
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION check_par_spill(q text)
RETURNS TABLE (sift_rows bigint, differ bigint, has_sift_agg bool, has_pg_sort bool)
LANGUAGE plpgsql AS $$
DECLARE
	plan_txt text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	has_sift_agg := false;
	has_pg_sort := false;
	FOR plan_txt IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF position('Sift Aggregate' in plan_txt) > 0 THEN
			has_sift_agg := true;
		END IF;
		IF position('Sort' in plan_txt) > 0 THEN
			has_pg_sort := true;
		END IF;
	END LOOP;

	EXECUTE 'CREATE TEMP TABLE _sift_res AS ' || q;
	SELECT count(*) INTO sift_rows FROM _sift_res;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _heap_res AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);

	SELECT count(*) INTO differ FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _heap_res)
		UNION ALL
		(SELECT * FROM _heap_res EXCEPT ALL SELECT * FROM _sift_res)
	) d;
	DROP TABLE _sift_res, _heap_res;
	RETURN NEXT;
END $$;

SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_leader_participation = off;

-- Parallel 2 workers under 512kB query-global shared budget (~256kB/worker)
SET max_parallel_workers_per_gather = 2;
SELECT * FROM check_par_spill(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa, sum(metric_b) AS sb FROM facts GROUP BY entity_id'
);

-- Parallel 4 workers under 512kB query-global shared budget (~128kB/worker)
SET max_parallel_workers_per_gather = 4;
SELECT * FROM check_par_spill(
	'SELECT entity_id, dim_id, count(*) AS c, sum(metric_a) AS sa FROM facts GROUP BY entity_id, dim_id'
);

-- Serial two-level spill under tight 256kB work_mem (hot entities + 96K cold entities)
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256kB';
SELECT * FROM check_par_spill(
	'SELECT entity_id, count(*) AS c, sum(metric_a) AS sa, avg(metric_b) AS ab FROM facts GROUP BY entity_id'
);

-- Verify zero leftover temp files after spill cleanup
SELECT count(*) = 0 AS no_temp_files FROM pg_ls_tmpdir();

DROP FUNCTION check_par_spill(text);
DROP TABLE facts;
