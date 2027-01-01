# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	CREATE TABLE lpm (id int, v int) WITH (autovacuum_enabled = off);
	CREATE INDEX lpm_idx ON lpm USING sift_col (id, v) WITH (key_order = 'id');
	SELECT sift._test_f2_split_many('lpm_idx', 1, NULL, 7, 1000);
	INSERT INTO lpm SELECT g, g * 3 FROM generate_series(1, 8000) g;
	CREATE FUNCTION lpm_fetch(n int) RETURNS int[] LANGUAGE plpgsql AS $$
	DECLARE c refcursor := 'lpm_cur'; r record; ids int[] := ARRAY[]::int[];
	BEGIN
		FOR i IN 1..n LOOP
			FETCH c INTO r;
			EXIT WHEN NOT FOUND;
			ids := array_append(ids, r.id);
		END LOOP;
		RETURN ids;
	END $$;
}

setup { SELECT sift._test_f2_slab_flush('lpm_idx', part_id, key_lo) FROM sift._test_f2_partitions('lpm_idx'); }
setup { ANALYZE lpm; }
teardown { DROP TABLE lpm; DROP FUNCTION lpm_fetch(int); }

session reader
setup
{
	SET sift.backend_cache_kb = 0;
	SET enable_seqscan = off;
	SET enable_bitmapscan = off;
	SET max_parallel_workers_per_gather = 0;
}
step start_scan
{
	BEGIN ISOLATION LEVEL REPEATABLE READ;
	EXPLAIN (COSTS OFF) SELECT id FROM lpm WHERE id > 0;
	DECLARE lpm_cur CURSOR FOR SELECT id FROM lpm WHERE id > 0;
	CREATE TEMP TABLE seen AS SELECT unnest(lpm_fetch(10)) AS id;
}
step finish_scan
{
	INSERT INTO seen SELECT unnest(lpm_fetch(10000));
	SELECT array_agg(id ORDER BY id) = ARRAY(SELECT generate_series(1, 8000)) AS same_rows FROM seen;
	CLOSE lpm_cur;
	COMMIT;
}

session maint
setup { SET sift.async_maintenance = off; }
step inspect { SELECT part_id,key_lo,nparts FROM sift._test_f2_partitions('lpm_idx'); }
step merge_parts { SELECT sift._test_f2_merge('lpm_idx', 7, 6000, 8, 7000); }
step vacuum_parts { VACUUM lpm; }
step check_parts { SELECT count(*) AS problems FROM sift.check('lpm_idx', true); }

permutation start_scan inspect merge_parts vacuum_parts finish_scan check_parts
