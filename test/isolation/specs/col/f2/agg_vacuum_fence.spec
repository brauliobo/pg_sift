# A VACUUM that runs while an aggregate scan holds the manifest it read: VACUUM removes the dead rows from the index (a new manifest) and only then marks their heap pages all-visible, so
# the scan that finds a page all-visible trusts the map only while the part it reads is still the one of the manifest; else it asks the heap about the rows (core/f2/vis.h). The scan waits
# before it offers its first part for an advisory lock the test holds (sift.test_agg_wait), so VACUUM runs at that point. A deleted row it counted is a row the table does not have, and the
# totals it kept for the part would answer the next statement too.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_avf (id int, v int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_avf SELECT i, i FROM generate_series(1, 20000) i;
	CREATE INDEX iso_avf_col ON iso_avf USING sift_col (id, v) WITH (track_changes = 'off');
	CREATE TABLE iso_avf2 (id int, v int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_avf2 SELECT i, i FROM generate_series(1, 20000) i;
	CREATE INDEX iso_avf2_col ON iso_avf2 USING sift_col (id, v) WITH (track_changes = 'off');
	INSERT INTO iso_avf2 SELECT i, i FROM generate_series(20001, 40000) i;
	DO $$ BEGIN PERFORM sift.promote('iso_avf2_col'); END $$;
}
setup		{ VACUUM (FREEZE) iso_avf; }
setup		{ VACUUM (FREEZE) iso_avf2; }
setup		{ DELETE FROM iso_avf WHERE id % 2 = 0; }
setup		{ DELETE FROM iso_avf2 WHERE id > 20000 AND id % 2 = 0; }

teardown
{
	DROP TABLE iso_avf;
	DROP TABLE iso_avf2;
}

session holder
step hold	{ SELECT pg_advisory_lock(20983, 1); }
step release	{ SELECT pg_advisory_unlock(20983, 1); }

session scanner
setup		{ SET max_parallel_workers_per_gather = 0; SET sift.test_agg_wait = on; }
step count	{ SELECT count(*) AS rows FROM iso_avf; }
step total	{ SELECT count(*) AS rows, sum(v) AS total FROM iso_avf; }
step again	{ SET sift.test_agg_wait = off; SELECT count(*) AS rows, sum(v) AS total FROM iso_avf; }
step total2	{ SELECT count(*) AS rows, sum(v) AS total FROM iso_avf2; }

session vacuum
step vac	{ VACUUM iso_avf; }
step vac2	{ VACUUM iso_avf2; }

permutation hold count vac release
permutation hold total vac release again
# two parts, and the VACUUM rewrites the second only: the first is still current, which says nothing of the second
permutation hold total2 vac2 release
