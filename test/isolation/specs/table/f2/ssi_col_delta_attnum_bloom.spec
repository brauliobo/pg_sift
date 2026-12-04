# A SERIALIZABLE aggregate over a sift_table decodes only the columns it needs, but a patch another transaction made to any column of a row it reads is a conflict out of the reader all the same.
# The chain of column deltas of the part is long enough to have a directory, which lets a reader skip the pages that patch none of its columns. The writer patches b of a row, reads a mark and
# commits after the reader took its snapshot; a third transaction then patches c of every row, so that the page of the writer is not the last one of the chain (the last is always read). The
# reader sums a (or counts the rows a filter keeps) and writes the mark the writer read: the reader comes before the writer and the writer before the reader, a cycle of read/write
# dependencies (40001). The last permutation reads the columns in a READ COMMITTED transaction of the session first, which leaves a map of the part behind (the column delta map cache).
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_cdab (id int PRIMARY KEY, a int, b int, c int) USING sift_table WITH (autovacuum_enabled = false);
	CREATE TABLE iso_cdab_mark (n int);
	INSERT INTO iso_cdab_mark VALUES (0);
	INSERT INTO iso_cdab SELECT g, 1, 0, 0 FROM generate_series(1, 20000) g;
}

setup
{
	SELECT busy FROM sift.table_maintain('iso_cdab');
	UPDATE iso_cdab SET c = c + 1 WHERE id <= 20000;
}

teardown
{
	DROP TABLE iso_cdab, iso_cdab_mark;
}

session s1
setup		{ SET default_transaction_isolation = 'serializable'; SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; }
step s1b	{ BEGIN; SELECT 1 AS began; }
step s1warm	{ BEGIN ISOLATION LEVEL READ COMMITTED; SELECT sum(a) AS warm FROM iso_cdab; COMMIT; }
step s1sum	{ SELECT sum(a) FROM iso_cdab; }
step s1cnt	{ SELECT count(*) FROM iso_cdab WHERE a = 1; }
step s1w	{ UPDATE iso_cdab_mark SET n = 1; }
step s1c	{ COMMIT; }

session s2
setup		{ SET default_transaction_isolation = 'serializable'; }
step s2b	{ BEGIN; SELECT n FROM iso_cdab_mark; }
step s2upd	{ UPDATE iso_cdab SET b = 2 WHERE id = 2000; }
step s2c	{ COMMIT; }

session s3
step s3bulk	{ UPDATE iso_cdab SET c = c + 1 WHERE id <= 20000; }

permutation s1b s2b s2upd s2c s3bulk s1sum s1w s1c
permutation s1b s2b s2upd s2c s3bulk s1cnt s1w s1c
permutation s1warm s1b s2b s2upd s2c s3bulk s1sum s1w s1c
