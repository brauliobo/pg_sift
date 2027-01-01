-- A read of a tracked index asks whether it may leave the heap out, and that looks the row key of the index up in the catalogs. A server built with assertions can drop the cached column state at every catalog
-- read (debug_discard_caches), as an invalidation from another session may. The answer must not be read from the dropped state.
CREATE EXTENSION pg_sift;
-- Format 1: the tombstone log of track_changes is Format 1.
SET sift.test_create_format1 = on;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE rk (id int PRIMARY KEY, g int NOT NULL, v int) WITH (autovacuum_enabled = false);
INSERT INTO rk SELECT i, i % 3, i FROM generate_series(1, 20000) i;
CREATE INDEX rk_c ON rk USING sift_col (id, g, v) WITH (track_changes = 'id');
VACUUM (FREEZE, ANALYZE) rk;
DELETE FROM rk WHERE id % 1000 = 0;
EXPLAIN (COSTS OFF) SELECT g, count(*), sum(v) FROM rk GROUP BY g ORDER BY g;
SELECT coalesce((SELECT max_val::int > 0 FROM pg_settings WHERE name = 'debug_discard_caches'), false) AS discard \gset
\if :discard
SET debug_discard_caches = 1;
\endif
SELECT g, count(*), sum(v) FROM rk GROUP BY g ORDER BY g;
RESET debug_discard_caches;
SET sift.enable_agg = off;
SELECT g, count(*), sum(v) FROM rk GROUP BY g ORDER BY g;
DROP TABLE rk;
DROP EXTENSION pg_sift;
