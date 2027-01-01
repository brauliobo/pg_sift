# A transaction gives its rows to a hot partition in several batches. When the partition is split or its slab is written between two of them, or
# the statement is cancelled or times out there in a savepoint that is rolled back, only the rows that are left are written again: none twice.
# requires: tam gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	CREATE FUNCTION hbo_pad(i int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT string_agg(md5((i * 1000 + g)::text), '') FROM generate_series(1, 90) g $$;
	CREATE TABLE hbo (id int PRIMARY KEY, pad text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO hbo VALUES (1, 'seed');
	SELECT sift._test_f2_l0_hot_promote('hbo', false) AS hot;
	CREATE TABLE hbh (id int, pad text) WITH (autovacuum_enabled = false);
	INSERT INTO hbh VALUES (1, 'seed');
	CREATE INDEX hbh_idx ON hbh USING sift_col (id, pad) WITH (key_order = 'id');
	SELECT sift._test_f2_l0_hot_promote('hbh_idx', false) AS hot;
}

teardown
{
	DROP TABLE hbo, hbh;
	DROP FUNCTION hbo_pad(int);
}

session g
step glock	{ SELECT pg_advisory_lock(9200 + sift._test_phase('SIFT_F2_GATE_L0_SHARD')); }
step gunlock	{ SELECT pg_advisory_unlock(9200 + sift._test_phase('SIFT_F2_GATE_L0_SHARD')); }

session w
setup		{ SET sift.async_maintenance = off; SET sift.test_phase_gate = 9200; SET sift.test_dsm_fail = 'l0_shard_wait_next'; }
step wrows
{
	BEGIN;
	INSERT INTO hbo VALUES (10, hbo_pad(10));
	INSERT INTO hbo VALUES (11, hbo_pad(11));
	INSERT INTO hbo VALUES (12, hbo_pad(12));
	INSERT INTO hbo VALUES (13, hbo_pad(13));
	INSERT INTO hbo VALUES (14, hbo_pad(14));
	SAVEPOINT s;
}
step hrows
{
	BEGIN;
	INSERT INTO hbh VALUES (10, hbo_pad(10));
	INSERT INTO hbh VALUES (11, hbo_pad(11));
	INSERT INTO hbh VALUES (12, hbo_pad(12));
	INSERT INTO hbh VALUES (13, hbo_pad(13));
	INSERT INTO hbh VALUES (14, hbo_pad(14));
	INSERT INTO hbh VALUES (15, hbo_pad(15));
}
step wread		{ SET LOCAL enable_seqscan = off; SELECT id FROM hbo WHERE id = 12; }
step wtimeout	{ SET LOCAL enable_seqscan = off; SET LOCAL statement_timeout = '500ms'; SELECT id FROM hbo WHERE id = 12; }
step wback		{ ROLLBACK TO s; }
step wcommit	{ COMMIT; }

session m
setup		{ SET sift.async_maintenance = off; }
step mflush	{ SELECT sift._test_f2_slab_flush('hbh_idx', 1, NULL) AS flushed; }
step msplit	{ SELECT sift._test_f2_split('hbh_idx', 1, NULL, 14) > 0 AS split; }
step mparts	{ SELECT key_lo, key_hi, total_rows, has_slab FROM sift._test_f2_partitions('hbh_idx') ORDER BY key_lo NULLS FIRST; }
step mcancel	{ SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'isolation/core/f2_hot_batches_once/w'; }

session r
step rseq	{ BEGIN; SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = off; SELECT count(id) AS stored, count(DISTINCT id) AS ids FROM hbo; COMMIT; }
step rcount	{ SELECT count(*) FROM hbo; }
step rkey	{ BEGIN; SET LOCAL enable_seqscan = off; SELECT id, (SELECT count(id) FROM hbo h WHERE h.id = i.id) AS found FROM unnest(ARRAY[1, 10, 11, 12, 13, 14]) i (id) ORDER BY id; COMMIT; }
step hseq	{ BEGIN; SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = off; SELECT count(id) AS stored FROM hbh; COMMIT; }
step hkey	{ BEGIN; SET LOCAL enable_seqscan = off; SELECT id, length(pad) FROM hbh WHERE id > 0 ORDER BY id; SELECT count(*) FROM hbh WHERE id > 0; COMMIT; }
step hmore	{ INSERT INTO hbh VALUES (9, 'later'); }
step hcheck	{ SELECT problem, detail FROM sift.check('hbh_idx', true); }
step rcheck	{ SELECT count(*) AS problems FROM sift.check('hbo', true); }

permutation glock hrows wcommit mflush mparts gunlock mparts hseq hkey hcheck
permutation glock hrows wcommit mflush msplit mparts gunlock mparts hseq hkey hcheck hmore hkey hcheck
permutation glock wrows wread mcancel wback gunlock wcommit rseq rcount rkey rcheck
permutation glock wrows wtimeout wback gunlock wcommit rseq rcount rkey rcheck
