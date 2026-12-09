# A compatible reader lock prevents the orphan sweep, and sixteen stale CAS attempts leave the scope refresh queued.
# requires: col tam gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE TABLE iso_guard_sweep (id int) USING sift_table;
	INSERT INTO iso_guard_sweep VALUES (1);
	SELECT sift._test_f2_note_orphans('iso_guard_sweep');
	CREATE TABLE iso_guard_pairs (member int NOT NULL, grp int NOT NULL, PRIMARY KEY (member, grp));
	INSERT INTO iso_guard_pairs SELECT i, i % 4 FROM generate_series(1, 32) i;
	CREATE SEQUENCE iso_guard_xmin;
	CREATE TABLE iso_guard_fact (member int, v int);
	INSERT INTO iso_guard_fact SELECT i, i FROM generate_series(1, 32) i;
	CREATE INDEX iso_guard_idx ON iso_guard_fact USING sift_col (member, v)
		WITH (scope = 'grp: member -> iso_guard_pairs(member, grp)', track_changes = 'ctid');
	UPDATE iso_guard_pairs SET grp = 5 WHERE member = 1;
}

teardown
{
	DROP TABLE iso_guard_sweep, iso_guard_fact, iso_guard_pairs;
	DROP SEQUENCE iso_guard_xmin;
}

session reader
step hold_read { BEGIN; LOCK TABLE iso_guard_sweep IN ROW SHARE MODE; }
step end_read { COMMIT; }
step hold_snapshot { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM iso_guard_pairs; }
step read_journal
{
	SELECT c.why, c.key
	FROM sift._test_scope_take('iso_guard_idx', 0) s, iso_guard_xmin x,
	LATERAL sift._test_scope_journal_changes('iso_guard_idx', 0, s.lineage, x.last_value::text::xid, 32) c;
}
step end_snapshot { COMMIT; }

session checker
setup { SET client_min_messages = notice; SET max_parallel_maintenance_workers = 0; }
step check_locked { SELECT count(*) AS problems FROM sift.check('iso_guard_sweep', true); }
step check_unlocked { SELECT count(*) AS problems FROM sift.check('iso_guard_sweep', true); }
step exhaust
{
	SET sift.async_maintenance = on;
	SELECT sift._test_maint_workers_hold(256) > 0 AS workers_held;
	SET statement_timeout = '1s';
	SELECT * FROM sift._test_f2_scope_refresh_cas('iso_guard_idx', 16);
}
step queued
{
	SELECT EXISTS (SELECT FROM sift_internal.maint_queue()
		WHERE relation = 'iso_guard_idx'::regclass AND job = 'scope_refresh' AND queued) AS queued;
	SET sift.async_maintenance = off;
	SELECT sift._test_f2_scope_refresh('iso_guard_idx', true) AS refreshed;
	SELECT sift._test_maint_workers_hold(0) AS workers_released;
}

step edit_pair { UPDATE iso_guard_pairs SET grp = 6 WHERE member = 2; }
step recent_xmin
{
	SELECT setval('iso_guard_xmin', horizon::text::bigint) IS NOT NULL AS stamped
	FROM sift._test_scope_take('iso_guard_idx', 0);
}

permutation hold_read check_locked end_read check_unlocked exhaust queued hold_snapshot edit_pair recent_xmin read_journal end_snapshot
