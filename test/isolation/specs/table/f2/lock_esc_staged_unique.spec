# A statement that stages an insert while its own scan locks enough rows to hold the relation keeps the mark of the staged row (the scan wrote the stage out before the insert): an
# insert of the same key by another transaction finds the mark, waits for the inserter and fails on the unique index once it commits, and the table never holds the key twice.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_esu (id int PRIMARY KEY, val int) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_esu SELECT i, 0 FROM generate_series(1, 256) i;
	CREATE FUNCTION iso_esu_add(k int, at int) RETURNS bool LANGUAGE plpgsql AS $$
	BEGIN
		IF k = at THEN INSERT INTO iso_esu VALUES (5000, 1); END IF;
		RETURN true;
	END $$;
}

teardown
{
	DROP TABLE iso_esu;
	DROP FUNCTION iso_esu_add;
}

session s1
setup		{ SET sift.test_limits = 'rowlock_escalate_at=64'; }
step s1b	{ BEGIN; }
step s1sub	{ SAVEPOINT a; }
step s1big	{ UPDATE iso_esu SET val = val + 1 WHERE id <= 80 AND iso_esu_add(id, 3); }
step s1c	{ COMMIT; }

session s2
setup		{ SET sift.test_limits = 'rowlock_escalate_at=64'; }
step s2ins	{ INSERT INTO iso_esu VALUES (5000, 2); }
step s2v	{ SELECT id, count(*) FROM iso_esu WHERE id >= 5000 GROUP BY id ORDER BY id; }

permutation s1b s1big s2ins s1c s2v
permutation s1b s1sub s1big s2ins s1c s2v
