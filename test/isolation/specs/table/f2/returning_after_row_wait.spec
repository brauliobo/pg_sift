# RETURNING OLD / NEW of a sift_table (PostgreSQL 18+) for a row another
# session updated while this one waited for it: the waiting statement re-reads
# the committed row, so OLD is what the holder committed and NEW is what this
# statement wrote, for UPDATE (column delta), MERGE, DELETE and INSERT ... ON
# CONFLICT DO UPDATE, matching a heap twin.
# requires: tam pg18
# skip-reason: RETURNING OLD needs PostgreSQL 18

setup
{
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE ro_t (id int PRIMARY KEY, c1 int, c2 int, c3 int, c4 int, v int, note text)
		USING sift_table WITH (autovacuum_enabled = false);
	CREATE TABLE ro_h (LIKE ro_t INCLUDING ALL);
	INSERT INTO ro_t SELECT g, g, g, g, g, g * 10, 'n' || g FROM generate_series(1, 500) g;
	INSERT INTO ro_h SELECT * FROM ro_t;
}

setup
{
	VACUUM ro_t;
}

teardown
{
	DROP TABLE ro_t, ro_h;
}

session holder
setup		{ SET application_name = 'ret_holder'; }
step h_upd_t	{ BEGIN; UPDATE ro_t SET v = v + 1 WHERE id = 90; }
step h_mrg_t	{ BEGIN; UPDATE ro_t SET v = v + 1 WHERE id = 91; }
step h_del_t	{ BEGIN; UPDATE ro_t SET v = v + 1 WHERE id = 92; }
step h_ups_t	{ BEGIN; UPDATE ro_t SET v = v + 1 WHERE id = 93; }
step h_upd_h	{ BEGIN; UPDATE ro_h SET v = v + 1 WHERE id = 90; }
step h_mrg_h	{ BEGIN; UPDATE ro_h SET v = v + 1 WHERE id = 91; }
step h_del_h	{ BEGIN; UPDATE ro_h SET v = v + 1 WHERE id = 92; }
step h_ups_h	{ BEGIN; UPDATE ro_h SET v = v + 1 WHERE id = 93; }
step h_commit	{ COMMIT; }

session waiter
setup		{ SET application_name = 'ret_waiter'; SET statement_timeout = '3s'; }
step w_upd_t	{ UPDATE ro_t SET v = v + 100 WHERE id = 90 RETURNING old.v, new.v; }
step w_mrg_t	{ MERGE INTO ro_t t USING (SELECT 91 AS id) s ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = t.v + 100 RETURNING merge_action(), old.v, new.v; }
step w_del_t	{ DELETE FROM ro_t WHERE id = 92 RETURNING old.v, old.note; }
step w_ups_t	{ INSERT INTO ro_t (id, v) VALUES (93, 5) ON CONFLICT (id) DO UPDATE SET v = ro_t.v + 100 RETURNING old.v, new.v; }
step w_upd_h	{ UPDATE ro_h SET v = v + 100 WHERE id = 90 RETURNING old.v, new.v; }
step w_mrg_h	{ MERGE INTO ro_h t USING (SELECT 91 AS id) s ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = t.v + 100 RETURNING merge_action(), old.v, new.v; }
step w_del_h	{ DELETE FROM ro_h WHERE id = 92 RETURNING old.v, old.note; }
step w_ups_h	{ INSERT INTO ro_h (id, v) VALUES (93, 5) ON CONFLICT (id) DO UPDATE SET v = ro_h.v + 100 RETURNING old.v, new.v; }

session obs
step o_blocked
{
	SELECT count(*) AS blocked_by_holder
	FROM pg_stat_activity aw
	JOIN pg_stat_activity ah
	  ON ah.datname = current_database()
	 AND ah.application_name = 'ret_holder'
	WHERE aw.datname = current_database()
	  AND aw.application_name = 'ret_waiter'
	  AND ah.pid = ANY(pg_blocking_pids(aw.pid));
}
step o_parity
{
	SELECT (SELECT count(*) FROM (
	            (SELECT * FROM ro_t EXCEPT ALL SELECT * FROM ro_h)
	            UNION ALL
	            (SELECT * FROM ro_h EXCEPT ALL SELECT * FROM ro_t)
	        ) d) AS table_diffs;
}

permutation
	h_upd_t w_upd_t o_blocked h_commit
	h_upd_h w_upd_h o_blocked h_commit
	h_mrg_t w_mrg_t o_blocked h_commit
	h_mrg_h w_mrg_h o_blocked h_commit
	h_del_t w_del_t o_blocked h_commit
	h_del_h w_del_h o_blocked h_commit
	h_ups_t w_ups_t o_blocked h_commit
	h_ups_h w_ups_h o_blocked h_commit
	o_parity
