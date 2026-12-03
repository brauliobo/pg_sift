# VACUUM FULL and CLUSTER of a sift_table under an older snapshot meet a row that one transaction inserted, patched in a subtransaction (a column delta) and deleted: no snapshot sees
# any version of it, so the rewrite keeps none and does not look for the version before the delta. CLUSTER in the transaction that inserted the rows and patched one twice keeps them.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_rd (id int PRIMARY KEY, v int, w int) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_rd SELECT g, g, 0 FROM generate_series(1, 100) g;
	CREATE TABLE iso_rd_other (x int);
}

teardown
{
	DROP TABLE iso_rd, iso_rd_other;
}

session s1
step s1_rr { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM iso_rd_other; }
step s1_read { SELECT count(*), sum(w) FROM iso_rd; }
step s1_end { COMMIT; }

session s2
step s2_begin { BEGIN; }
step s2_bulk { INSERT INTO iso_rd SELECT g, g, 0 FROM generate_series(1001, 120000) g; }
step s2_sub { SAVEPOINT a; UPDATE iso_rd SET w = w + 1 WHERE id = 1005; RELEASE a; }
step s2_twice { UPDATE iso_rd SET w = 1 WHERE id = 1006; UPDATE iso_rd SET w = 2 WHERE id = 1006; }
step s2_del { DELETE FROM iso_rd WHERE id = 1005; }
step s2_commit { COMMIT; }
step s2_full { VACUUM FULL iso_rd; }
step s2_cluster { CLUSTER iso_rd USING iso_rd_pkey; }
step s2_read { SELECT count(*), sum(w) FROM iso_rd; }

permutation s1_rr s2_begin s2_bulk s2_sub s2_del s2_commit s2_full s1_read s1_end s2_read
permutation s1_rr s2_begin s2_bulk s2_sub s2_del s2_commit s2_cluster s1_read s1_end s2_read
permutation s1_rr s2_begin s2_bulk s2_twice s2_cluster s2_read s2_commit s1_read s1_end s2_read
