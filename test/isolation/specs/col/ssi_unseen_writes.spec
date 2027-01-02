# SERIALIZABLE through a sift_col index: s2 reads the mark that s1 then writes, and changes the table and commits before s1 reads it. s1 does
# not see that change, which closes a cycle, so its read fails with 40001, be it an aggregate (r_agg) or a scan of the index (r_idx). The
# conflict was lost for a small insert, whose rows the index holds as references that were dropped before the heap saw them. The bulk insert,
# the update and the delete were always right.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_marker (id int);
	CREATE TABLE iso_heap (grp int NOT NULL, bal int NOT NULL, id int NOT NULL) WITH (autovacuum_enabled = false);
	INSERT INTO iso_heap SELECT g % 4, g, g FROM generate_series(1, 4000) g;
	CREATE INDEX iso_col ON iso_heap USING sift_col (grp, bal, id);
}
setup { VACUUM (FREEZE, ANALYZE) iso_heap; }
setup
{
	DO $$
	DECLARE plan json;
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true), set_config('sift.agg_force', 'on', true);
		EXPLAIN (COSTS OFF, FORMAT JSON) SELECT sum(bal) FROM iso_heap WHERE grp = 1 INTO plan;
		IF plan->0->'Plan'->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Aggregate' THEN
			RAISE EXCEPTION 'expected Sift Aggregate, got %', plan;
		END IF;
	END $$;
}

teardown { DROP TABLE iso_heap, iso_marker; }

session s1
setup		{ SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; }
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1 AS snapshot_taken; }
step w1		{ INSERT INTO iso_marker VALUES (1); }
step r_agg	{ SELECT sum(bal) FROM iso_heap WHERE grp = 1; }
step r_idx	{ SET LOCAL sift.enable_agg = off; SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; SELECT id FROM iso_heap WHERE grp = 1 AND bal = 4001; }
step c1		{ COMMIT; }

session s2
step b2		{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step r2		{ SELECT count(*) FROM iso_marker; }
step i		{ INSERT INTO iso_heap VALUES (1, 4001, 4001); }
step is		{ SAVEPOINT a; INSERT INTO iso_heap VALUES (1, 4001, 4001); RELEASE a; }
step ib		{ INSERT INTO iso_heap SELECT 1, g, g FROM generate_series(4001, 24000) g; }
step u		{ UPDATE iso_heap SET bal = -1 WHERE id = 1; }
step d		{ DELETE FROM iso_heap WHERE id = 1; }
step c2		{ COMMIT; }
step m2		{ VACUUM iso_heap; }

permutation b1 b2 r2 w1 i c2 r_agg c1
permutation b1 b2 r2 w1 i c2 m2 r_agg c1
permutation b1 b2 r2 w1 is c2 r_agg c1
permutation b1 b2 r2 w1 i c2 r_idx c1
permutation b1 b2 r2 w1 ib c2 r_agg c1
permutation b1 b2 r2 w1 u c2 r_agg c1
permutation b1 b2 r2 w1 d c2 r_agg c1
