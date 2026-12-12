\pset format unaligned
CREATE EXTENSION pg_sift_test;
SET maintenance_work_mem = '32MB';
SET max_parallel_maintenance_workers = 2;
CREATE TABLE run_docs (id int, body text) WITH (parallel_workers = 2);
INSERT INTO run_docs
SELECT i, CASE WHEN i % 2 = 0 THEN 'a' ELSE 'z' END || lpad(i::text, 5, '0') || ' middle'
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) run_docs;

SET sift.test_limits = 'run_resident_bytes=0';
SET sift.test_run_docs = 512;
SET sift.test_range_bytes = 256;
SET sift.test_merge_fanin = 7;
SET sift.test_par_workers = 0;
SET sift.test_range_pieces = 0;
CREATE INDEX run_idx ON run_docs USING sift (body);
SELECT current_setting('sift.test_par_workers')::int = 2 AS parallel,
       current_setting('sift.test_range_pieces')::int > 1 AS split;
WITH want AS (
    SELECT unnest(string_to_array(body, ' ')) AS term, ctid AS tid, 1 AS tf, 2 AS dl FROM run_docs
), got AS (
    SELECT term, tid, tf, dl FROM sift._test_postings('run_idx')
)
SELECT count(*) AS differences FROM (
    (TABLE want EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE want)
) d;
SET enable_seqscan = off;
SELECT count(*) AS shared_hits FROM run_docs WHERE body @@> 'middle';
SELECT array_agg(id ORDER BY id) AS edges FROM run_docs WHERE body @@> 'a00002 OR a02048 OR z00001 OR z02047';
SELECT count(*) AS errors FROM sift.check('run_idx', true);

DROP TABLE run_docs;
DROP EXTENSION pg_sift_test;
