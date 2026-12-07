# An unconsumed EPQ/ON CONFLICT acknowledgement must not leak across sub-operations in the same command (e.g. a wCTE or self-join whose qual fails) to let an outer UPDATE bypass EPQ and overwrite a concurrent column delta. Both heap and sift_table must produce identical results.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_epq_heap (id int PRIMARY KEY, v int NOT NULL, a text, b text, c text, d text) WITH (autovacuum_enabled = false);
	CREATE TABLE iso_epq_sift (id int PRIMARY KEY, v int NOT NULL, a text, b text, c text, d text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_epq_heap VALUES (1, 1, 'a', 'b', 'c', 'd'), (2, 0, 'a', 'b', 'c', 'd');
	INSERT INTO iso_epq_sift VALUES (1, 1, 'a', 'b', 'c', 'd'), (2, 0, 'a', 'b', 'c', 'd');
}

setup
{
	SELECT busy FROM sift.table_maintain('iso_epq_sift');
}

teardown
{
	DROP TABLE iso_epq_heap, iso_epq_sift;
}

session s1
step s1_repro_a	{ BEGIN; UPDATE iso_epq_heap SET v = v + 10 WHERE id = 1; UPDATE iso_epq_sift SET v = v + 10 WHERE id = 1; }
step s1_repro_b	{ BEGIN; UPDATE iso_epq_heap SET v = v + 10 WHERE id = 2; UPDATE iso_epq_sift SET v = v + 10 WHERE id = 2; }
step s1_commit	{ COMMIT; }

session s2
step s2_reset_a	{ UPDATE iso_epq_heap SET v = 1 WHERE id = 1; UPDATE iso_epq_sift SET v = 1 WHERE id = 1; }
step s2_reset_b	{ UPDATE iso_epq_heap SET v = 0 WHERE id = 2; UPDATE iso_epq_sift SET v = 0 WHERE id = 2; }
step s2_heap_a	{
	WITH skip_oc AS (
		INSERT INTO iso_epq_heap VALUES (1, 1, 'a', 'b', 'c', 'd')
		ON CONFLICT (id) DO UPDATE SET v = iso_epq_heap.v + 1 WHERE iso_epq_heap.v < 0 RETURNING id
	)
	UPDATE iso_epq_heap SET v = iso_epq_heap.v + 1
	WHERE id = 1 AND (SELECT count(*) FROM skip_oc) = 0 RETURNING id, v;
}
step s2_sift_a	{
	WITH skip_oc AS (
		INSERT INTO iso_epq_sift VALUES (1, 1, 'a', 'b', 'c', 'd')
		ON CONFLICT (id) DO UPDATE SET v = iso_epq_sift.v + 1 WHERE iso_epq_sift.v < 0 RETURNING id
	)
	UPDATE iso_epq_sift SET v = iso_epq_sift.v + 1
	WHERE id = 1 AND (SELECT count(*) FROM skip_oc) = 0 RETURNING id, v;
}
step s2_heap_b	{
	WITH skip_upd AS (
		UPDATE iso_epq_heap SET v = v + 1 WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_heap SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_upd) = 0 RETURNING id, v;
}
step s2_sift_b	{
	WITH skip_upd AS (
		UPDATE iso_epq_sift SET v = v + 1 WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_sift SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_upd) = 0 RETURNING id, v;
}
step s2_heap_sj	{
	UPDATE iso_epq_heap a SET v = a.v + 100
	FROM (VALUES (1), (2)) AS b(k)
	WHERE a.id = 2 AND ((a.v = 0 AND b.k = 1) OR b.k = 2) RETURNING a.id, a.v;
}
step s2_sift_sj	{
	UPDATE iso_epq_sift a SET v = a.v + 100
	FROM (VALUES (1), (2)) AS b(k)
	WHERE a.id = 2 AND ((a.v = 0 AND b.k = 1) OR b.k = 2) RETURNING a.id, a.v;
}
step s2_heap_del {
	WITH skip_del AS (
		DELETE FROM iso_epq_heap WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_heap SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_del) = 0 RETURNING id, v;
}
step s2_sift_del {
	WITH skip_del AS (
		DELETE FROM iso_epq_sift WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_sift SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_del) = 0 RETURNING id, v;
}

# Repro A: ON CONFLICT DO UPDATE WHERE false wCTE + outer UPDATE (heap vs sift parity)
permutation s1_repro_a s2_heap_a s1_commit s2_reset_a s1_repro_a s2_sift_a s1_commit
# Repro B: UPDATE EPQ qual-fail wCTE + outer UPDATE (heap vs sift parity)
permutation s1_repro_b s2_heap_b s1_commit s2_reset_b s1_repro_b s2_sift_b s1_commit
# Self-join EPQ qual-fail on first arm + second arm update (heap vs sift parity)
permutation s2_reset_b s1_repro_b s2_heap_sj s1_commit s2_reset_b s1_repro_b s2_sift_sj s1_commit
# DELETE EPQ qual-fail wCTE + outer UPDATE (heap vs sift parity)
permutation s2_reset_b s1_repro_b s2_heap_del s1_commit s2_reset_b s1_repro_b s2_sift_del s1_commit
