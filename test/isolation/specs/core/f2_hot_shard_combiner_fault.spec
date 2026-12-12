# R9: 2-round hot-shard combiner fault on rotate_slab after Round-1 commit (0 duplicate TIDs, 0 wide-blob double-free)
# and copy-on-write col_delta directory abort safety.
# requires: tam gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;

	CREATE FUNCTION r9_uncomp(i int, n int) RETURNS text LANGUAGE sql IMMUTABLE AS
	$$ SELECT string_agg(md5((i * 1000 + g)::text), '') FROM generate_series(1, n) g $$;

	CREATE TABLE r9_hot (id int PRIMARY KEY, pad text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO r9_hot VALUES (1, 'seed');
	SELECT sift._test_f2_l0_hot_promote('r9_hot', false) AS hot;
}

# Three separate transactions each write ~2550B to shard 0 (~7650/8112B used), leaving ~460B free on shard 0 tail.
setup
{
	SET LOCAL sift.test_dsm_fail = 'l0_shard_0';
	INSERT INTO r9_hot VALUES (2, r9_uncomp(2, 78));
}

setup
{
	SET LOCAL sift.test_dsm_fail = 'l0_shard_0';
	INSERT INTO r9_hot VALUES (3, r9_uncomp(3, 78));
}

setup
{
	SET LOCAL sift.test_dsm_fail = 'l0_shard_0';
	INSERT INTO r9_hot VALUES (4, r9_uncomp(4, 78));
}

setup
{
	CREATE TABLE r9_cd (id int PRIMARY KEY, a int, b int, c int, d int, e int, f int, g int, h int, pad text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO r9_cd SELECT i, i, 0, 0, i, i, i, i, i, 'r' || i FROM generate_series(1, 2000) i;
	SELECT busy FROM sift.table_maintain('r9_cd');
	-- Distinct 1600B strings across 25 rows (~40KB = 5 col_delta pages) promote the chain to SIFT_PT_COL_DELTA_DIR.
	UPDATE r9_cd SET b = 1, pad = r9_uncomp(id, 50) WHERE id BETWEEN 1 AND 25;
}

teardown
{
	DROP TABLE r9_hot, r9_cd;
	DROP FUNCTION r9_uncomp(int, int);
}

session s0
setup	{ SET sift.test_create_format1 = off; }
step s0lock		{ SELECT pg_advisory_lock(9100 + sift._test_phase('SIFT_F2_GATE_L0_SHARD')); }
step s0unlock	{ SELECT pg_advisory_unlock(9100 + sift._test_phase('SIFT_F2_GATE_L0_SHARD')); }
step s0verify	{
	SELECT count(*) AS total_rows, count(DISTINCT id) AS distinct_ids,
	       bool_and(pad = CASE WHEN id = 1 THEN 'seed'
	                           WHEN id IN (2, 3, 4) THEN r9_uncomp(id, 78)
	                           WHEN id = 102 THEN r9_uncomp(102, 513)
	                           WHEN id = 103 THEN r9_uncomp(103, 60)
	                           ELSE 'UNEXPECTED' END) AS payloads_ok
	FROM r9_hot;
	SELECT count(*) AS hot_clean_before_vac FROM sift.check('r9_hot', true);
}
step s0vac		{ VACUUM r9_hot; }
step s0vaccheck	{ SELECT count(*) AS hot_clean_after_vac FROM sift.check('r9_hot', true); }
step s0cd		{
	SELECT count(*) AS cd_clean_after_abort FROM sift.check('r9_cd', true);
	UPDATE r9_cd SET b = 6, pad = r9_uncomp(id + 2000, 50) WHERE id BETWEEN 36 AND 45;
	UPDATE r9_cd SET b = 7 WHERE id = 36;
	SELECT count(*) FILTER (WHERE b = 99) AS aborted_seen,
	       count(*) FILTER (WHERE b = 6) AS recovered_6,
	       count(*) FILTER (WHERE b = 7) AS recovered_7
	FROM r9_cd;
	SELECT count(*) AS cd_clean_after_recovery FROM sift.check('r9_cd', true);
}

session s1
setup	{ SET sift.test_create_format1 = off; SET sift.test_phase_gate = 9100; }
step s1lead		{
	SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_wait_leader,l0_shard_gather_2,l0_shard_rotate';
	INSERT INTO r9_hot VALUES (101, r9_uncomp(101, 513));
}
step s1cdabort	{
	BEGIN;
	SET LOCAL sift.test_dsm_fail = 'col_delta_dir_commit';
	UPDATE r9_cd SET b = 99, pad = r9_uncomp(id + 1000, 50) WHERE id BETWEEN 26 AND 35;
	COMMIT;
}

session s2
setup	{ SET sift.test_create_format1 = off; SET sift.test_phase_gate = 9100; }
step s2follow1	{
	SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_wait_follower';
	INSERT INTO r9_hot VALUES (102, r9_uncomp(102, 513));
}

session s3
setup	{ SET sift.test_create_format1 = off; SET sift.test_phase_gate = 9100; }
step s3follow2	{
	SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_wait_follower_2';
	INSERT INTO r9_hot VALUES (103, r9_uncomp(103, 60));
}

permutation s0lock s1lead s2follow1 s3follow2 s0unlock s0verify s0vac s0vaccheck s1cdabort s0cd
