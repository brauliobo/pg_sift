-- Hybrid aggregate of a text match: the store builds its bridge through the scan sink, then folds the hits.
-- The sink and its argument stay one pair, so the fold callback receives the hybrid shell.
\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET effective_cache_size = '8kB';
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
SET sift.enable_agg = on;

CREATE TABLE events (id int PRIMARY KEY, parent_id int NOT NULL, kind text NOT NULL, deleted_at timestamptz, memo text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events
SELECT i, i % 11, CASE WHEN i % 3 = 0 THEN 'a' ELSE 'b' END,
       CASE WHEN i % 17 = 0 THEN '2024-01-01'::timestamptz END,
       CASE WHEN i % 5 = 0 THEN 'switch cable' ELSE 'relay' END
FROM generate_series(1, 30000) i;
CREATE INDEX events_col ON events USING sift_col (id, parent_id, kind, deleted_at);
CREATE INDEX events_memo ON events USING sift (memo);
VACUUM (FREEZE, ANALYZE) events;

EXPLAIN (COSTS OFF) SELECT kind, count(*) AS n FROM events WHERE memo @@> 'switch' AND parent_id = 7 AND deleted_at IS NULL GROUP BY 1 ORDER BY 1;
SELECT kind, count(*) AS n FROM events WHERE memo @@> 'switch' AND parent_id = 7 AND deleted_at IS NULL GROUP BY 1 ORDER BY 1;
SET sift.enable_agg = off;
SELECT kind, count(*) AS n FROM events WHERE memo @@> 'switch' AND parent_id = 7 AND deleted_at IS NULL GROUP BY 1 ORDER BY 1;

DROP TABLE events;
DROP EXTENSION pg_sift;
