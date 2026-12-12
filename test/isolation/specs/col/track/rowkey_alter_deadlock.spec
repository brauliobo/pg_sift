# The table holder can still alter the index while the tracking change waits for the table. Its commit releases the waiting ALTER.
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
step s1b	{ BEGIN; }
step s1set	{ ALTER INDEX iso_rk_idx SET (track_changes = 'id'); }
step s1r	{ ROLLBACK; }

session s2
step s2lock	{ BEGIN; LOCK TABLE iso_rk IN ACCESS EXCLUSIVE MODE; }
step s2idx	{ ALTER INDEX iso_rk_idx RESET (track_changes); }
step s2c	{ COMMIT; }

permutation s2lock s1b s1set s2idx s2c s1r
