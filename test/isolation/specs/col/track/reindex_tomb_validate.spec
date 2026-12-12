# REINDEX CONCURRENTLY of a Format 1 sift_col index with track_changes must not send tombstone TIDs to PostgreSQL's validation callback (validate_index_callback):
# a row updated after the initial build scan and before indisready=true is absent from the new index, and a concurrent transaction that then updates that row
# (superseding its address into the new index's tombstone log), flushes held tombstones (e.g. via a DELETE trigger), and rolls back leaves that live TID in the
# tombstone log alone. Handing tombstone TIDs to the validation callback makes validate_index_heapscan believe the row is already indexed and skip it permanently.
# requires: col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = on;
	CREATE TABLE iso_rtv (id int PRIMARY KEY, g int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
	INSERT INTO iso_rtv VALUES (1, 1, 10), (2, 1, 20), (3, 1, 30);
	CREATE INDEX iso_rtv_x ON iso_rtv USING sift_col (id, g, v) WITH (key_cut = 'id');
}

setup
{
	VACUUM (FREEZE, ANALYZE) iso_rtv;
}

teardown
{
	DROP TABLE iso_rtv;
}

session gate
step glock	{ SELECT pg_advisory_lock(7900 + sift._test_phase('SIFT_TEST_PHASE_COL_TAIL')), pg_advisory_lock(7910); }
step gunlock1	{ SELECT pg_advisory_unlock(7900 + sift._test_phase('SIFT_TEST_PHASE_COL_TAIL')); }
step gunlock2	{ SELECT pg_advisory_unlock(7910); }

session reindex
setup		{ SET sift.test_create_format1 = on; SET sift.test_phase_gate = 7900; SET sift.test_bulkdelete_gate = 7910; SET client_min_messages = warning; }
step rconc	{ REINDEX INDEX CONCURRENTLY iso_rtv_x; }

session writer
step wupd	{ UPDATE iso_rtv SET v = 110 WHERE id = 1; }
step wrb	{ BEGIN; UPDATE iso_rtv SET v = 210 WHERE id = 1; DELETE FROM iso_rtv WHERE id = 2; ROLLBACK; }

session check
setup		{ SET max_parallel_workers_per_gather = 0; }
step cheap	{ SET LOCAL sift.enable_agg = off; SELECT count(*), sum(v) FROM iso_rtv; }
step cfree	{ SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL sift.enable_agg = on; SET LOCAL sift.test_no_heapfree = off; SELECT count(*), sum(v) FROM iso_rtv; }
step cchecked	{ SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL sift.enable_agg = on; SET LOCAL sift.test_no_heapfree = on; SELECT count(*), sum(v) FROM iso_rtv; }
step cverify	{ SELECT sift.col_verify('iso_rtv_x', true); }

permutation glock rconc wupd gunlock1 wrb gunlock2 cheap cfree cchecked cverify
