-- A rolling move from Format 1 to Format 2 (docs/COL-CONNECT.md): the parent table has an older Format 1 sift_col index and a newer Format 2 one that tracks the key. A connection picks the
-- parent of the child's format, a Format 2 one over a Format 1 one when the child's format is not chosen yet, and never one quarantined. sift.col_connections lists what serves now.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
CREATE TABLE parents (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO parents SELECT i, 'p' || i FROM generate_series(1, 200) i;
CREATE TABLE facts (id int PRIMARY KEY, parent_id int NOT NULL REFERENCES parents, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + i % 200, i FROM generate_series(1, 2000) i;
SET sift.test_create_format1 = on;
CREATE INDEX parents_f1 ON parents USING sift_col (id, label) WITH (track_changes = 'id');
SET sift.test_create_format1 = off;
CREATE INDEX parents_f2 ON parents USING sift_col (id, label) WITH (track_changes = 'auto');
CREATE VIEW conns AS SELECT child, ordinal, parent, declaration, automatic, stamp FROM sift.col_connections WHERE child::text LIKE 'facts\_%' ORDER BY child::text, ordinal;
CREATE VIEW majors AS SELECT relname, (SELECT major FROM sift.index_format(oid)) FROM pg_class WHERE relam = (SELECT oid FROM pg_am WHERE amname = 'sift_col') AND (relname LIKE 'parents_f%' OR relname LIKE 'facts_%') ORDER BY relname;

-- a Format 2 child, by its foreign key and by name: the Format 2 parent, which gets the key from the connection
CREATE INDEX facts_auto ON facts USING sift_col (id, parent_id, v) WITH (connect = 'auto');
CREATE INDEX facts_named ON facts USING sift_col (id, parent_id, v) WITH (connect = 'off');
ALTER INDEX facts_named SET (connect = 'parent_id -> parents(id)');
SELECT regexp_replace(c, '^track_changes=', '') AS parent_f2_tracks FROM pg_class, unnest(reloptions) c WHERE relname = 'parents_f2' AND c LIKE 'track_changes=%';
-- a Format 1 child: the Format 1 parent
SET sift.test_create_format1 = on;
CREATE INDEX facts_f1 ON facts USING sift_col (id, parent_id, v) WITH (connect = 'parent_id -> parents(id)');
SET sift.test_create_format1 = off;
SELECT * FROM majors;
SELECT * FROM conns;
SELECT c.relname AS child, p.relname AS depends_on FROM pg_depend d JOIN pg_class c ON c.oid = d.objid JOIN pg_class p ON p.oid = d.refobjid
WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass AND c.relname LIKE 'facts_%' AND p.relname LIKE 'parents_%' ORDER BY 1, 2;

-- a child whose format is not chosen yet builds in Format 2 when a Format 2 parent serves
CREATE INDEX facts_default ON facts USING sift_col (id, parent_id, v) WITH (connect = 'parent_id -> parents(id)');
SELECT * FROM majors WHERE relname = 'facts_default';

-- reads through the connections answer like the heap
INSERT INTO parents VALUES (201, 'new');
INSERT INTO facts VALUES (2001, 201, 1);
SET sift.agg_force = on;
SELECT count(*), sum(v) FROM facts f JOIN parents p ON p.id = f.parent_id WHERE p.label = 'new';
RESET sift.agg_force;

-- the Format 2 parent is damaged and quarantined: no parent serves the Format 2 children (the Format 1 one is not of their format), the Format 1 child keeps its own
SET sift.on_corruption = quarantine;
SELECT sift._test_poke('parents_f2', first_block, 8176, 9, 2) IS NOT NULL AS poked FROM (SELECT min(first_block) AS first_block FROM sift.col_extents('parents_f2') WHERE what IN ('segment extent', 'part')) s;
SET enable_seqscan = off;
SET sift.agg_force = on;
SELECT sift_helpers.statement_outcome($q$ SELECT count(*) FROM parents WHERE label = 'p7' $q$, ': ') <> 'ok' AS detected;
RESET sift.agg_force;
RESET enable_seqscan;
SELECT count(*) AS listed FROM sift._quarantine() WHERE index = 'parents_f2'::regclass;
SELECT child, parent FROM conns;
REINDEX INDEX parents_f2;
SELECT child, parent FROM conns;

-- the other order of the oids, the Format 2 parent first, and a sibling whose block 0 is damaged: each child gets the parent of its format, the damaged index is passed over, not quarantined
CREATE TABLE parents2 (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO parents2 SELECT i, 'p' || i FROM generate_series(1, 100) i;
CREATE INDEX parents2_bad ON parents2 USING sift_col (id, label) WITH (track_changes = 'id');
CREATE INDEX parents2_f2 ON parents2 USING sift_col (id, label) WITH (track_changes = 'id');
SET sift.test_create_format1 = on;
CREATE INDEX parents2_f1 ON parents2 USING sift_col (id, label) WITH (track_changes = 'id');
SET sift.test_create_format1 = off;
CREATE TABLE facts2 (id int PRIMARY KEY, parent_id int NOT NULL REFERENCES parents2, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts2 SELECT i, 1 + i % 100, i FROM generate_series(1, 500) i;
SELECT sift._test_poke('parents2_bad', 0, 24, 0, 4) IS NOT NULL AS poked;
CREATE INDEX facts2_f2 ON facts2 USING sift_col (id, parent_id, v) WITH (connect = 'auto');
SET sift.test_create_format1 = on;
CREATE INDEX facts2_f1 ON facts2 USING sift_col (id, parent_id, v) WITH (connect = 'parent_id -> parents2(id)');
SET sift.test_create_format1 = off;
SELECT child, parent, stamp FROM sift.col_connections WHERE child::text LIKE 'facts2%' ORDER BY child::text;
SELECT count(*) AS quarantined FROM sift._quarantine();

-- a sibling that serves no connection with a checksum that fails in block 0 (its magic intact) is passed over by its catalog entry: CREATE INDEX, ALTER INDEX and sift.col_connections
-- connect to the parent that serves, and nothing is quarantined
CREATE TABLE parents3 (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO parents3 SELECT i, 'p' || i FROM generate_series(1, 100) i;
CREATE INDEX parents3_crc ON parents3 USING sift_col (id, label) WITH (track_changes = 'off');
CREATE INDEX parents3_ok ON parents3 USING sift_col (id, label) WITH (track_changes = 'id');
CREATE TABLE facts3 (id int PRIMARY KEY, parent_id int NOT NULL REFERENCES parents3, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts3 SELECT i, 1 + i % 100, i FROM generate_series(1, 500) i;
SELECT sift._test_poke('parents3_crc', 0, 64, 12345, 4) IS NOT NULL AS poked;
CREATE INDEX facts3_named ON facts3 USING sift_col (id, parent_id, v) WITH (connect = 'off');
ALTER INDEX facts3_named SET (connect = 'parent_id -> parents3(id)');
CREATE INDEX facts3_auto ON facts3 USING sift_col (id, parent_id, v) WITH (connect = 'auto');
SELECT child, parent, stamp FROM sift.col_connections WHERE child::text LIKE 'facts3%' ORDER BY child::text;
SELECT count(*) AS quarantined FROM sift._quarantine();

-- a connected child whose block 0 is damaged: the listing and the fill of its connections answer, the state of its journal says the damage; none of them quarantines it
SELECT sift._test_poke('facts3_auto', 0, 64, 12345, 4) IS NOT NULL AS poked;
SELECT child, parent, stamp FROM sift.col_connections WHERE child::text LIKE 'facts3%' ORDER BY child::text;
SELECT * FROM sift.col_connection_fill('facts3_auto');
SELECT sift_helpers.statement_outcome($q$ SELECT sift.col_connection_state('facts3_auto') $q$, ': ') AS state;
SELECT lineage IS NOT NULL AS has_lineage, records, stamp FROM sift.col_connection_state('parents3_ok');
SELECT sift._test_poke('facts3_auto', 0, 24, 0, 4) IS NOT NULL AS poked;
SELECT * FROM sift.col_connection_fill('facts3_auto');
SELECT * FROM sift.col_connection_state('facts3_auto');
SELECT count(*) AS quarantined FROM sift._quarantine();

DROP VIEW conns, majors;
DROP TABLE facts, parents, facts2, parents2, facts3, parents3;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
