# sift.check(heapallindexed) under a transaction snapshot taken before an index whose build met a broken HOT chain (pg_index.indcheckxmin): that snapshot may see versions the build
# left out by right, and the planner does not give it the index either. The heap is checked against the latest snapshot then, which sees only versions the index holds: no damage is
# reported for a sound index, as amcheck does not report one.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE TABLE iso_cx (id int, v int) WITH (autovacuum_enabled = off, fillfactor = 50);
	INSERT INTO iso_cx SELECT i, i FROM generate_series(1, 200) i;
}

teardown
{
	DROP TABLE iso_cx;
}

session reader
step rsnap	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) AS rows FROM iso_cx; }
step rcheck	{ SELECT count(*) AS problems FROM sift.check('iso_cx_col', true); }
step rend	{ COMMIT; }

session writer
step hot	{ UPDATE iso_cx SET v = v + 1000 WHERE id <= 20; }
step build	{ CREATE INDEX iso_cx_col ON iso_cx USING sift_col (id, v); }
step flag	{ SELECT indcheckxmin FROM pg_index WHERE indexrelid = 'iso_cx_col'::regclass; }

permutation rsnap hot build flag rcheck rend
