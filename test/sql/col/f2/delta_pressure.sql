CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned
\pset tuples_only on

CREATE TABLE samples(bucket int, id int, value int, k int, j int);
CREATE TABLE expected (LIKE samples);
CREATE INDEX samples_idx ON samples USING sift_col(bucket, id, value, k, j)
 WITH (key_order='bucket', track_changes='ctid', preagg='off');
SELECT sift._test_f2_split_many('samples_idx', 1, NULL, 4, 100);
INSERT INTO samples
 SELECT CASE WHEN i % 3004 < 4 THEN (i % 3004 + 1) * 100 ELSE 0 END,
        CASE WHEN i % 3004 < 4 THEN i / 3004 + 1 ELSE i / 3004 * 3000 + i % 3004 - 3 END, 0, i, i
 FROM generate_series(0, 9011) i;
INSERT INTO expected TABLE samples;
SELECT bool_and(sift._test_f2_slab_flush('samples_idx', part_id, key_lo)) FROM sift._test_f2_partitions('samples_idx') WHERE has_slab;
SELECT count(*) FILTER (WHERE nparts > 0 AND NOT has_slab) AS partitions FROM sift._test_f2_partitions('samples_idx');
CREATE VIEW publications AS SELECT backend_visits AS n FROM sift._test_phases()
 WHERE phase_id = 'col.stage.update' AND resource_id = 'flush_part.visits';
CREATE FUNCTION exact_rows() RETURNS boolean LANGUAGE sql AS $$
 SELECT NOT EXISTS ((TABLE samples EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE samples))
$$;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT n AS initial FROM publications \gset
BEGIN ISOLATION LEVEL SERIALIZABLE;
UPDATE samples SET value = CASE WHEN bucket = 0 THEN (id - 1) / 3000 + 1 ELSE id END;
SELECT 'pressure', n - :initial FROM publications;
COMMIT;
SELECT 'published', n - :initial FROM publications;
SELECT live_rows, dead_rows, dirty_rows FROM sift.status('samples_idx');
UPDATE expected SET value = CASE WHEN bucket = 0 THEN (id - 1) / 3000 + 1 ELSE id END;
RESET enable_indexscan;
RESET enable_bitmapscan;
SET enable_seqscan = off;
SELECT exact_rows();
BEGIN;
SAVEPOINT undo;
UPDATE samples SET value = value + 1 WHERE id <= 3000;
ROLLBACK TO undo;
SELECT exact_rows();
UPDATE samples SET value = -1 WHERE bucket > 0;
SELECT count(*) FROM samples WHERE value = -1;
ROLLBACK TO undo;
SELECT exact_rows();
COMMIT;
SELECT count(*) FROM sift.check('samples_idx'::regclass);
DROP VIEW publications;
DROP FUNCTION exact_rows();
DROP TABLE samples, expected;
DROP EXTENSION pg_sift_test, pg_sift;
