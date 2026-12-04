# ALTER INDEX ... SET (scope = ...) of a sift_col index resolves the scope against the table while it holds the index. A statement that holds the table and then asks for the index waits for the
# ALTER, so the ALTER must not wait for the table: it is refused at once (55P03, "run the statement again"), not left to a deadlock the server breaks after deadlock_timeout. The connections
# and the scopes are resolved under one brief lock of the table (sift_col_alter_reconcile), which the scope resolution needs: the index has no connect and its track_changes is off.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE iso_sa_pairs (dim_a_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (dim_a_id, group_id)) WITH (autovacuum_enabled = off);
	CREATE INDEX iso_sa_pairs_journal ON iso_sa_pairs USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');
	CREATE TABLE iso_sa (id int PRIMARY KEY, dim_a_id int) WITH (autovacuum_enabled = off);
	CREATE INDEX iso_sa_idx ON iso_sa USING sift_col (id, dim_a_id) WITH (track_changes = 'off');
}

teardown
{
	DROP TABLE iso_sa, iso_sa_pairs;
}

session s1
setup		{ SET deadlock_timeout = '100ms'; }
step s1b	{ BEGIN; }
step s1set	{ ALTER INDEX iso_sa_idx SET (scope = 'group_id: dim_a_id -> iso_sa_pairs(dim_a_id, group_id)'); }
step s1r	{ ROLLBACK; }

session s2
setup		{ SET deadlock_timeout = '100ms'; }
step s2lock	{ BEGIN; LOCK TABLE iso_sa IN ACCESS EXCLUSIVE MODE; }
step s2idx	{ ALTER INDEX iso_sa_idx RESET (track_changes); }
step s2c	{ COMMIT; }

permutation s2lock s1b s1set s2idx s1r s2c
