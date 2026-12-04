# sift.health reads the stale scope summaries from sift.status (stale_scopes) and opens no index itself: a scope index that another session holds under an exclusive lock is
# reported without a wait (the check read sift.scope_stats of every scope index, which waited for the lock, and a Format 2.0 summary has no dirty_keys, so it never fired).
# stale_scopes counts apart from maint_due, which names the first of the pending steps only (a slab to flush comes before a scope refresh), and counts the scopes of a sift_table
# too. Whether a summary is stale is asked of the pairs only while no session holds a lock on them or on an index of them (their journal under REINDEX) that a read waits for: the status
# does not wait, and does not count it. The scope of a sift_table is a Format 2.0 option: the tables and indexes are Format 2.0 on both runs.
# requires: col

setup
{
	SET sift.async_maintenance = off;
	SET sift.test_create_format1 = off;
	CREATE TABLE hl_pairs (member_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_id, tenant_id));
	INSERT INTO hl_pairs SELECT i, 1 + i % 5 FROM generate_series(1, 400) i;
	CREATE INDEX hl_pairs_journal ON hl_pairs USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
	CREATE TABLE hl_events (id int PRIMARY KEY, member_id int NOT NULL, kind int NOT NULL, amount int NOT NULL);
	INSERT INTO hl_events SELECT i, 1 + i % 400, i % 7, i FROM generate_series(1, 3000) i;
	CREATE INDEX hl_events_scope ON hl_events USING sift_col (id, member_id, kind, amount)
		WITH (scope = 'tenant_id: member_id -> hl_pairs(member_id, tenant_id) using hl_pairs_pkey cols(kind, amount)');
	CREATE TABLE hl_table (id int, member_id int NOT NULL, kind int, amount int) USING sift_table;
	SELECT sift.table_set_option('hl_table', 'scope', 'tenant_id: member_id -> hl_pairs(member_id, tenant_id) cols(kind, amount)');
	INSERT INTO hl_table SELECT i, 1 + i % 400, i % 7, i FROM generate_series(1, 3000) i;
}
setup { VACUUM hl_table; }
setup { UPDATE hl_pairs SET tenant_id = tenant_id % 5 + 1 WHERE member_id <= 200; }

teardown
{
	DROP TABLE hl_events, hl_table, hl_pairs;
}

session s1
step s1lock		{ BEGIN; LOCK TABLE hl_events IN ACCESS EXCLUSIVE MODE; REINDEX INDEX hl_events_scope; }
step s1pairs	{ BEGIN; LOCK TABLE hl_pairs IN ACCESS EXCLUSIVE MODE; }
step s1journal	{ BEGIN; REINDEX INDEX hl_pairs_journal; }
step s1rollback	{ ROLLBACK; }

session s2
step s2health	{ SELECT relation, check_name, action_sql FROM sift.health() WHERE relation IN ('hl_events_scope'::regclass, 'hl_table'::regclass) ORDER BY 1, 2; }
step s2state	{ SELECT relation, state, maint_due, stale_scopes FROM sift.status() WHERE relation IN ('hl_events_scope'::regclass, 'hl_table'::regclass) ORDER BY 1; }
step s2write	{ DELETE FROM hl_events WHERE id <= 50; INSERT INTO hl_events SELECT i, 1 + i % 400, i % 7, i FROM generate_series(3001, 3100) i; }

# the stale summaries of the index and of the table are reported with the statement that refreshes them
permutation s2state s2health
# a slab to flush is the step maint_due names first: the stale summary is still counted and reported
permutation s2write s2state s2health
# the index locked by another session: a row of its state, no wait
permutation s1lock s2state s2health s1rollback
# the pairs locked by another session: no wait, and no summary counted stale that could not be looked at
permutation s1pairs s2state s2health s1rollback s2state
# the journal of the pairs under REINDEX in another session: no wait either
permutation s1journal s2state s2health s1rollback
