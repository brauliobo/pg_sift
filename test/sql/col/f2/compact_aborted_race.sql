-- A compaction reads its inputs while a delete of their rows was rolled back, and a delete of the same rows commits before the compaction publishes: the outputs hold those rows alive
-- (the aborted deleter deletes nothing), so the delete made meanwhile goes into the vectors of the outputs, both for parts joined as they are and for parts merged row by row. No row
-- comes back: an index scan returns the heap's rows less the deleted ones.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.enable_agg = off;
\set VERBOSITY terse

CREATE FUNCTION idx_rows(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_indexonlyscan = off;
	EXECUTE q INTO n;
	RETURN n;
END $$;

CREATE TABLE cj (id bigint, tenant int, v int);
CREATE INDEX cj_i ON cj USING sift_col (id, tenant, v) WITH (key_order = 'id');
CREATE TABLE cm (id bigint, tenant int, v int);
CREATE INDEX cm_i ON cm USING sift_col (id, tenant, v) WITH (key_order = 'tenant');
INSERT INTO cj SELECT i, i % 17, i % 100 FROM generate_series(1, 6000) i;
INSERT INTO cj SELECT i, i % 17, i % 100 FROM generate_series(6001, 12000) i;
INSERT INTO cj SELECT i, i % 17, i % 100 FROM generate_series(12001, 18000) i;
INSERT INTO cm SELECT i, i % 17, i % 100 FROM generate_series(1, 6000) i;
INSERT INTO cm SELECT i, i % 17, i % 100 FROM generate_series(6001, 12000) i;
INSERT INTO cm SELECT i, i % 17, i % 100 FROM generate_series(12001, 18000) i;

SELECT sift._test_f2_compact_racing('cj_i', 1, NULL, (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('cj_i', 1, NULL)), 25, true) AS joined_done;
SELECT count(*) AS parts, sum(nrows) AS nrows, sum(ndead) AS ndead FROM sift._test_f2_parts('cj_i', 1, NULL);
SELECT idx_rows('SELECT count(*) FROM cj WHERE id >= 0') AS index_rows_joined, (SELECT count(*) FROM cj) - 25 AS heap_rows_less_deleted;
SELECT sift._test_f2_check_keys('cj_i') ~ ' exact$' AS keys_exact_joined;

SELECT sift._test_f2_compact_racing('cm_i', 1, NULL, (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('cm_i', 1, NULL)), 40, true) AS merged_done;
SELECT count(*) AS parts, sum(nrows) AS nrows, sum(ndead) AS ndead FROM sift._test_f2_parts('cm_i', 1, NULL);
SELECT idx_rows('SELECT count(*) FROM cm WHERE id >= 0') AS index_rows_merged, (SELECT count(*) FROM cm) - 40 AS heap_rows_less_deleted;
SELECT sift._test_f2_check_keys('cm_i') ~ ' exact$' AS keys_exact_merged;

-- A deleter that is a normal transaction (this one, which commits with the compaction) rather than a settled one: parts joined while this transaction deletes other rows of them through
-- the table, and parts dense in deletes rewritten rather than joined, by the participants of a VACUUM (PARALLEL 2) where workers are free
CREATE TABLE cn (id bigint, tenant int, v int);
CREATE INDEX cn_i ON cn USING sift_col (id, tenant, v) WITH (key_order = 'id');
INSERT INTO cn SELECT i, i % 17, i % 100 FROM generate_series(1, 6000) i;
INSERT INTO cn SELECT i, i % 17, i % 100 FROM generate_series(6001, 12000) i;
INSERT INTO cn SELECT i, i % 17, i % 100 FROM generate_series(12001, 18000) i;
BEGIN;
DELETE FROM cn WHERE id BETWEEN 6001 AND 6010;
SELECT sift._test_f2_compact_racing('cn_i', 1, NULL, (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('cn_i', 1, NULL)), 25, true, true, 0) AS joined_xid_done;
COMMIT;
SELECT count(*) AS parts, sum(nrows) AS nrows, sum(ndead) AS ndead FROM sift._test_f2_parts('cn_i', 1, NULL);
SELECT idx_rows('SELECT count(*) FROM cn WHERE id >= 0') AS index_rows_joined_xid, (SELECT count(*) FROM cn) - 25 AS heap_rows_less_deleted;

CREATE TABLE cp (id bigint, tenant int, v int);
CREATE INDEX cp_i ON cp USING sift_col (id, tenant, v) WITH (key_order = 'id');
INSERT INTO cp SELECT i, i % 17, i % 100 FROM generate_series(1, 6000) i;
INSERT INTO cp SELECT i, i % 17, i % 100 FROM generate_series(6001, 12000) i;
INSERT INTO cp SELECT i, i % 17, i % 100 FROM generate_series(12001, 18000) i;
INSERT INTO cp SELECT i, i % 17, i % 100 FROM generate_series(18001, 24000) i;
INSERT INTO cp SELECT i, i % 17, i % 100 FROM generate_series(24001, 30000) i;
DELETE FROM cp WHERE id > 6000 AND id % 5 = 0;
SELECT sift._test_f2_compact_racing('cp_i', 1, NULL, (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('cp_i', 1, NULL)), 40, true, true, 2) AS parallel_done;
SELECT sum(nrows) AS nrows, sum(ndead) AS ndead FROM sift._test_f2_parts('cp_i', 1, NULL);
SELECT idx_rows('SELECT count(*) FROM cp WHERE id >= 0') AS index_rows_parallel, (SELECT count(*) FROM cp) - 40 AS heap_rows_less_deleted;

-- The deleted rows are the first of the first part: the same rows through the index and through a sequential scan that leaves them out
SELECT idx_rows('SELECT sum(id) FROM cj WHERE id >= 0') = (SELECT sum(id) FROM cj WHERE id > 25) AS joined_rows_are_seqscan_rows;
SELECT count(*) AS problems FROM sift.check('cj_i', false);
SELECT count(*) AS problems FROM sift.check('cm_i', false);
SELECT idx_rows('SELECT sum(id) FROM cn WHERE id >= 0') = (SELECT sum(id) FROM cn WHERE id > 25) AS joined_xid_rows_are_seqscan_rows;
SELECT idx_rows('SELECT sum(id) FROM cp WHERE id >= 0') = (SELECT sum(id) FROM cp WHERE id > 40) AS parallel_rows_are_seqscan_rows;
SELECT count(*) AS problems FROM sift.check('cn_i', false);
SELECT count(*) AS problems FROM sift.check('cp_i', false);

DROP TABLE cj, cm, cn, cp;
DROP FUNCTION idx_rows(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
