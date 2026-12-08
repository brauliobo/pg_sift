# Row lock LAST_LOCKER (xmax) survival across stripe overflow (table/f2/lock/lock.c):
#   1. slot_for_write() keeps primary LAST_LOCKER slots while an overflow chunk already has room.
#   2. settle_locked() promotes overflow entries into open primary slots (table_n < 64 after a concurrent rollback) even when all remaining primary slots are held.
#   3. Removing an overflow entry without promoting it never overwrites a live sibling (STAGED_INSERT) swapped into *e.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE TABLE ovf_t (id int PRIMARY KEY, v int) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO ovf_t SELECT g, g FROM generate_series(1, 24000) g;
	CREATE TABLE ovf_snap (n bigint);
}

teardown
{
	DROP TABLE ovf_t, ovf_snap;
}

session s1
step s1_lock		{ BEGIN; SELECT count(*) FROM (SELECT 1 FROM ovf_t WHERE id <= 19500 FOR UPDATE) s; }
step s1_lock_ovf	{ BEGIN; SELECT count(*) FROM (SELECT 1 FROM ovf_t WHERE id BETWEEN 20001 AND 22500 FOR UPDATE) s; }
step s1_commit		{ COMMIT; }
step s1_snap		{ INSERT INTO ovf_snap SELECT count(*) FILTER (WHERE xmax::text <> '0') FROM ovf_t WHERE id <= 19500; }
step s1_check		{ SELECT (SELECT n FROM ovf_snap) - count(*) FILTER (WHERE xmax::text <> '0') <= 32 AS xmax_preserved FROM ovf_t WHERE id <= 19500; }
step s1_stage		{
	BEGIN;
	INSERT INTO ovf_t VALUES (30001, 0);
	INSERT INTO ovf_t VALUES (30002, 0);
	INSERT INTO ovf_t VALUES (30003, 0);
	INSERT INTO ovf_t VALUES (30004, 0);
	INSERT INTO ovf_t VALUES (30005, 0);
	INSERT INTO ovf_t VALUES (30006, 0);
	INSERT INTO ovf_t VALUES (30007, 0);
	INSERT INTO ovf_t VALUES (30008, 0);
}
step s1_rollback	{ ROLLBACK; }

session s2
step s2_pin		{ BEGIN; SELECT count(*) FROM (SELECT 1 FROM ovf_t WHERE id BETWEEN 19501 AND 22500 FOR UPDATE) s; }
step s2_lock20k		{ BEGIN; SELECT count(*) FROM (SELECT 1 FROM ovf_t WHERE id <= 20000 FOR UPDATE) s; }
step s2_stage20		{ INSERT INTO ovf_t SELECT g, g FROM generate_series(30001, 30020) g; }
step s2_commit		{ COMMIT; }

session s3
step s3_lock		{ BEGIN; SELECT count(*) FROM (SELECT 1 FROM ovf_t WHERE id BETWEEN 22501 AND 23500 FOR UPDATE) s; }
step s3_lock2k		{ BEGIN; SELECT count(*) FROM (SELECT 1 FROM ovf_t WHERE id BETWEEN 20001 AND 22000 FOR UPDATE) s; }
step s3_ins_dup		{ INSERT INTO ovf_t VALUES (30001, 1); }
step s3_rollback	{ ROLLBACK; }
step s3_commit		{ COMMIT; }
step s3_check_promoted	{ SELECT count(*) FILTER (WHERE xmax::text <> '0') > 0 AS promoted_into_freed_slots FROM ovf_t WHERE id BETWEEN 20001 AND 22000; }

permutation s1_lock s2_pin s1_commit s1_snap s3_lock s1_check s3_rollback s1_check s2_commit
permutation s1_stage s2_lock20k s3_lock2k s1_rollback s3_commit s3_check_promoted s2_commit
permutation s2_lock20k s1_lock_ovf s2_stage20 s1_rollback s3_ins_dup s2_commit
