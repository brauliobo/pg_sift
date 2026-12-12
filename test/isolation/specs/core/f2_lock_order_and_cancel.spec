# R8: Canonical F2 lock order (pin_splits + packed compaction + pack_tails = 0 deadlocks) and pg_cancel_backend() mid-VACUUM (maintenance_busy flips true->false, rel_hold freed).
# requires: tam col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;

	CREATE TABLE f2_r8 (id int) USING sift_table WITH (autovacuum_enabled = false);
	SELECT sift.table_set_option('f2_r8', 'key_order', 'id');
	SELECT sift._test_f2_split_many('f2_r8', 1, NULL, 7, 100) = 7 AS split_ok;
	INSERT INTO f2_r8 SELECT g FROM generate_series(1, 8) g;
	INSERT INTO f2_r8 SELECT 100 + g FROM generate_series(1, 5) g;
	INSERT INTO f2_r8 SELECT 200 + g FROM generate_series(1, 5) g;
	INSERT INTO f2_r8 SELECT 300 + g FROM generate_series(1, 5) g;
	INSERT INTO f2_r8 SELECT 400 + g FROM generate_series(1, 5) g;
	INSERT INTO f2_r8 SELECT 500 + g FROM generate_series(1, 5) g;
	INSERT INTO f2_r8 SELECT 600 + g FROM generate_series(1, 5) g;
	INSERT INTO f2_r8 SELECT 700 + g FROM generate_series(1, 5) g;
}
setup { VACUUM FREEZE f2_r8; }
setup
{
	SELECT sift._test_f2_pack_tails('f2_r8') >= 2 AS packed_init;
	-- Delete 1/8 rows in partition 1 and fold DV with dead_rewrite_pct = 50 so the part stays packed.
	DELETE FROM f2_r8 WHERE id = 1;
	SET sift.dead_rewrite_pct = 50;
}
setup { VACUUM f2_r8; }
setup
{
	RESET sift.dead_rewrite_pct;
	CREATE TABLE f2_r8_v (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO f2_r8_v SELECT g, g FROM generate_series(1, 300) g;
	DELETE FROM f2_r8_v WHERE id % 2 = 0;
}

teardown
{
	DROP TABLE f2_r8, f2_r8_v;
}

session s1
setup			{ SET sift.test_create_format1 = off; SET sift.async_maintenance = off; SET deadlock_timeout = '100ms'; }
step s1_pin		{ BEGIN; SET LOCAL sift.test_limits = 'rowlock_escalate_at=4'; SELECT count(*) AS locked FROM (SELECT id FROM f2_r8 WHERE id BETWEEN 2 AND 8 FOR UPDATE) q; }
step s1_commit	{ COMMIT; }
step s1_gate	{ SET sift.test_phase_gate = 8800; }
step s1_vac		{ VACUUM f2_r8_v; }
step s1_ping	{ SET sift.test_phase_gate = 0; SELECT 1 AS s1_alive; }

session s2
setup			{ SET sift.test_create_format1 = off; SET sift.async_maintenance = off; SET deadlock_timeout = '100ms'; SET sift.dead_rewrite_pct = 5; }
step s2_compact	{ SELECT sift._test_f2_compact_step('f2_r8', 1, 2) AS step_result; }
step s2_check	{ SELECT sift._test_f2_check('f2_r8') ~ '^parts=' AS consistent; }
step s2_lock	{ SELECT pg_advisory_lock(8800 + sift._test_phase('SIFT_F2_GATE_COMPACT')); }
step s2_busy	{ SELECT (SELECT maintenance_busy FROM sift.space('f2_r8_v')) AS space_busy, (SELECT busy FROM sift.maintain('f2_r8_v')) AS maint_busy; }
step s2_cancel	{ SELECT pg_cancel_backend(pid) IS NOT NULL AS cancelled FROM pg_stat_activity WHERE query = 'VACUUM f2_r8_v;' AND pid <> pg_backend_pid(); }
step s2_unlock	{ SELECT pg_advisory_unlock(8800 + sift._test_phase('SIFT_F2_GATE_COMPACT')); }
step s2_after	{ SELECT (SELECT maintenance_busy FROM sift.space('f2_r8_v')) AS space_busy, (SELECT busy FROM sift.maintain('f2_r8_v')) AS maint_busy; }

session s3
setup			{ SET sift.test_create_format1 = off; SET sift.async_maintenance = off; SET deadlock_timeout = '100ms'; }
step s3_pack	{ SELECT sift._test_f2_pack_tails('f2_r8') >= 0 AS pack_ok; }

permutation s1_pin s2_compact s3_pack s1_commit s2_compact s3_pack s2_check
permutation s2_lock s1_gate s1_vac s2_busy s2_cancel s2_unlock s1_ping s2_after
