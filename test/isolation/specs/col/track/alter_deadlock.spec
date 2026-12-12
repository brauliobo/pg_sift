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
	CREATE TABLE iso_d (id int, v int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_d SELECT g, g FROM generate_series(1, 10) g;
	CREATE INDEX iso_d_idx ON iso_d USING sift_col (id);
}

teardown
{
	DROP TABLE iso_d;
}

session s1
step s1b	{ BEGIN; }
step s1off	{ ALTER INDEX iso_d_idx SET (track_changes = 'off'); }
step s1r	{ ROLLBACK; }

session s2
step s2b	{ BEGIN; SELECT count(*) AS n FROM iso_d; }
step s2on	{ ALTER INDEX iso_d_idx RESET (track_changes); }
step s2c	{ COMMIT; }

permutation s2b s1b s1off s2on s2c s1r
