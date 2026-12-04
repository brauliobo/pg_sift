-- The rows of a Format 2 sift_table read through its lazy slot and copied by the executor, the wide values a column delta replaces, the rows of a virtual block
-- read as a page, and the dead rows of a rolled back insert (test/sql/table/f2/slot_wide_stage_safety.sql runs this with and without the backend cache).

-- the old rows an UPDATE and a DELETE publish, and the rows a hash join, a sort and a materialized nested loop copy from the slot
CREATE TABLE sw_pub (id int, v text) USING sift_table WITH (autovacuum_enabled = off);
ALTER TABLE sw_pub REPLICA IDENTITY FULL;
SET client_min_messages = error;
CREATE PUBLICATION sw_pub_p FOR TABLE sw_pub;
SET client_min_messages = warning;
INSERT INTO sw_pub SELECT g, repeat(chr(97 + g % 26), 40 + g % 7) FROM generate_series(1, 400) g;
WITH u AS (UPDATE sw_pub SET v = v || 'u' WHERE id % 3 = 0 RETURNING id, v) SELECT count(*) AS updated, sum(length(v)) AS len FROM u;
WITH d AS (DELETE FROM sw_pub WHERE id % 5 = 0 RETURNING id, v) SELECT count(*) AS deleted, sum(length(v)) AS len FROM d;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SELECT count(*) AS joined, sum(length(a.v) + length(b.v)) AS len FROM sw_pub a JOIN sw_pub b USING (id);
RESET enable_nestloop;
SELECT id, v FROM sw_pub ORDER BY v DESC, id LIMIT 3;
SET enable_hashjoin = off;
SET enable_material = on;
SELECT count(*) AS nested, sum(length(b.v)) AS len FROM sw_pub a JOIN sw_pub b ON b.id = a.id + 1 WHERE a.id <= 40;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_material;
-- the rows a sort over a sequential scan copies, inserted into another sift_table
CREATE TABLE sw_copy (id int, v text) USING sift_table WITH (autovacuum_enabled = off);
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
INSERT INTO sw_copy SELECT id, v FROM sw_pub ORDER BY id;
RESET random_page_cost;
RESET seq_page_cost;
SELECT count(*) AS copied, bool_and(c.v = p.v) AS same FROM sw_copy c JOIN sw_pub p USING (id);
DROP TABLE sw_copy;
DROP PUBLICATION sw_pub_p;
DROP TABLE sw_pub;

-- a column added with a default by reference over rows written to a part with a row pack: they read the default by index, locked, updated, in a conflict of an insert, and into the slot of
-- another kind a cascaded delete of a repeatable read transaction checks them in
CREATE TABLE sw_parent (id int PRIMARY KEY);
INSERT INTO sw_parent VALUES (1), (2);
CREATE TABLE sw_miss (id int UNIQUE, n int, p int REFERENCES sw_parent ON DELETE CASCADE) USING sift_table WITH (autovacuum_enabled = off);
CREATE FUNCTION sw_pack_policy(int) RETURNS int LANGUAGE C AS 'pg_sift', 'sift_test_f2_row_pack_policy';
SELECT sw_pack_policy(100000) = 40 AS pack_forced;
INSERT INTO sw_miss SELECT g, g, 1 + (g > 4800)::int FROM generate_series(1, 5000) g;
SELECT sw_pack_policy(40) = 100000 AS pack_restored;
DROP FUNCTION sw_pack_policy(int);
SELECT sift.table_maintain('sw_miss') IS NOT NULL AS maintained;
ALTER TABLE sw_miss ADD COLUMN v text DEFAULT repeat('a', 64);
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT id, length(v) AS len FROM sw_miss WHERE id IN (7, 4096);
RESET enable_bitmapscan;
RESET enable_seqscan;
BEGIN ISOLATION LEVEL REPEATABLE READ;
DELETE FROM sw_parent WHERE id = 2;
SELECT count(*) AS cascaded FROM sw_miss WHERE p = 2;
COMMIT;
SELECT count(*) AS locked, sum(length(v)) AS len FROM (SELECT id, v FROM sw_miss WHERE id <= 50 FOR UPDATE) l;
WITH u AS (UPDATE sw_miss SET n = n + 1 WHERE id % 4 = 0 RETURNING v) SELECT count(*) AS updated, bool_and(v = repeat('a', 64)) AS same FROM u;
WITH i AS (INSERT INTO sw_miss AS m SELECT g, 0, 1, 'new' FROM generate_series(4790, 4810) g ON CONFLICT (id) DO UPDATE SET n = m.n + length(m.v) RETURNING m.id, m.n, m.v)
SELECT count(*) AS upserted, sum(n) AS n, count(*) FILTER (WHERE v = 'new') AS inserted FROM i;
SELECT count(*) AS rows, count(*) FILTER (WHERE v = repeat('a', 64)) AS defaults FROM sw_miss;
DROP TABLE sw_miss;
DROP TABLE sw_parent;

-- a wide value kept in its reference (it compresses) and one in pages of its own, written to a part, then replaced by a small value and reclaimed
CREATE TABLE sw_wide (id int, v text) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO sw_wide VALUES (1, repeat('x', 16384)), (2, (SELECT string_agg(md5(g::text), '') FROM generate_series(1, 400) g)), (3, 'small');
SELECT busy FROM sift.maintain('sw_wide');
SELECT id, length(v) AS len FROM sw_wide ORDER BY id;
UPDATE sw_wide SET v = 'small' WHERE id IN (1, 2);
SELECT busy FROM sift.maintain('sw_wide');
VACUUM sw_wide;
SELECT busy FROM sift.maintain('sw_wide');
SELECT id, v FROM sw_wide ORDER BY id;
SELECT count(*) AS findings FROM sift.check('sw_wide', false, 100);
DROP TABLE sw_wide;

-- the 291 rows of virtual block 0, written to a part and all updated: read by page through a bitmap and a sample
CREATE TABLE sw_page (id int, tag int, v text) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO sw_page SELECT g, g % 7, 'v' || g FROM generate_series(1, 291) g;
CREATE INDEX ON sw_page (tag);
SELECT busy FROM sift.maintain('sw_page');
SELECT count(*) FILTER (WHERE (ctid::text::point)[0] = 0) AS block0 FROM sw_page;
UPDATE sw_page SET v = v || 'u';
SET enable_seqscan = off;
SET enable_indexscan = off;
SET work_mem = '64kB';
SELECT count(*) AS bitmap_rows, count(*) FILTER (WHERE v LIKE '%u') AS updated FROM sw_page WHERE tag IN (1, 2, 3);
RESET work_mem;
RESET enable_indexscan;
RESET enable_seqscan;
SET sift.enable_agg = off;
SELECT count(*) AS sampled, count(*) FILTER (WHERE v LIKE '%u') AS updated FROM sw_page TABLESAMPLE SYSTEM (100);
RESET sift.enable_agg;
DROP TABLE sw_page;

-- the rows of a rolled back insert that reached the table are dead to ANALYZE
CREATE TABLE sw_abort (id int, v text) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO sw_abort SELECT g, 'kept' FROM generate_series(1, 100) g;
BEGIN;
INSERT INTO sw_abort SELECT g, 'gone' FROM generate_series(101, 5100) g;
SELECT count(*) AS seen_in_xact FROM sw_abort;
ROLLBACK;
SELECT pg_stat_force_next_flush();
SELECT 1 AS flushed;
ANALYZE sw_abort;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT n_live_tup, n_dead_tup >= 4000 AS aborted_dead FROM pg_stat_user_tables WHERE relid = 'sw_abort'::regclass;
SELECT count(*) AS rows FROM sw_abort;
DROP TABLE sw_abort;
