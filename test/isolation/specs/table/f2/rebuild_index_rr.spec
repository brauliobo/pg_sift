# CLUSTER and REINDEX of a sift_table build its indexes again with the usability horizon they had (a clustered index is not marked again, a REINDEX keeps indcheckxmin): a
# REPEATABLE READ or SERIALIZABLE snapshot taken before an update, a delete and a reinsert of a key reads the index after them, so the build holds every version a snapshot may still
# read. The unique index takes the deleted version of a key next to its live reinsert.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_ri (k text PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_ri SELECT 'c' || g, g % 10, g FROM generate_series(1, 40) g;
	CLUSTER iso_ri USING iso_ri_pkey;
	CREATE TABLE iso_ri_other (x int);
}

teardown
{
	DROP TABLE iso_ri, iso_ri_other;
}

session s1
setup { SET enable_seqscan = off; SET enable_bitmapscan = off; SET sift.enable_scan = off; }
step s1_rr { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM iso_ri_other; }
step s1_ser { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM iso_ri_other; }
step s1_plan { EXPLAIN (COSTS OFF) SELECT k, amount FROM iso_ri WHERE k IN ('c10', 'c20', 'c35'); }
step s1_read { SELECT k, tenant, amount FROM iso_ri WHERE k IN ('c10', 'c20', 'c35') ORDER BY k; }
step s1_range { SELECT count(*), sum(amount), max(amount) FILTER (WHERE tenant = 0) FROM iso_ri WHERE k >= 'c'; }
step s1_end { COMMIT; }

session s2
step s2_update { UPDATE iso_ri SET amount = amount + 1000, tenant = (tenant + 1) % 10 WHERE k >= 'c2'; }
step s2_delete { DELETE FROM iso_ri WHERE k = 'c35'; }
step s2_reinsert { DELETE FROM iso_ri WHERE k = 'c10'; INSERT INTO iso_ri VALUES ('c10', 7, 7); }
step s2_cluster { CLUSTER iso_ri USING iso_ri_pkey; }
step s2_reindex { REINDEX TABLE iso_ri; }
step s2_read { SELECT k, tenant, amount FROM iso_ri WHERE k IN ('c10', 'c20', 'c35') ORDER BY k; }

permutation s1_ser s2_update s2_cluster s1_plan s1_read s1_range s1_end s2_read
permutation s1_rr s2_update s2_delete s2_reindex s1_read s1_range s1_end s2_read
permutation s1_rr s2_reinsert s2_delete s2_reindex s1_read s2_read s1_end
permutation s1_ser s2_reinsert s2_cluster s1_read s1_range s1_end s2_read
