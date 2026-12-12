# Two builds whose scopes of text keys name the same relations of pairs in other orders: each scope key store is ensured under a lock of its table held to the end of the build
# (sift_keystore_ensure). The builds take them in the order of the OIDs of the tables, not of the declarations: the second waits for the first, and neither is left to a deadlock the server
# breaks. The stores exist; each build waits after it locked a store (sift.test_phase_gate + SIFT_TEST_PHASE_COL_KEYSTORE_LOCK) until the third session lets both go on. The stores of text members (iso_ko_m*) are
# ensured in the same order, before the summaries of the scopes intern the members in them.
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
	CREATE TABLE iso_ko_p (a int NOT NULL, g text NOT NULL, PRIMARY KEY (a, g)) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_ko_q (b int NOT NULL, g text NOT NULL, PRIMARY KEY (b, g)) WITH (autovacuum_enabled = off);
	INSERT INTO iso_ko_p SELECT i, 'g' || i % 3 FROM generate_series(1, 20) i;
	INSERT INTO iso_ko_q SELECT i, 'g' || i % 4 FROM generate_series(1, 20) i;
	CREATE TABLE iso_ko_f0 (id int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = off);
	CREATE INDEX iso_ko_f0_col ON iso_ko_f0 USING sift_col (id, a, b) WITH (scope = 'ga: a -> iso_ko_p(a, g); gb: b -> iso_ko_q(b, g)');
	CREATE TABLE iso_ko_f1 (id int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_ko_f2 (id int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_ko_f1 SELECT i, 1 + i % 20, 1 + i % 20 FROM generate_series(1, 100) i;
	INSERT INTO iso_ko_f2 SELECT * FROM iso_ko_f1;
	CREATE TABLE iso_ko_mp (a text NOT NULL, g int NOT NULL, PRIMARY KEY (a, g)) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_ko_mq (b text NOT NULL, g int NOT NULL, PRIMARY KEY (b, g)) WITH (autovacuum_enabled = off);
	INSERT INTO iso_ko_mp SELECT 'a' || i, i % 3 FROM generate_series(1, 20) i;
	INSERT INTO iso_ko_mq SELECT 'b' || i, i % 4 FROM generate_series(1, 20) i;
	CREATE TABLE iso_ko_m0 (id int PRIMARY KEY, a text, b text) WITH (autovacuum_enabled = off);
	CREATE INDEX iso_ko_m0_col ON iso_ko_m0 USING sift_col (id, a, b) WITH (scope = 'ma: a -> iso_ko_mp(a, g); mb: b -> iso_ko_mq(b, g)');
	CREATE TABLE iso_ko_m1 (id int PRIMARY KEY, a text, b text) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_ko_m2 (id int PRIMARY KEY, a text, b text) WITH (autovacuum_enabled = off);
	INSERT INTO iso_ko_m1 SELECT i, 'a' || 1 + i % 20, 'b' || 1 + i % 20 FROM generate_series(1, 100) i;
	INSERT INTO iso_ko_m2 SELECT * FROM iso_ko_m1;
}

teardown
{
	DROP TABLE iso_ko_f0, iso_ko_f1, iso_ko_f2, iso_ko_p, iso_ko_q, iso_ko_m0, iso_ko_m1, iso_ko_m2, iso_ko_mp, iso_ko_mq CASCADE;
}

session s1
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; SET sift.test_phase_gate = 82000; }
step s1pq	{ CREATE INDEX iso_ko_f1_col ON iso_ko_f1 USING sift_col (id, a, b) WITH (scope = 'ga: a -> iso_ko_p(a, g); gb: b -> iso_ko_q(b, g)'); }
step s1mpq	{ CREATE INDEX iso_ko_m1_col ON iso_ko_m1 USING sift_col (id, a, b) WITH (scope = 'ma: a -> iso_ko_mp(a, g); mb: b -> iso_ko_mq(b, g)'); }

session s2
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; SET sift.test_phase_gate = 82000; }
step s2qp	{ CREATE INDEX iso_ko_f2_col ON iso_ko_f2 USING sift_col (id, a, b) WITH (scope = 'gb: b -> iso_ko_q(b, g); ga: a -> iso_ko_p(a, g)'); }
step s2mqp	{ CREATE INDEX iso_ko_m2_col ON iso_ko_m2 USING sift_col (id, a, b) WITH (scope = 'mb: b -> iso_ko_mq(b, g); ma: a -> iso_ko_mp(a, g)'); }

session s3
step s3hold	{ SELECT pg_advisory_lock(82000 + sift._test_phase('SIFT_TEST_PHASE_COL_KEYSTORE_LOCK')); }
step s3go	{ SELECT pg_advisory_unlock(82000 + sift._test_phase('SIFT_TEST_PHASE_COL_KEYSTORE_LOCK')); }
step s3n	{ SELECT count(*) AS scoped FROM pg_class WHERE relname IN ('iso_ko_f1_col', 'iso_ko_f2_col'); }
step s3m	{ SELECT count(*) AS scoped FROM pg_class WHERE relname IN ('iso_ko_m1_col', 'iso_ko_m2_col'); }

permutation s3hold s1pq s2qp(s1pq) s3go s3n
permutation s3hold s1mpq s2mqp(s1mpq) s3go s3m
