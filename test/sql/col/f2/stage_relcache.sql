-- An insert builds the staged key from the cached column state. A server built with assertions
-- can drop that cache at every catalog read (debug_discard_caches). The insert must fetch the
-- state after sift_stage_get, which may flush and reload the entry.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE TABLE sr (id int PRIMARY KEY, k int, v int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO sr SELECT g, g, g, 'x' FROM generate_series(1, 40) g;
CREATE INDEX sr_idx ON sr USING sift_col (id, k, v, pad) WITH (track_changes = 'ctid', key_order = 'k');
SELECT coalesce((SELECT max_val::int > 0 FROM pg_settings WHERE name = 'debug_discard_caches'), false) AS discard \gset
\if :discard
SET debug_discard_caches = 1;
\endif
BEGIN;
INSERT INTO sr VALUES (41, 41, 41, 'a');
INSERT INTO sr VALUES (1, 1, 11, 'b') ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v;
COMMIT;
SELECT count(*) AS rows, sum(v) AS vals FROM sr;
SELECT sift.col_verify('sr_idx', true);
DROP TABLE sr;
DROP EXTENSION pg_sift;
