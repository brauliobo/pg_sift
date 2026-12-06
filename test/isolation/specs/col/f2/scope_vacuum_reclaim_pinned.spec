# Concurrent REPEATABLE READ snapshot + VACUUM / compaction / scope refresh on a multi-partition scoped index:
# proves Bug A (pre-snapshot quarantine reclaims under self vacuum_read, post-snapshot stays protected),
# Bug C (pinned quarantine backpressure bounds relation growth while snapshot holds horizon),
# and clean reclamation + tail shrink + sift.check = 0 once the snapshot commits.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	SET max_parallel_maintenance_workers = 0;
	SET max_parallel_workers_per_gather = 0;
	SET sift.test_limits = 'f2_granule_rows=64';
	CREATE TABLE iso_sb_grp (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
	INSERT INTO iso_sb_grp SELECT e, 1 + (e % 12) FROM generate_series(1, 240) e;
	CREATE TABLE iso_sb_f (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, v int NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = false);
	CREATE INDEX iso_sb_idx ON iso_sb_f USING sift_col (id, entity_id, event_date, v, pad)
	WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> iso_sb_grp(entity_id, group_id)', track_changes = 'ctid');
	SELECT sift._test_f2_split_many('iso_sb_idx', 1, NULL, 3, 60);
	INSERT INTO iso_sb_f SELECT i, 1 + (i % 240), DATE '2025-01-01' + (i % 90), i % 20, md5(i::text) FROM generate_series(1, 4000) i;
	SELECT sift.maintain('iso_sb_idx');
	CREATE TABLE iso_sb_snap (tag text, bytes bigint, ans text);
}

teardown
{
	DROP TABLE iso_sb_snap, iso_sb_f, iso_sb_grp;
}

session s2
step s2begin	{
	BEGIN ISOLATION LEVEL REPEATABLE READ;
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.enable_agg = on;
	INSERT INTO iso_sb_snap SELECT 's2_first', pg_relation_size('iso_sb_idx'),
		(SELECT string_agg(g.group_id || ':' || c || ':' || s, ',' ORDER BY g.group_id)
		 FROM (SELECT g.group_id, count(*) c, sum(f.v) s FROM iso_sb_f f JOIN iso_sb_grp g ON g.entity_id = f.entity_id GROUP BY g.group_id) g);
	SELECT count(*) > 0 AS s2_held FROM iso_sb_snap WHERE tag = 's2_first';
}
step s2check	{
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.enable_agg = on;
	SELECT (SELECT string_agg(g.group_id || ':' || c || ':' || s, ',' ORDER BY g.group_id)
	        FROM (SELECT g.group_id, count(*) c, sum(f.v) s FROM iso_sb_f f JOIN iso_sb_grp g ON g.entity_id = f.entity_id GROUP BY g.group_id) g)
	     = (SELECT ans FROM iso_sb_snap WHERE tag = 's2_first') AS s2_snapshot_intact;
}
step s2commit	{ COMMIT; }

session s1
setup		{ SET sift.test_create_format1 = off; SET sift.async_maintenance = off; SET max_parallel_maintenance_workers = 0; SET sift.test_limits = 'f2_granule_rows=64'; }
step s1delvac	{
	SELECT sift._test_f2_release('iso_sb_idx', (sift._test_f2_alloc('iso_sb_idx', 96)).start, 96, 'now') IS NOT NULL AS pinned_q;
	INSERT INTO iso_sb_snap SELECT 'pinned0', (SELECT high_water * 8192 FROM sift.space('iso_sb_idx')), NULL;
	SELECT pending_blocks >= 96 AS pinned_q_ok FROM sift.space('iso_sb_idx');
}
step s1churn	{
	INSERT INTO iso_sb_f SELECT 10000 + i, 1 + (i % 240), DATE '2025-05-01' + (i % 30), i % 20, md5(i::text) FROM generate_series(1, 200) i;
	SELECT sift.promote('iso_sb_idx') >= 0 AS p1;
	SELECT sift.maintain('iso_sb_idx') IS NOT NULL AS m1;
	INSERT INTO iso_sb_f SELECT 20000 + i, 1 + (i % 240), DATE '2025-06-01' + (i % 30), i % 20, md5((i + 999)::text) FROM generate_series(1, 200) i;
	SELECT sift.promote('iso_sb_idx') >= 0 AS p2;
	SELECT sift.maintain('iso_sb_idx') IS NOT NULL AS m2;
	SELECT high_water * 8192 <= ((SELECT bytes FROM iso_sb_snap WHERE tag = 'pinned0') * 3) / 2 + 524288 AS pinned_bounded
	FROM sift.space('iso_sb_idx');
}
step s1xid	{ SELECT txid_current() > 0 AS x_end; }
step s1vac	{ VACUUM iso_sb_f; }
step s1reclaim	{
	SELECT txid_current() > 0 AS x2_end;
	SELECT sift._test_f2_reclaim('iso_sb_idx') >= 0 AS r_end;
	SELECT sift._test_f2_tail_relocate('iso_sb_idx') >= 0 AS tr_end;
	SELECT sift._test_f2_tail_shrink('iso_sb_idx') IS NOT NULL AS ts_end;
	SELECT pending_blocks = 0 AS reclaimed,
	       high_water * 8192 <= (SELECT bytes FROM iso_sb_snap WHERE tag = 'pinned0') AS shrank,
	       (SELECT count(*) = 0 FROM sift.check('iso_sb_idx', true)) AS check_ok
	FROM sift.space('iso_sb_idx');
}

permutation s2begin s1delvac s1churn s2check s2commit s1xid s1vac s1reclaim
