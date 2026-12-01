CREATE EXTENSION pg_sift;
SET client_min_messages = warning;

SELECT used_bytes AS baseline FROM sift.shared_memory_pools() WHERE pool = 'manifest' \gset

-- 40 rolled-back CREATE + INSERT + SELECT (20 sift_table, 20 sift_col)

SELECT 'BEGIN; CREATE TABLE items (k int, v int) USING sift_table; INSERT INTO items SELECT g, g FROM generate_series(1, 50) g; SELECT count(*) FROM items; ROLLBACK;'
FROM generate_series(1, 20) g \gexec

SELECT 'BEGIN; CREATE TABLE items (k int, v int); CREATE INDEX items_i ON items USING sift_col (k, v); INSERT INTO items SELECT g, g FROM generate_series(1, 50) g; SET LOCAL enable_seqscan = off; SELECT count(*) FROM items WHERE k > 0; ROLLBACK;'
FROM generate_series(1, 20) g \gexec

-- Subtransaction savepoint rollbacks
BEGIN;
SAVEPOINT s1;
CREATE TABLE items (k int, v int) USING sift_table;
INSERT INTO items SELECT g, g FROM generate_series(1, 50) g;
SELECT count(*) FROM items;
ROLLBACK TO SAVEPOINT s1;
SAVEPOINT s2;
CREATE TABLE events (k int, v int);
CREATE INDEX events_i ON events USING sift_col (k, v);
INSERT INTO events SELECT g, g FROM generate_series(1, 50) g;
SET LOCAL enable_seqscan = off;
SELECT count(*) FROM events WHERE k > 0;
ROLLBACK TO SAVEPOINT s2;
COMMIT;

-- 20 TRUNCATEs and REINDEX on sift_col
CREATE TABLE items (k int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX items_i ON items USING sift_col (k, v);
SELECT 'INSERT INTO items SELECT g, g FROM generate_series(1, 50) g; BEGIN; SET LOCAL enable_seqscan = off; SELECT count(*) FROM items WHERE k > 0; COMMIT; TRUNCATE items;'
FROM generate_series(1, 20) g \gexec
INSERT INTO items SELECT g, g FROM generate_series(1, 50) g;
BEGIN; SET LOCAL enable_seqscan = off; SELECT count(*) FROM items WHERE k > 0; COMMIT;
REINDEX INDEX items_i;
DROP TABLE items;

-- 10 DROP MATERIALIZED VIEW (sift_table and sift_col)
CREATE TABLE events (k int, v int);
INSERT INTO events SELECT g, g FROM generate_series(1, 50) g;
SELECT 'CREATE MATERIALIZED VIEW mv_items USING sift_table AS SELECT k, v FROM events; SELECT count(*) FROM mv_items; DROP MATERIALIZED VIEW mv_items;'
FROM generate_series(1, 10) g \gexec
CREATE MATERIALIZED VIEW mv_items AS SELECT k, v FROM events;
CREATE INDEX mv_items_i ON mv_items USING sift_col (k, v) WITH (track_changes = 'off');
BEGIN; SET LOCAL enable_seqscan = off; SELECT count(*) FROM mv_items WHERE k > 0; COMMIT;
DROP MATERIALIZED VIEW mv_items;
DROP TABLE events;

SELECT used_bytes - :baseline AS leaked_bytes, used_bytes = :baseline AS no_manifest_leak
FROM sift.shared_memory_pools()
WHERE pool = 'manifest';

DROP EXTENSION pg_sift;
