# A backend that read the HOT update of a root and none of the updates after it keeps that entry when a VACUUM rewrites the tombstone log: the new
# log has the root frozen and leading past the members the VACUUM cleared, without their entries. Until the VACUUM ends (it is held right after the
# switch, sift.test_phase_gate), a statement of that backend reads the new log on top of what it holds. An index fetch of the key has to follow the
# newer entry of the root: the old one leads to a cleared member it has no entry of, the chain looked dead, the b-tree marked the entry of the root
# dead and the key was lost to every index scan after it (pool_secdef_searchpath_advisory of the load gate).
# requires: tam gates

setup
{
	SET sift.test_create_format1 = on;
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE TABLE iso_hf (id int PRIMARY KEY, v int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_hf VALUES (1, 0), (2, 0);
}

teardown
{
	DROP TABLE iso_hf;
}

session r
setup		{ SET sift.async_maintenance = off; SET enable_seqscan = off; SET enable_bitmapscan = off; }
step rget	{ SELECT id, v FROM iso_hf WHERE id = 1; }

session w
setup		{ SET sift.async_maintenance = off; }
step wup	{ UPDATE iso_hf SET v = v + 1 WHERE id = 1; }

session g
step glock	{ SELECT pg_advisory_lock(7000 + sift._test_phase('SIFT_TEST_PHASE_TOMB_SWAPPED')); }
step gunlock	{ SELECT pg_advisory_unlock(7000 + sift._test_phase('SIFT_TEST_PHASE_TOMB_SWAPPED')); }

session v
setup		{ SET sift.async_maintenance = off; SET sift.test_phase_gate = 7000; }
step vac	{ VACUUM iso_hf; }

permutation wup rget wup wup wup glock vac rget gunlock rget
