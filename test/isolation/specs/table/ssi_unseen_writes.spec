# SERIALIZABLE on a sift_table: s2 reads the mark that s1 then writes, and changes the table and commits before s1 reads it. s1 does not see
# that change, which closes a cycle, so its aggregate scan fails with 40001. The conflict was lost for an insert or update: the scan read an
# error of the row visibility check as "not visible". The delete was always right.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_marker (id int);
	CREATE TABLE iso_tbl (grp int NOT NULL, bal int NOT NULL, id int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_tbl SELECT g % 4, g, g FROM generate_series(1, 4000) g;
}
setup { SELECT busy FROM sift.table_maintain('iso_tbl'); }
setup
{
	DO $$
	DECLARE plan json;
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true), set_config('sift.agg_force', 'on', true);
		EXPLAIN (COSTS OFF, FORMAT JSON) SELECT sum(bal) FROM iso_tbl WHERE grp = 1 INTO plan;
		IF plan->0->'Plan'->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Aggregate' THEN
			RAISE EXCEPTION 'expected Sift Aggregate, got %', plan;
		END IF;
	END $$;
}

teardown { DROP TABLE iso_tbl, iso_marker; }

session s1
setup		{ SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; }
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1 AS snapshot_taken; }
step w1		{ INSERT INTO iso_marker VALUES (1); }
step r1		{ SELECT sum(bal) FROM iso_tbl WHERE grp = 1; }
step c1		{ COMMIT; }

session s2
step b2		{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step r2		{ SELECT count(*) FROM iso_marker; }
step i		{ INSERT INTO iso_tbl VALUES (1, 4001, 4001); }
step is		{ SAVEPOINT a; INSERT INTO iso_tbl VALUES (1, 4001, 4001); RELEASE a; }
step u		{ UPDATE iso_tbl SET bal = -1 WHERE id = 1; }
step us		{ SAVEPOINT a; UPDATE iso_tbl SET bal = -1 WHERE id = 1; RELEASE a; }
step d		{ DELETE FROM iso_tbl WHERE id = 1; }
step ds		{ SAVEPOINT a; DELETE FROM iso_tbl WHERE id = 1; RELEASE a; }
step c2		{ COMMIT; }
step m2		{ SELECT busy FROM sift.table_maintain('iso_tbl'); }

permutation b1 b2 r2 w1 i c2 r1 c1
permutation b1 b2 r2 w1 i c2 m2 r1 c1
permutation b1 b2 r2 w1 is c2 r1 c1
permutation b1 b2 r2 w1 u c2 r1 c1
permutation b1 b2 r2 w1 u c2 m2 r1 c1
permutation b1 b2 r2 w1 us c2 r1 c1
permutation b1 b2 r2 w1 d c2 r1 c1
permutation b1 b2 r2 w1 d c2 m2 r1 c1
permutation b1 b2 r2 w1 ds c2 r1 c1
