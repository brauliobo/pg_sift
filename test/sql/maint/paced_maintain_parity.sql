-- A maintenance pass paced by sift.maintenance_wal_rate debits the WAL it writes on its way out, and the index and the table it maintains answer as the heap does after it.
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.maintenance_wal_rate = '1GB';

CREATE TABLE events_heap (id int, category int, score numeric);
INSERT INTO events_heap SELECT g, g % 7, (g * 13) % 101 FROM generate_series(1, 6000) g;
DELETE FROM events_heap WHERE id % 3 = 0;
UPDATE events_heap SET score = score + 1 WHERE id % 5 = 0;

CREATE TABLE events_idx (LIKE events_heap);
INSERT INTO events_idx SELECT g, g % 7, (g * 13) % 101 FROM generate_series(1, 6000) g;
SET client_min_messages = warning;
CREATE INDEX events_idx_i ON events_idx USING sift_col (category, id, score);
RESET client_min_messages;
DELETE FROM events_idx WHERE id % 3 = 0;
UPDATE events_idx SET score = score + 1 WHERE id % 5 = 0;

CREATE TABLE events_tbl (LIKE events_heap) USING sift_table;
INSERT INTO events_tbl SELECT g, g % 7, (g * 13) % 101 FROM generate_series(1, 6000) g;
DELETE FROM events_tbl WHERE id % 3 = 0;
UPDATE events_tbl SET score = score + 1 WHERE id % 5 = 0;

SELECT busy IS NOT NULL AS index_maintained FROM sift.maintain('events_idx_i');
SELECT busy IS NOT NULL AS table_maintained FROM sift.maintain('events_tbl');

SET enable_seqscan = off;
SELECT category, count(*), sum(score), min(id), max(id) FROM events_idx WHERE category IN (1, 4) GROUP BY category
EXCEPT
SELECT category, count(*), sum(score), min(id), max(id) FROM events_heap WHERE category IN (1, 4) GROUP BY category;
RESET enable_seqscan;
SELECT category, count(*), sum(score) FROM events_tbl GROUP BY category
EXCEPT
SELECT category, count(*), sum(score) FROM events_heap GROUP BY category;
SELECT (SELECT count(*) FROM events_tbl) = (SELECT count(*) FROM events_heap) AS same_rows;

DROP TABLE events_heap, events_idx, events_tbl;
RESET sift.maintenance_wal_rate;
