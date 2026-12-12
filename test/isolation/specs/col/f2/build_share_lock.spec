# requires: col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE TABLE iso_bsl (a int, b int);
	INSERT INTO iso_bsl SELECT i, i % 64 FROM generate_series(1, 4096) i;
	CREATE TABLE iso_bsl_ref AS TABLE iso_bsl;
	ANALYZE iso_bsl;
	CREATE TABLE iso_bsl_parent (a int, b int) PARTITION BY RANGE (a);

	CREATE FUNCTION iso_bsl_parity(col name, lo int, hi int, idx name) RETURNS int LANGUAGE plpgsql AS $$
	DECLARE
		line text;
		using_index bool := false;
		ok bool;
		query text := format('SELECT * FROM %%s WHERE %I BETWEEN %s AND %s', col, lo, hi);
	BEGIN
		FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || format(query, 'iso_bsl') LOOP
			using_index := using_index OR strpos(line, 'Bitmap Index Scan on ' || idx) > 0;
		END LOOP;
		EXECUTE format('WITH got AS (%s), ref AS (%s) SELECT NOT EXISTS
			((TABLE got EXCEPT ALL TABLE ref) UNION ALL (TABLE ref EXCEPT ALL TABLE got))',
			format(query, 'iso_bsl'), format(query, 'iso_bsl_ref')) INTO ok;
		RETURN (using_index AND ok)::int;
	END $$;
}

teardown
{
	DROP FUNCTION iso_bsl_parity(name, int, int, name);
	DROP TABLE IF EXISTS iso_bsl_child, iso_bsl, iso_bsl_dim, iso_bsl_ref, iso_bsl_parent;
}

session builder_a
setup
{
	SET maintenance_work_mem = '1MB';
	SET max_parallel_maintenance_workers = 0;
	SET sift.test_limits = 'f2_granule_rows=64';
	SET sift.test_phase_gate = 9100;
}
step a_build	{ CREATE INDEX iso_bsl_a ON iso_bsl USING sift_col (a) WITH (track_changes = 'off'); }
step a_track	{ CREATE INDEX iso_bsl_a ON iso_bsl USING sift_col (a); }
step a_after_attach	{ BEGIN; RESET sift.test_phase_gate; CREATE INDEX iso_bsl_a ON iso_bsl USING sift_col (a) WITH (track_changes = 'off'); }
step a_commit	{ COMMIT; }

session builder_b
setup
{
	SET maintenance_work_mem = '1MB';
	SET max_parallel_maintenance_workers = 0;
	SET sift.test_limits = 'f2_granule_rows=64';
	SET sift.test_phase_gate = 9200;
}
step b_build	{ CREATE INDEX iso_bsl_b ON iso_bsl USING sift_col (b) WITH (track_changes = 'off', connect = 'off', scope = 'off'); }

session writer
step update_heap	{ UPDATE iso_bsl SET a = 4097, b = 7 WHERE a = 8; UPDATE iso_bsl_ref SET a = 4097, b = 7 WHERE a = 8; }
step attach	{ BEGIN; ALTER TABLE iso_bsl_parent ATTACH PARTITION iso_bsl FOR VALUES FROM (1) TO (4097); }
step attach_commit	{ COMMIT; }

session replacement
step legacy_indexes	{ SET maintenance_work_mem = '1MB';
	SET max_parallel_maintenance_workers = 0;
	SET sift.test_create_format1 = on;
	CREATE TABLE iso_bsl_dim (b int PRIMARY KEY);
	INSERT INTO iso_bsl_dim SELECT i FROM generate_series(0, 255) i;
	ALTER TABLE iso_bsl ADD PRIMARY KEY (a), ADD FOREIGN KEY (b) REFERENCES iso_bsl_dim;
	CREATE TABLE iso_bsl_child (a int PRIMARY KEY, parent_a int REFERENCES iso_bsl);
	INSERT INTO iso_bsl_child SELECT i, i FROM generate_series(1, 256) i;
	CREATE INDEX iso_bsl_dim_col ON iso_bsl_dim USING sift_col (b);
	CREATE INDEX iso_bsl_origin ON iso_bsl USING sift_col (a, b) WITH (connect = 'off');
	CREATE INDEX iso_bsl_child_col ON iso_bsl_child USING sift_col (a, parent_a) WITH (connect = 'parent_a -> iso_bsl(a)');
	SET sift.test_create_format1 = off; }
step replacement_build	{ BEGIN;
	DO $$ BEGIN
		EXECUTE format('CREATE INDEX index_%s ON iso_bsl USING sift_col (a, b) WITH (track_changes = %L)',
			'iso_bsl_origin'::regclass::oid, 'off');
	END $$; }
step replacement_connects	{ SELECT count(*) AS connections FROM sift.col_connections
	WHERE child::text LIKE 'index_%' AND parent = 'iso_bsl_dim_col'::regclass; }
step replacement_end	{ ROLLBACK; }

session observer
step hold_a	{ DO $$ BEGIN PERFORM pg_advisory_lock(9100 + sift._test_phase('SIFT_F2_GATE_BUILD_SCAN')); END $$; }
step hold_b	{ DO $$ BEGIN PERFORM pg_advisory_lock(9200 + sift._test_phase('SIFT_F2_GATE_BUILD_SCAN')); END $$; }
step release_a	{ DO $$ BEGIN PERFORM pg_advisory_unlock(9100 + sift._test_phase('SIFT_F2_GATE_BUILD_SCAN')); END $$; }
step release_b	{ DO $$ BEGIN PERFORM pg_advisory_unlock(9200 + sift._test_phase('SIFT_F2_GATE_BUILD_SCAN')); END $$; }
step locks	{ SELECT count(*) FILTER (WHERE mode = 'ShareLock' AND granted) AS share,
	       count(*) FILTER (WHERE mode = 'ShareRowExclusiveLock' AND granted) AS share_row_exclusive
	FROM pg_locks WHERE locktype = 'relation' AND relation = 'iso_bsl'::regclass;
}
step writer_waits	{ SELECT count(*) FILTER (WHERE NOT granted) AS waiting, count(*) FILTER (WHERE granted) AS granted
	FROM pg_locks WHERE locktype = 'relation' AND relation = 'iso_bsl'::regclass AND mode = 'RowExclusiveLock';
}
step parity	{ SET enable_seqscan = off;
	SET enable_indexscan = off;
	SET enable_indexonlyscan = off;
	SET sift.enable_agg = off;
	SELECT iso_bsl_parity('a', 1, 4097, 'iso_bsl_a') AS a_matches, iso_bsl_parity('b', 0, 63, 'iso_bsl_b') AS b_matches;
}

permutation hold_a hold_b a_build b_build locks update_heap writer_waits release_a writer_waits release_b parity
permutation hold_a a_track locks update_heap writer_waits release_a
permutation attach a_after_attach attach_commit locks a_commit
permutation legacy_indexes replacement_build locks replacement_connects replacement_end
