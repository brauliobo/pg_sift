# Two builds whose scopes name the same relations of pairs in other orders make the journals those relations lack, each locking its relation ShareRowExclusive to the end of the build. They
# lock them in the order of the relations, not of the declarations: the second waits for the first, and neither is left to a deadlock the server breaks. Each build waits after it locked a
# relation (sift.test_phase_gate + SIFT_TEST_PHASE_COL_JOURNAL_LOCK) until the third session lets both go on.
# requires: col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE iso_lo_p (a int NOT NULL, g int NOT NULL, PRIMARY KEY (a, g)) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_lo_q (b int NOT NULL, g int NOT NULL, PRIMARY KEY (b, g)) WITH (autovacuum_enabled = off);
	INSERT INTO iso_lo_p SELECT i, i % 3 FROM generate_series(1, 20) i;
	INSERT INTO iso_lo_q SELECT i, i % 4 FROM generate_series(1, 20) i;
	CREATE TABLE iso_lo_f1 (id int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_lo_f2 (id int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_lo_f1 SELECT i, 1 + i % 20, 1 + i % 20 FROM generate_series(1, 100) i;
	INSERT INTO iso_lo_f2 SELECT i, 1 + i % 20, 1 + i % 20 FROM generate_series(1, 100) i;
}

teardown
{
	DROP TABLE iso_lo_f1, iso_lo_f2, iso_lo_p, iso_lo_q CASCADE;
}

session s1
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; SET sift.test_phase_gate = 82000; }
step s1pq	{ CREATE INDEX iso_lo_f1_col ON iso_lo_f1 USING sift_col (id, a, b) WITH (scope = 'ga: a -> iso_lo_p(a, g); gb: b -> iso_lo_q(b, g)'); }

session s2
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; SET sift.test_phase_gate = 82000; }
step s2qp	{ CREATE INDEX iso_lo_f2_col ON iso_lo_f2 USING sift_col (id, a, b) WITH (scope = 'gb: b -> iso_lo_q(b, g); ga: a -> iso_lo_p(a, g)'); }

session s3
step s3hold	{ SELECT pg_advisory_lock(82000 + sift._test_phase('SIFT_TEST_PHASE_COL_JOURNAL_LOCK')); }
step s3go	{ SELECT pg_advisory_unlock(82000 + sift._test_phase('SIFT_TEST_PHASE_COL_JOURNAL_LOCK')); }
step s3n	{ SELECT count(*) AS journals FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid IN ('iso_lo_p'::regclass, 'iso_lo_q'::regclass) AND c.relname LIKE '%sift_journal%'; }

permutation s3hold s1pq s2qp s3go s3n
