# An UPDATE that keeps the columns of a sift_col index notes the new address as unchanged when the index hears of it, and the row trigger of the statement reads the note. An UPDATE that fails
# in a savepoint (a unique violation of another index) leaves its note behind. After ROLLBACK TO SAVEPOINT, TRUNCATE gives the table and the index new files, INSERT and REINDEX put the rows into
# a part of the index again, and the next UPDATE changes an indexed column of a row whose new version lands on the noted address. The note of the rolled back subtransaction must not tell that
# UPDATE that its index columns stayed: the heap plan and the index answer the same rows.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE iso_us (id int NOT NULL, u int NOT NULL, k int NOT NULL) WITH (autovacuum_enabled = off);
	CREATE INDEX iso_us_col ON iso_us USING sift_col (id, k) WITH (track_changes = 'ctid');
	CREATE UNIQUE INDEX iso_us_u ON iso_us (u);
	INSERT INTO iso_us VALUES (1, 1, 10), (2, 2, 20);
	CREATE FUNCTION iso_us_q(mode text) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE r text;
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		PERFORM set_config('sift.enable_agg', (mode = 'index')::text, true);
		PERFORM set_config('sift.agg_force', (mode = 'index')::text, true);
		PERFORM set_config('sift.enable_col_scan', (mode = 'index')::text, true);
		PERFORM set_config('enable_seqscan', (mode = 'heap')::text, true);
		PERFORM set_config('enable_indexscan', (mode = 'index')::text, true);
		PERFORM set_config('enable_bitmapscan', 'off', true);
		EXECUTE 'SELECT string_agg(id || ''='' || k, '' '' ORDER BY id) FROM (SELECT id, k, count(*) FROM iso_us GROUP BY id, k) t' INTO r;
		RETURN r;
	END $$;
}

teardown
{
	DROP TABLE iso_us;
	DROP FUNCTION iso_us_q(text);
}

session s1
step s1b	{ BEGIN; SAVEPOINT a; }
step s1dup	{ UPDATE iso_us SET u = 2 WHERE id = 1; }
step s1rb	{ ROLLBACK TO SAVEPOINT a; }
step s1trunc	{ TRUNCATE iso_us; INSERT INTO iso_us VALUES (1, 1, 10), (2, 2, 20); REINDEX INDEX iso_us_col; }
step s1upd	{ UPDATE iso_us SET k = 99 WHERE id = 1; }
step s1c	{ COMMIT; }
step s1q	{ SELECT iso_us_q('heap') AS heap, iso_us_q('index') AS index; }

permutation s1b s1dup s1rb s1trunc s1upd s1c s1q
permutation s1b s1dup s1rb s1trunc s1upd s1q s1c
