-- requires: build col
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;

-- Keyless sift_table: column-delta UPDATE (mid-statement work_mem flush), full-row UPDATE, and chunked DELETE.
CREATE TABLE upd_nokey (id int, grp int, pad text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO upd_nokey SELECT g, g % 64, repeat(md5(g::text), 12) FROM generate_series(1, 4096) g;
CREATE TEMP TABLE upd_nokey_heap USING heap AS TABLE upd_nokey;

SET work_mem = '64kB';
SET maintenance_work_mem = '4MB';
UPDATE upd_nokey SET grp = grp + 1;
UPDATE upd_nokey_heap SET grp = grp + 1;
UPDATE upd_nokey SET pad = pad || 'x' WHERE id % 8 = 0;
UPDATE upd_nokey_heap SET pad = pad || 'x' WHERE id % 8 = 0;
DELETE FROM upd_nokey WHERE id % 2 = 0;
DELETE FROM upd_nokey_heap WHERE id % 2 = 0;

-- Keyed sift_table: both non-key and key-column UPDATEs match heap.
CREATE TABLE upd_keyed (id int PRIMARY KEY, grp int, pad text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO upd_keyed SELECT g, g % 32, repeat(md5(g::text), 8) FROM generate_series(1, 2048) g;
CREATE TEMP TABLE upd_keyed_heap USING heap AS TABLE upd_keyed;

UPDATE upd_keyed SET grp = grp + 3;
UPDATE upd_keyed_heap SET grp = grp + 3;
UPDATE upd_keyed SET id = id + 10000 WHERE id <= 256;
UPDATE upd_keyed_heap SET id = id + 10000 WHERE id <= 256;
DELETE FROM upd_keyed WHERE id % 3 = 0;
DELETE FROM upd_keyed_heap WHERE id % 3 = 0;

\pset format unaligned
SELECT count(*) AS nokey_diffs FROM ((TABLE upd_nokey EXCEPT ALL TABLE upd_nokey_heap) UNION ALL (TABLE upd_nokey_heap EXCEPT ALL TABLE upd_nokey)) d;
SELECT count(*) AS keyed_diffs FROM ((TABLE upd_keyed EXCEPT ALL TABLE upd_keyed_heap) UNION ALL (TABLE upd_keyed_heap EXCEPT ALL TABLE upd_keyed)) d;

RESET work_mem;
RESET maintenance_work_mem;
DROP TABLE upd_nokey, upd_nokey_heap, upd_keyed, upd_keyed_heap;
DROP EXTENSION pg_sift CASCADE;
