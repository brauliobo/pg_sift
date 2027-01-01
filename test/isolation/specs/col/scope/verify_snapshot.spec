# sift.col_scope_verify runs in the snapshot of its caller: a REPEATABLE READ transaction that took its snapshot before another session committed an edit of the pairs and of the facts
# verifies the state it sees (the pairs of its snapshot against the facts of its snapshot, stored units patched for its reader) and finds the index consistent; so does a new transaction
# after the edit, and the check does not leave a setting behind in the session. A transaction older than the build that is still open holds back the xmin of every snapshot: the build
# ended before the snapshot all the same, and the summary is read. The index is Format 2.0, whose scope summary a read takes: Format 1 scope units have no reader.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE iso_pairs (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = off);
	INSERT INTO iso_pairs SELECT m, 1 + (m * 5 + j * 2) % 6 FROM generate_series(1, 120) m, generate_series(0, 2) j WHERE j < m % 4;
	CREATE INDEX iso_pairs_journal ON iso_pairs USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
	CREATE TABLE iso_facts (id int PRIMARY KEY, dim_a_id int, amount int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_facts SELECT i, 1 + i % 120, i % 10 FROM generate_series(1, 2400) i;
	CREATE INDEX iso_facts_col ON iso_facts USING sift_col (id, dim_a_id, amount) WITH (scope = 'tenant_id: dim_a_id -> iso_pairs(dim_a_id, tenant_id)');
}

setup
{
	REINDEX INDEX iso_facts_col;
}

teardown
{
	DROP TABLE iso_facts, iso_pairs;
}

session reader
step rbegin	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) AS snapshot_taken FROM iso_facts WHERE id = 1; }
step rverify	{ SELECT scope_key, problem, detail FROM sift.col_scope_verify('iso_facts_col', 50) ORDER BY scope_key; SELECT problem FROM sift.check('iso_facts_col', summaries => true); }
step rsetting	{ SHOW sift.enable_agg; }
step rend	{ COMMIT; }

session writer
setup		{ DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$; }
step wedit	{ BEGIN; DELETE FROM iso_pairs WHERE tenant_id = 2; INSERT INTO iso_pairs SELECT m, 2 FROM generate_series(1, 40) m ON CONFLICT DO NOTHING;
		  UPDATE iso_facts SET dim_a_id = 1 + dim_a_id % 120 WHERE id % 7 = 0; DELETE FROM iso_facts WHERE id % 11 = 0; COMMIT; }
step wreindex	{ REINDEX INDEX iso_facts_col; }

session holder
step hbegin	{ BEGIN; SELECT pg_current_xact_id() IS NOT NULL AS xid_taken; }
step hend	{ COMMIT; }

permutation rverify
permutation rbegin wedit rverify rend rverify rsetting
permutation hbegin wreindex rverify hend
