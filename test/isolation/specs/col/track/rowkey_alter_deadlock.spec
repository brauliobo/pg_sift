# ALTER INDEX of a sift_col index whose track_changes names a row key column checks that column on the table while it holds the index. A statement that holds the table and then asks for the
# index waits for the ALTER, so the check must not wait for the table: the ALTER is refused at once (55P03, "run the statement again"), not left to a deadlock the server breaks.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE iso_rk (id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_rk SELECT g, g FROM generate_series(1, 10) g;
	CREATE INDEX iso_rk_idx ON iso_rk USING sift_col (id, v) WITH (track_changes = 'ctid');
}

teardown
{
	DROP TABLE iso_rk;
}

session s1
setup		{ SET deadlock_timeout = '100ms'; }
step s1b	{ BEGIN; }
step s1set	{ ALTER INDEX iso_rk_idx SET (track_changes = 'id'); }
step s1r	{ ROLLBACK; }

session s2
setup		{ SET deadlock_timeout = '100ms'; }
step s2lock	{ BEGIN; LOCK TABLE iso_rk IN ACCESS EXCLUSIVE MODE; }
step s2idx	{ ALTER INDEX iso_rk_idx RESET (track_changes); }
step s2c	{ COMMIT; }

permutation s2lock s1b s1set s2idx s1r s2c
