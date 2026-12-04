# Two builds whose scopes of text keys name the same relations of pairs in other orders: each scope key store is ensured under a lock of its table held to the end of the build
# (sift_keystore_ensure). The builds take them in the order of the OIDs of the tables, not of the declarations: the second waits for the first, and neither is left to a deadlock the server
# breaks. The stores exist; each build waits after it locked a store (sift.test_phase_gate + 22) until the third session lets both go on.
# requires: col gates

setup
{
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
}

teardown
{
	DROP TABLE iso_ko_f0, iso_ko_f1, iso_ko_f2, iso_ko_p, iso_ko_q CASCADE;
}

session s1
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; SET sift.test_phase_gate = 82000; }
step s1pq	{ CREATE INDEX iso_ko_f1_col ON iso_ko_f1 USING sift_col (id, a, b) WITH (scope = 'ga: a -> iso_ko_p(a, g); gb: b -> iso_ko_q(b, g)'); }

session s2
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; SET sift.test_phase_gate = 82000; }
step s2qp	{ CREATE INDEX iso_ko_f2_col ON iso_ko_f2 USING sift_col (id, a, b) WITH (scope = 'gb: b -> iso_ko_q(b, g); ga: a -> iso_ko_p(a, g)'); }

session s3
step s3hold	{ SELECT pg_advisory_lock(82022); }
step s3go	{ SELECT pg_advisory_unlock(82022); }
step s3n	{ SELECT count(*) AS scoped FROM pg_class WHERE relname IN ('iso_ko_f1_col', 'iso_ko_f2_col'); }

permutation s3hold s1pq s2qp(s1pq) s3go s3n
