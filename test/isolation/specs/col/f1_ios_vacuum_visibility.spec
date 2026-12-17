# Format 1 sift_col index-only scan beside a concurrent VACUUM (and sift.maintain):
# after session s1 deletes a row and commits, session s2 opens an index-only scan
# cursor and reads one row (buffering the unit's TIDs); session s3 then runs VACUUM
# (reclaiming the dead row and marking its heap page all-visible in the visibility map).
# Session s2's remaining fetches must not return the deleted row.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = on;
	CREATE TABLE iso_ios_vac (shift int, doc int) WITH (autovacuum_enabled = false);
	INSERT INTO iso_ios_vac SELECT s, d FROM generate_series(0, 1023) s, generate_series(1, 2) d;
	CREATE INDEX iso_ios_vac_idx ON iso_ios_vac USING sift_col (shift, doc);
}

setup
{
	VACUUM (FREEZE, ANALYZE) iso_ios_vac;
}

teardown
{
	DROP TABLE iso_ios_vac;
}

session s1
step s1del	{ DELETE FROM iso_ios_vac WHERE shift = 0 AND doc = 2; }
step s1ins	{ INSERT INTO iso_ios_vac VALUES (0, 2); }

session s2
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off; SET max_parallel_workers_per_gather = 0; }
step s2b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2open	{ DECLARE c CURSOR FOR SELECT shift, doc FROM iso_ios_vac WHERE shift = 0; }
step s2f1	{ FETCH 1 FROM c; }
step s2fall	{ FETCH ALL FROM c; }
step s2close	{ CLOSE c; COMMIT; }
step s2ord_open	{ DECLARE co CURSOR FOR SELECT shift, doc FROM iso_ios_vac WHERE shift = 0 ORDER BY shift; }
step s2ord_f1	{ FETCH 1 FROM co; }
step s2ord_fall	{ FETCH ALL FROM co; }
step s2ord_close	{ CLOSE co; COMMIT; }

session s3
step s3vac	{ VACUUM iso_ios_vac; }
step s3maint	{ SELECT count(*) >= 0 AS ok FROM sift.maintain('iso_ios_vac_idx'); }

# Unordered index-only scan: VACUUM marks page all-visible between FETCH 1 and FETCH ALL
permutation s1del s2b s2open s2f1 s3vac s2fall s2close s1ins s3vac

# Unordered index-only scan: sift.maintain + VACUUM between FETCH 1 and FETCH ALL
permutation s1del s2b s2open s2f1 s3maint s3vac s2fall s2close s1ins s3vac

# Ordered index-only scan: VACUUM marks page all-visible between FETCH 1 and FETCH ALL
permutation s1del s2b s2ord_open s2ord_f1 s3vac s2ord_fall s2ord_close s1ins s3vac
