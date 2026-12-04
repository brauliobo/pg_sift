# REINDEX INDEX CONCURRENTLY of a Format 2 index while rows change: the rebuild waits out the transaction that inserted and deleted rows before it started, the rows that
# transaction commits and the update after the rebuild reach the new index, and the answers through it are the table's; the check and the verification against every heap row find nothing.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_rcx (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
	INSERT INTO iso_rcx SELECT g, g % 11, md5(g::text) FROM generate_series(1, 20000) g;
	CREATE INDEX iso_rcx_idx ON iso_rcx USING sift_col (id, v, pad);
	ANALYZE iso_rcx;
	CREATE FUNCTION iso_rcx_rows(OUT through text, OUT heap text) LANGUAGE plpgsql AS $$
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		SELECT count(*) || '/' || sum(v) INTO through FROM iso_rcx;
		PERFORM set_config('sift.enable_agg', 'off', true);
		PERFORM set_config('sift.enable_scan', 'off', true);
		SELECT count(*) || '/' || sum(v) INTO heap FROM iso_rcx;
	END $$;
}

teardown
{
	DROP TABLE iso_rcx;
	DROP FUNCTION iso_rcx_rows();
}

session s1
step s1change	{ BEGIN; INSERT INTO iso_rcx SELECT g, g % 11, 'new' FROM generate_series(20001, 20500) g; DELETE FROM iso_rcx WHERE id % 50 = 0; }
step s1commit	{ COMMIT; }
step s1update	{ UPDATE iso_rcx SET v = v + 1 WHERE id % 7 = 0; }

session s2
step s2reindex	{ REINDEX INDEX CONCURRENTLY iso_rcx_idx; }

session s3
step s3valid	{ SELECT indisvalid, indisready FROM pg_index WHERE indexrelid = 'iso_rcx_idx'::regclass; }
step s3rows	{ SELECT * FROM iso_rcx_rows(); }
step s3check	{ SELECT count(*) AS problems FROM sift.check('iso_rcx_idx'); }
step s3verify	{ SELECT sift.col_verify('iso_rcx_idx', true); }

permutation s1change s2reindex s1commit s3valid s3rows s1update s3rows s3check s3verify
