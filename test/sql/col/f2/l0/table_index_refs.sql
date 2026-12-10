-- A sift_col index on a sift_table keeps its rows. Virtual addresses are not heap tids: a small batch must not become a heap-reference slab, or a scan of four or more
-- virtual blocks reads them as pages of the heap and a same-transaction maintain records cmin 0.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE items (id int, n int) USING sift_table WITH (autovacuum_enabled = false);
CREATE INDEX items_col ON items USING sift_col (id, n) WITH (track_changes = off);

INSERT INTO items SELECT i, i FROM generate_series(1, 300) i;
INSERT INTO items SELECT i, i FROM generate_series(301, 600) i;
INSERT INTO items SELECT i, i FROM generate_series(601, 900) i;
INSERT INTO items SELECT i, i FROM generate_series(901, 1200) i;
INSERT INTO items SELECT i, i FROM generate_series(1201, 1500) i;

SET enable_seqscan = off;
SELECT count(*) = 1500 AND sum(n) = 1125750 AS indexed_rows FROM items WHERE id > 0;

BEGIN;
DECLARE c CURSOR FOR SELECT count(*)::bigint AS n, sum(n)::bigint AS s FROM items WHERE id > 0;
INSERT INTO items SELECT i, i FROM generate_series(1501, 1800) i;
SELECT sift.col_maintain('items_col') IS NOT NULL AS maintained;
FETCH 1 FROM c \gset
SELECT :n::bigint = 1500 AND :s::bigint = 1125750 AS cursor_unchanged;
COMMIT;

SELECT count(*) = 1800 AND sum(n) = 1125750 + (1501 + 1800) * 300 / 2 AS rows_after FROM items WHERE id > 0;
RESET enable_seqscan;

DROP TABLE items;
DROP EXTENSION pg_sift;
