# sift.col_maintain takes the table in the mode of a VACUUM before it opens the index: a session that holds the table in that mode and then rebuilds the index (ShareLock of the table and
# AccessExclusiveLock of the index) waits for nothing of the maintenance, which waits for the table, and neither is chosen by the deadlock detector.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_ml (id int, v int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_ml SELECT i, i % 10 FROM generate_series(1, 2000) i;
	CREATE INDEX iso_ml_col ON iso_ml USING sift_col (id, v);
}

teardown
{
	DROP TABLE iso_ml;
}

session holder
setup		{ SET sift.test_create_format1 = off; }
step hlock	{ BEGIN; LOCK TABLE iso_ml IN SHARE UPDATE EXCLUSIVE MODE; }
step hreindex	{ REINDEX INDEX iso_ml_col; }
step hend	{ COMMIT; }

session maint
step maintain	{ SELECT sift.col_maintain('iso_ml_col') IS NOT NULL AS maintained; }

permutation hlock maintain hreindex hend
