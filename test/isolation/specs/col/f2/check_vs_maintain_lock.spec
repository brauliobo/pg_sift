# sift.check() while sift.maintain() holds SIFT_F2_MAINT_LOCK_BLKNO with compacted outputs written and not yet published.
# The maintenance session pauses at sift.test_phase_gate + SIFT_F2_GATE_COMPACT; sift.check() leaves the block-ownership pass out with a notice and never reports corruption.
# requires: col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	CREATE TABLE iso_cm (id int PRIMARY KEY, k1 int NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = off);
	INSERT INTO iso_cm SELECT g, g % 10, md5(g::text) || md5((g * 7)::text) FROM generate_series(1, 10000) g;
	CREATE INDEX iso_cm_idx ON iso_cm USING sift_col (id, k1, pad);
	DELETE FROM iso_cm WHERE id % 3 = 0;
	INSERT INTO iso_cm SELECT g + 10000, g % 10, md5((g + 10000)::text) || md5((g * 13)::text) FROM generate_series(1, 8000) g;
}

teardown
{
	DROP TABLE iso_cm;
}

session gate
setup		{ SET client_min_messages = notice; SET max_parallel_maintenance_workers = 0; }
step glock	{ SELECT pg_advisory_lock(8700 + sift._test_phase('SIFT_F2_GATE_COMPACT')); }
step gcheck	{ SELECT count(*) AS problems FROM sift.check('iso_cm_idx'); }
step gunlock	{ SELECT pg_advisory_unlock(8700 + sift._test_phase('SIFT_F2_GATE_COMPACT')); }
step gafter	{ SELECT count(*) AS problems FROM sift.check('iso_cm_idx'); }

session maint
setup		{ SET sift.test_create_format1 = off; SET sift.async_maintenance = off; SET sift.test_phase_gate = 8700; }
step mmaint	{ SELECT status FROM sift.maintain('iso_cm_idx'); }

permutation glock mmaint gcheck gunlock gafter
