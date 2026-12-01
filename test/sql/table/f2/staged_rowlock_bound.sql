-- Staged row-lock entries stay bounded (coalesced ranges + automatic flush cleanup) on large single-txn INSERT ... SELECT / UPDATE / ON CONFLICT with small work_mem.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '512kB';

CREATE TABLE items (k int PRIMARY KEY, v int, label text) USING sift_table WITH (autovacuum_enabled = false);
SELECT in_table AS base_in_table FROM sift._test_rowlock_stats() \gset

BEGIN;
INSERT INTO items SELECT g, g % 100, 'row_' || g FROM generate_series(1, 30000) g;
SELECT chunks = 0 AS no_chunks_out,
	in_chunks = 0 AS no_entries_in_chunks,
	(in_table - :base_in_table) <= 512 AS bounded_in_table
FROM sift._test_rowlock_stats();
COMMIT;

SELECT count(*) AS total_rows, min(k) AS min_k, max(k) AS max_k FROM items;
SELECT chunks = 0 AS clean_chunks, in_table <= :base_in_table AS clean_table FROM sift._test_rowlock_stats();

-- Bulk UPDATE on PK column (non-col-delta path) in one txn keeps staged entries bounded without overflow chunks.
BEGIN;
UPDATE items SET k = k + 100000 WHERE k <= 5000;
SELECT chunks = 0 AS upd_no_chunks, in_chunks = 0 AS upd_no_in_chunks FROM sift._test_rowlock_stats();
COMMIT;

-- ON CONFLICT DO NOTHING in one txn with large work_mem still caps staged rowlocks cleanly without overflow chunks.
SELECT in_table AS oc_base FROM sift._test_rowlock_stats() \gset
BEGIN;
SET LOCAL work_mem = '64MB';
INSERT INTO items SELECT g + 200000, g % 100, 'oc_' || g FROM generate_series(1, 20000) g ON CONFLICT (k) DO NOTHING;
SELECT chunks = 0 AS oc_no_chunks, in_chunks = 0 AS oc_no_in_chunks, (in_table - :oc_base) <= 4096 AS oc_bounded FROM sift._test_rowlock_stats();
COMMIT;

SELECT count(*) AS total_after, count(*) FILTER (WHERE k > 100000 AND k <= 105000) AS shifted, count(*) FILTER (WHERE k > 200000) AS oc_inserted FROM items;
SELECT count(*) AS bad FROM sift.check('items'::regclass);

DROP TABLE items;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
