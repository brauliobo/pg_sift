# An index built while a deleted row is still seen by an older snapshot keeps the row, with the delete of its HOT chain: the heap hands the build the root of the chain, which a VACUUM may have
# made a redirect, and whose own deleter is the HOT update and not the delete. The build follows the chain to its last version for the deleter and keeps the inserter of its first.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE TABLE iso_hot (id int, v int, pad text) WITH (autovacuum_enabled = off, fillfactor = 10);
	INSERT INTO iso_hot VALUES (1, 10, 'a'), (2, 20, 'a');
	UPDATE iso_hot SET pad = 'b' WHERE id = 1;
}

teardown
{
	DROP TABLE iso_hot;
}

session reader
step rsnap	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) AS rows FROM iso_hot; }
step rread	{ SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; SELECT count(*) AS rows, sum(v) AS total FROM iso_hot; }
step rend	{ COMMIT; }

session writer
step prune	{ VACUUM iso_hot; }
step del	{ DELETE FROM iso_hot WHERE id = 1; }

session builder
step build	{ CREATE INDEX iso_hot_col ON iso_hot USING sift_col (id, v); }

# the root of the chain is a redirect: the build follows it
permutation prune rsnap del build rread rend
# the root is the version the HOT update ended: the deleter of the row is the DELETE
permutation rsnap del build rread rend
