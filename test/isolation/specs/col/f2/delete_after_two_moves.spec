# A row in a published Format 2 sift_col part moves twice via column-delta updates while a duplicate-value live sibling remains and a vacated heap TID is reused.
# Move 1 (A -> B) commits; VACUUM (INDEX_CLEANUP OFF) frees A so another row reuses it; then an open transaction performs Move 2 (B -> C) and deletes the row,
# flushing its staged delta and pending delete via a parallel read. A concurrent maintain fold samples running deleters before loading remaps and pauses at
# SIFT_DEL_FOLD_GATE while the deleter commits; after resuming and folding again, index scans, aggregates, and sift.check must match the heap with exact multiplicities.
# requires: col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_dtm (
		ref_id int PRIMARY KEY,
		tenant_id int NOT NULL,
		category_id int NOT NULL,
		value_num int NOT NULL,
		label text NOT NULL
	) WITH (autovacuum_enabled = off, fillfactor = 100);
	INSERT INTO iso_dtm
	SELECT i,
		CASE WHEN i IN (10, 11) THEN 10 ELSE i % 16 END,
		CASE WHEN i IN (10, 11) THEN 1 ELSE i % 4 END,
		CASE WHEN i IN (10, 11) THEN 100 ELSE i END,
		CASE WHEN i IN (10, 11) THEN 'dup' ELSE 'row_' || (i % 8) END
	FROM generate_series(1, 128) i;
	CREATE INDEX iso_dtm_ix ON iso_dtm USING sift_col (tenant_id, category_id, value_num, label);
	ANALYZE iso_dtm;

	CREATE TABLE iso_dtm_tids (tag text PRIMARY KEY, tid tid NOT NULL);
	INSERT INTO iso_dtm_tids VALUES ('orig_10', (SELECT ctid FROM iso_dtm WHERE ref_id = 10));

	CREATE FUNCTION iso_dtm_par_read(OUT ok bool) LANGUAGE plpgsql AS $$
	DECLARE n bigint;
	BEGIN
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		PERFORM set_config('max_parallel_workers_per_gather', '2', true);
		PERFORM set_config('parallel_setup_cost', '0', true);
		PERFORM set_config('parallel_tuple_cost', '0', true);
		PERFORM set_config('min_parallel_table_scan_size', '0', true);
		PERFORM set_config('min_parallel_index_scan_size', '0', true);
		SELECT count(*) INTO n FROM iso_dtm;
		ok := n > 0;
	END $$;

	CREATE FUNCTION iso_dtm_parity(OUT scan_diff bigint, OUT agg_ok bool, OUT check_errs bigint) LANGUAGE plpgsql AS $$
	DECLARE
		sift_agg text;
		heap_agg text;
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		PERFORM set_config('enable_seqscan', 'off', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		PERFORM set_config('sift.enable_agg', 'off', true);
		CREATE TEMP TABLE _dtm_idx ON COMMIT DROP AS
			SELECT tenant_id, category_id, value_num, label FROM iso_dtm WHERE tenant_id >= 0;

		PERFORM set_config('enable_seqscan', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'off', true);
		PERFORM set_config('sift.enable_agg', 'off', true);
		CREATE TEMP TABLE _dtm_heap ON COMMIT DROP AS
			SELECT tenant_id, category_id, value_num, label FROM iso_dtm WHERE tenant_id >= 0;

		SELECT count(*) INTO scan_diff FROM (
			(TABLE _dtm_idx EXCEPT ALL TABLE _dtm_heap)
			UNION ALL
			(TABLE _dtm_heap EXCEPT ALL TABLE _dtm_idx)
		) d;

		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		SELECT count(*) || ':' || sum(value_num) || ':' || count(*) FILTER (WHERE label = 'dup')
		INTO sift_agg FROM iso_dtm;

		PERFORM set_config('sift.enable_agg', 'off', true);
		PERFORM set_config('sift.enable_col_scan', 'off', true);
		SELECT count(*) || ':' || sum(value_num) || ':' || count(*) FILTER (WHERE label = 'dup')
		INTO heap_agg FROM iso_dtm;

		agg_ok := sift_agg = heap_agg;
		SELECT count(*) INTO check_errs FROM sift.check('iso_dtm_ix'::regclass, true);
	END $$;
}

teardown
{
	DROP FUNCTION iso_dtm_parity();
	DROP FUNCTION iso_dtm_par_read();
	DROP TABLE iso_dtm_tids;
	DROP TABLE iso_dtm;
}

session gate
step g_lock	{ SELECT pg_advisory_lock(7319); }
step g_unlock	{ SELECT pg_advisory_unlock(7319); }

session s1
step s1_move1	{ UPDATE iso_dtm SET value_num = 101 WHERE ref_id IN (10, 11); }
step s1_vac	{ VACUUM iso_dtm; }
step s1_reuse	{ UPDATE iso_dtm SET tenant_id = 10, category_id = 1, value_num = 101, label = 'dup' WHERE ref_id = 12;
		  SELECT (SELECT ctid FROM iso_dtm WHERE ref_id = 12) = (SELECT tid FROM iso_dtm_tids WHERE tag = 'orig_10') AS tid_reused; }
step s1_begin	{ BEGIN; }
step s1_move2_del { UPDATE iso_dtm SET value_num = 102 WHERE ref_id = 10;
		    DELETE FROM iso_dtm WHERE ref_id = 10; }
step s1_flush	{ SELECT ok FROM iso_dtm_par_read(); }
step s1_commit	{ COMMIT; }

session s2
step s2_fold1	{ SET LOCAL sift.test_col_del_fold_gate = 7319;
		  SELECT sift.maintain('iso_dtm_ix') IS NOT NULL AS maintained; }
step s2_fold2	{ SELECT sift.maintain('iso_dtm_ix') IS NOT NULL AS maintained; }
step s2_parity	{ SELECT * FROM iso_dtm_parity(); }

permutation s1_move1 s1_vac s1_reuse g_lock s1_begin s1_move2_del s1_flush s2_fold1 s1_commit g_unlock s2_fold2 s2_parity
