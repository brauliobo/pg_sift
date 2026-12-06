-- A Format 1 child whose parent table no longer has a Format 1 index that tracks the key, only a Format 2 one: sift.workers and sift.col_connections list the indexes and say the
-- connection has no parent, rather than stopping at the mismatch. REINDEX of the child builds it in Format 2, which the Format 2 parent serves.
CREATE EXTENSION pg_sift_test CASCADE;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
CREATE TABLE parents (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO parents SELECT i, 'p' || i FROM generate_series(1, 100) i;
CREATE TABLE facts (id int PRIMARY KEY, parent_id int NOT NULL REFERENCES parents, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + i % 100, i FROM generate_series(1, 5000) i;

SET sift.test_create_format1 = on;
CREATE INDEX parents_f1 ON parents USING sift_col (id, label) WITH (track_changes = 'auto');
CREATE INDEX facts_f1 ON facts USING sift_col (id, parent_id, v) WITH (connect = 'auto');
SET sift.test_create_format1 = off;
CREATE INDEX parents_f2 ON parents USING sift_col (id, label) WITH (track_changes = 'auto');
ALTER INDEX parents_f1 SET (track_changes = 'off');

SELECT index, segments > 0 AS has_segments, error_code FROM sift.workers WHERE "table" IN ('parents'::regclass, 'facts'::regclass) ORDER BY index::text;
SELECT child, ordinal, parent IS NULL AS no_parent, declaration, fill FROM sift.col_connections WHERE child = 'facts_f1'::regclass;
SELECT sift.col_maintenance_due('facts_f1') AS due;

REINDEX INDEX facts_f1;
SELECT child, parent, fill FROM sift.col_connections WHERE child = 'facts_f1'::regclass;

DROP TABLE facts, parents;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
