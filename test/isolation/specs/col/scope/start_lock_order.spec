# Two builds whose scopes name the same relations of pairs in other orders, the journal indexes of both made already: sift_scope_start locks each journal index ShareUpdateExclusive and holds
# the writers of its relation out to the end of the build. It takes them in the order of the OIDs of the relations, not of the declarations: the second build waits for the first, and neither
# is left to a deadlock the server breaks. A transaction that writes each relation holds the first build between the two journals until it commits.
# requires: col format_pin

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE iso_so_p (a int NOT NULL, g int NOT NULL, PRIMARY KEY (a, g)) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_so_q (b int NOT NULL, g int NOT NULL, PRIMARY KEY (b, g)) WITH (autovacuum_enabled = off);
	INSERT INTO iso_so_p SELECT i, i % 3 FROM generate_series(1, 20) i;
	INSERT INTO iso_so_q SELECT i, i % 4 FROM generate_series(1, 20) i;
	SET sift.test_create_format1 = on;
	CREATE INDEX iso_so_p_journal ON iso_so_p USING sift_col (a, g) WITH (track_changes = 'ctid');
	CREATE INDEX iso_so_q_journal ON iso_so_q USING sift_col (b, g) WITH (track_changes = 'ctid');
	RESET sift.test_create_format1;
	CREATE TABLE iso_so_f1 (id int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = off);
	CREATE TABLE iso_so_f2 (id int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_so_f1 SELECT i, 1 + i % 20, 1 + i % 20 FROM generate_series(1, 100) i;
	INSERT INTO iso_so_f2 SELECT i, 1 + i % 20, 1 + i % 20 FROM generate_series(1, 100) i;
}

teardown
{
	DROP TABLE iso_so_f1, iso_so_f2, iso_so_p, iso_so_q CASCADE;
}

session s1
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; }
step s1pq	{ CREATE INDEX iso_so_f1_col ON iso_so_f1 USING sift_col (id, a, b) WITH (scope = 'ga: a -> iso_so_p(a, g); gb: b -> iso_so_q(b, g)'); }

session s2
setup		{ SET deadlock_timeout = '100ms'; SET client_min_messages = warning; }
step s2qp	{ CREATE INDEX iso_so_f2_col ON iso_so_f2 USING sift_col (id, a, b) WITH (scope = 'gb: b -> iso_so_q(b, g); ga: a -> iso_so_p(a, g)'); }

session s3
step s3w	{ BEGIN; INSERT INTO iso_so_p VALUES (100, 1); }
step s3c	{ COMMIT; }

session s4
step s4w	{ BEGIN; INSERT INTO iso_so_q VALUES (100, 1); }
step s4c	{ COMMIT; }
step s4n	{ SELECT count(*) AS scoped FROM pg_class WHERE relname IN ('iso_so_f1_col', 'iso_so_f2_col'); }

permutation s3w s4w s1pq s2qp(s1pq) s3c s4c s4n
