# The column deltas of a sift_table folded by a VACUUM while a repeatable read transaction reads the table: a non-key UPDATE of sealed parts writes column deltas after the reader took
# its snapshot, and the VACUUM that folds them into new parts runs before the reader reads again. The reader still sees the values of its snapshot, a new statement sees the update, and
# once the reader is gone a second VACUUM changes no answer; the check of the table finds nothing.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_cdc (id int PRIMARY KEY, a int, b int, k text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_cdc SELECT i, i % 10, 0, 'row ' || i FROM generate_series(1, 10000) i;
}

setup
{
	SELECT busy FROM sift.table_maintain('iso_cdc');
}

teardown
{
	DROP TABLE iso_cdc;
}

session reader
step rbegin	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) AS n, sum(a) AS sa, sum(b) AS sb FROM iso_cdc; }
step rtotal	{ SELECT count(*) AS n, sum(a) AS sa, sum(b) AS sb FROM iso_cdc; }
step rrow	{ SELECT id, a, b FROM iso_cdc WHERE id IN (3, 4) ORDER BY id; }
step rend	{ COMMIT; }

session writer
step wupdate	{ UPDATE iso_cdc SET b = b + 1 WHERE id % 3 = 0; }
step wvacuum	{ VACUUM iso_cdc; }
step wtotal	{ SELECT count(*) AS n, sum(a) AS sa, sum(b) AS sb FROM iso_cdc; }
step wcheck	{ SELECT count(*) AS problems FROM sift.check('iso_cdc'::regclass, true); }

permutation rbegin wupdate wvacuum rtotal rrow wtotal rend wvacuum rtotal wtotal wcheck
