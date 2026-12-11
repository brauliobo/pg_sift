\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.test_agg_par_min_rows = 0;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '4MB';
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET parallel_leader_participation = off;
SET jit = off;

CREATE TABLE tail_prune (id int, v text) WITH (autovacuum_enabled = false, parallel_workers = 2);

CREATE FUNCTION pg_temp.tail_prune(nparts int)
RETURNS TABLE (partitions bigint, with_l0 bigint, with_delta bigint, hydrated bigint,
               workers int, parallel_sift bool, serial_sift bool, serial_diff bigint, heap_diff bigint)
LANGUAGE plpgsql AS $$
DECLARE
	q constant text := 'SELECT id, v, count(*) FROM tail_prune WHERE id BETWEEN 1 AND 510 GROUP BY id, v';
	p jsonb;
	before bigint;
BEGIN
	CREATE INDEX tail_prune_idx ON tail_prune USING sift_col (id, v) WITH (key_order = 'id');
	PERFORM sift._test_f2_split_many('tail_prune_idx', 1, NULL, nparts - 1, 512);
	INSERT INTO tail_prune SELECT 2 * i, 'old' FROM generate_series(0, nparts * 256 - 1) i;
	PERFORM sift._test_f2_stage_flush('tail_prune_idx');
	PERFORM sift._test_f2_slab_flush('tail_prune_idx', part_id, key_lo) FROM sift._test_f2_partitions('tail_prune_idx');
	UPDATE tail_prune SET v = 'patched' WHERE id % 512 = 2;
	INSERT INTO tail_prune SELECT 512 * i + 3, 'slab' FROM generate_series(0, nparts - 1) i;
	PERFORM sift._test_f2_stage_flush('tail_prune_idx');
	ANALYZE tail_prune;

	SELECT count(*), count(*) FILTER (WHERE has_slab) INTO partitions, with_l0 FROM sift._test_f2_partitions('tail_prune_idx');
	SELECT count(*) INTO with_delta FROM sift.col_extents('tail_prune_idx') WHERE what = 'col_delta';
	SET LOCAL max_parallel_workers_per_gather = 2;
	before := sift._test_f2_plan_tail_hydrations();
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) CREATE TEMP TABLE tail_par ON COMMIT DROP AS ' || q INTO p;
	hydrated := sift._test_f2_plan_tail_hydrations() - before;
	SELECT max(w::text::int) INTO workers FROM jsonb_path_query(p, '$.**."Workers Launched"') w;
	parallel_sift := jsonb_path_exists(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Parallel Aware" == true)');

	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) CREATE TEMP TABLE tail_serial ON COMMIT DROP AS ' || q INTO p;
	serial_sift := jsonb_path_exists(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Parallel Aware" == false)');
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE 'CREATE TEMP TABLE tail_heap ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO serial_diff FROM ((TABLE tail_par EXCEPT ALL TABLE tail_serial)
		UNION ALL (TABLE tail_serial EXCEPT ALL TABLE tail_par)) d;
	SELECT count(*) INTO heap_diff FROM ((TABLE tail_par EXCEPT ALL TABLE tail_heap)
		UNION ALL (TABLE tail_heap EXCEPT ALL TABLE tail_par)) d;
	TRUNCATE tail_prune;
	DROP INDEX tail_prune_idx;
	RETURN NEXT;
END $$;

SELECT * FROM pg_temp.tail_prune(8);
SELECT * FROM pg_temp.tail_prune(48);
DROP TABLE tail_prune;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
