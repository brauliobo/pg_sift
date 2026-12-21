-- Verify explicit sift.maintain() on a BM25 index relocates live tail segments
-- to reclaim interior reusable space left after a deferred VACUUM shrink.
\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE facts (
  id bigint NOT NULL,
  entity_id int NOT NULL,
  ts date NOT NULL,
  body text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT g,
       (g % 80) + 1,
       DATE '2024-01-01' + (g % 365),
       'tok' || (g % 40) || ' grp' || (g % 200) || ' common word' || (g % 15) || ' u' || g
FROM generate_series(1, 30000) g;

VACUUM facts;

CREATE INDEX bm25_idx ON facts USING sift (body)
  WITH (build_segments = 6, vacuum_truncate = false);

DELETE FROM facts WHERE id <= 24000;
INSERT INTO facts
SELECT 30000 + g,
       (g % 80) + 1,
       DATE '2024-01-01' + (g % 365),
       'tok' || (g % 40) || ' grp' || (g % 200) || ' common fresh' || (g % 15) || ' u' || (30000 + g)
FROM generate_series(1, 3000) g;

VACUUM facts;
ALTER INDEX bm25_idx RESET (vacuum_truncate);

SELECT txid_current() > 0 AS xid1;
SELECT txid_current() > 0 AS xid2;

CREATE TEMP TABLE pre_maint AS
SELECT s.size_bytes, s.free_bytes, s.reusable_bytes, sp.pending_blocks, s.shrink_blocked_by
FROM sift.status('bm25_idx') s
CROSS JOIN sift.space('bm25_idx') sp;

SELECT status FROM sift.maintain('bm25_idx');

CREATE TEMP TABLE post_maint AS
SELECT s.size_bytes, s.free_bytes, s.reusable_bytes, sp.pending_blocks, s.shrink_blocked_by
FROM sift.status('bm25_idx') s
CROSS JOIN sift.space('bm25_idx') sp;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_scan = on;
SET LOCAL enable_seqscan = off;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT id FROM facts WHERE body @@> 'common';

SET LOCAL sift.enable_scan = off;
SET LOCAL enable_seqscan = on;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT id FROM facts WHERE body @@> 'common';

SELECT count(*) AS diff_cnt FROM (
  (SELECT id FROM res_on EXCEPT ALL SELECT id FROM res_off)
  UNION ALL
  (SELECT id FROM res_off EXCEPT ALL SELECT id FROM res_on)
) d;
COMMIT;

SELECT pre.reusable_bytes * 100 >= pre.size_bytes * 30 AS pre_has_reusable,
       post.size_bytes < pre.size_bytes AS size_shrank,
       post.free_bytes * 100 < post.size_bytes * 25 AS free_below_25pct,
       post.shrink_blocked_by IS NULL AS unblocked
FROM pre_maint pre
CROSS JOIN post_maint post;

DROP TABLE facts;
DROP EXTENSION pg_sift;
