# A VACUUM that marks heap pages all-visible while a repeatable read transaction aggregates through a Format 2 index: rows are deleted and inserted after the reader took its snapshot,
# and the VACUUM runs before the reader aggregates again. The reader answers what its snapshot holds, a new statement answers the table, and once the reader is gone a second VACUUM
# (which removes the dead rows and sets the visibility map) changes no answer; the check finds nothing.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_vva (id int, v int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_vva SELECT i, i % 100 FROM generate_series(1, 20000) i;
	CREATE INDEX iso_vva_col ON iso_vva USING sift_col (id, v) WITH (track_changes = 'off');
}
setup		{ VACUUM (FREEZE, ANALYZE) iso_vva; }

teardown
{
	DROP TABLE iso_vva;
}

session reader
setup		{ SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; }
step rbegin	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) AS rows, sum(v) AS total FROM iso_vva; }
step rtotal	{ SELECT count(*) AS rows, sum(v) AS total FROM iso_vva; }
step rend	{ COMMIT; }

session writer
setup		{ SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; }
step wchange	{ DELETE FROM iso_vva WHERE id % 4 = 0; INSERT INTO iso_vva SELECT i, 7 FROM generate_series(20001, 21000) i; }
step wvacuum	{ VACUUM iso_vva; }
step wtotal	{ SELECT count(*) AS rows, sum(v) AS total FROM iso_vva; }
step wcheck	{ SELECT count(*) AS problems FROM sift.check('iso_vva_col'); }

permutation rbegin wchange wvacuum rtotal wtotal rend wvacuum rtotal wtotal wcheck
