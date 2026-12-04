-- The leaves of the write buffer lookups (col/f1/wbuf/lookup.c) of a temporary table's index built again in its truncated file (ON COMMIT DELETE ROWS, a
-- TRUNCATE in the transaction that made the table): the buffer comes back with the same generation and its records at the same places, and a lookup by a key
-- reads the records the file holds now, not a leaf of the earlier contents that has read up to where the new ones end.
-- Format 1: the write buffer is a Format 1 structure.
SET sift.test_create_format1 = on;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.enable_col_scan = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

CREATE TEMP TABLE l_d (id int, k int) ON COMMIT DELETE ROWS;
CREATE INDEX l_d_ix ON l_d USING sift_col (id sift.col_int4_ops, k sift.col_int4_ops);
EXPLAIN (COSTS OFF) SELECT id FROM l_d WHERE k = 3;
BEGIN;
INSERT INTO l_d SELECT g, g % 10 FROM generate_series(1, 200) g;
SELECT count(*), sum(id) FROM l_d WHERE k = 3;
COMMIT;
BEGIN;
INSERT INTO l_d SELECT g, g % 10 + 100 FROM generate_series(1, 200) g;
SELECT count(*), sum(id) FROM l_d WHERE k = 103;
SELECT count(*) FROM l_d WHERE k = 3;
COMMIT;

BEGIN;
CREATE TEMP TABLE l_n (id int, k int) ON COMMIT DROP;
CREATE INDEX l_n_ix ON l_n USING sift_col (id sift.col_int4_ops, k sift.col_int4_ops);
INSERT INTO l_n SELECT g, g % 10 FROM generate_series(1, 200) g;
SELECT count(*), sum(id) FROM l_n WHERE k = 3;
TRUNCATE l_n;
INSERT INTO l_n SELECT g, g % 10 + 100 FROM generate_series(1, 200) g;
SELECT count(*), sum(id) FROM l_n WHERE k = 103;
SELECT count(*) FROM l_n WHERE k = 3;
COMMIT;
DROP TABLE l_d;
