-- Verify VACUUM and sift.maintain() relocate tail segments into <16-block free
-- runs when interior free space reaches >= 20% of the index file.
\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

-- Case 1: VACUUM rewrites the single segment at the tail above a <16-block hole
-- and immediately relocates + truncates it.
CREATE TABLE facts (
  id bigint PRIMARY KEY,
  k1 int NOT NULL,
  c1 text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT g, g % 10, 'tok_' || (g % 2800) || ' ' || 'term_' || ((g * 13) % 2800)
FROM generate_series(1, 4000) g;

CREATE INDEX idx_bm25 ON facts USING sift (c1);

DELETE FROM facts WHERE id <= 1500;
VACUUM facts;

SELECT status FROM sift.maintain('idx_bm25');

SELECT count(*) = 0 AS check_ok FROM sift.check('idx_bm25', true);
SELECT sift.verify('idx_bm25', true) IS NOT NULL AS verify_ok;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_scan = on;
SET LOCAL enable_seqscan = off;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT id FROM facts WHERE c1 @@ 'tok_100';

SET LOCAL sift.enable_scan = off;
SET LOCAL enable_seqscan = on;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT id FROM facts WHERE c1 @@ 'tok_100';

SELECT count(*) AS diff_cnt FROM (
  (SELECT id FROM res_on EXCEPT ALL SELECT id FROM res_off)
  UNION ALL
  (SELECT id FROM res_off EXCEPT ALL SELECT id FROM res_on)
) d;
COMMIT;

SELECT st.free_bytes * 100 <= st.size_bytes * 20 AS free_below_20pct,
       sp.relation_blocks < 20 AS shrank
FROM sift.status('idx_bm25') st
CROSS JOIN sift.space('idx_bm25') sp;

-- Case 2: When VACUUM defers truncation, explicit sift.maintain() still
-- relocates the tail segment into the <16-block hole.
DROP INDEX idx_bm25;
TRUNCATE facts;
INSERT INTO facts
SELECT g, g % 10, 'tok_' || (g % 2800) || ' ' || 'term_' || ((g * 13) % 2800)
FROM generate_series(1, 4000) g;

CREATE INDEX idx_bm25 ON facts USING sift (c1) WITH (vacuum_truncate = false);
DELETE FROM facts WHERE id <= 1500;
VACUUM facts;
ALTER INDEX idx_bm25 RESET (vacuum_truncate);

CREATE TEMP TABLE pre_maint AS
SELECT st.size_bytes, st.free_bytes, sp.relation_blocks, sp.largest_free_extent
FROM sift.status('idx_bm25') st
CROSS JOIN sift.space('idx_bm25') sp;

SELECT status FROM sift.maintain('idx_bm25');

SELECT pre.largest_free_extent < 16 AS small_hole,
       pre.free_bytes * 100 > pre.size_bytes * 20 AS pre_bloated,
       post.size_bytes < pre.size_bytes AS size_shrank,
       post.free_bytes * 100 <= post.size_bytes * 20 AS post_below_20pct
FROM pre_maint pre
CROSS JOIN sift.status('idx_bm25') post;

SELECT count(*) = 0 AS check_ok FROM sift.check('idx_bm25', true);

DROP TABLE facts;
DROP EXTENSION pg_sift;
