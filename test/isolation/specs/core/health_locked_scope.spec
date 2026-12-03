# sift.health reads a stale scope summary from sift.status (maint_due scope_refresh) and opens no index itself: a scope index that another session holds under an exclusive lock is
# reported without a wait (the check read sift.scope_stats of every scope index, which waited for the lock, and a Format 2.0 summary has no dirty_keys, so it never fired).
# requires: col

setup
{
	SET sift.async_maintenance = off;
	CREATE TABLE hl_pairs (member_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_id, tenant_id));
	INSERT INTO hl_pairs SELECT i, 1 + i % 5 FROM generate_series(1, 400) i;
	CREATE INDEX hl_pairs_journal ON hl_pairs USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
	CREATE TABLE hl_events (id int PRIMARY KEY, member_id int NOT NULL, kind int NOT NULL, amount int NOT NULL);
	INSERT INTO hl_events SELECT i, 1 + i % 400, i % 7, i FROM generate_series(1, 3000) i;
	CREATE INDEX hl_events_scope ON hl_events USING sift_col (id, member_id, kind, amount)
		WITH (scope = 'tenant_id: member_id -> hl_pairs(member_id, tenant_id) using hl_pairs_pkey cols(kind, amount)');
	UPDATE hl_pairs SET tenant_id = tenant_id % 5 + 1 WHERE member_id <= 200;
}

teardown
{
	DROP TABLE hl_events, hl_pairs;
}

session s1
step s1lock		{ BEGIN; LOCK TABLE hl_events IN ACCESS EXCLUSIVE MODE; REINDEX INDEX hl_events_scope; }
step s1rollback	{ ROLLBACK; }

session s2
step s2health	{ SELECT check_name, action_sql FROM sift.health('hl_events_scope') ORDER BY 1; }
step s2state	{ SELECT state, maint_due FROM sift.status('hl_events_scope'); }

# the stale summary is reported with the statement that refreshes it
permutation s2state s2health
# the index locked by another session: a row of its state, no wait
permutation s1lock s2state s2health s1rollback
