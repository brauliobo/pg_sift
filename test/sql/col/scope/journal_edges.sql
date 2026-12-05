-- The dependency of a scope index on the journal index of its scope is the scope's (col/scope/decl.c): a change of the connections of the index keeps it, and the journal the scope made goes
-- with the last index that depends on it, not with the first one dropped (col/scope/make.c).
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
CREATE TABLE parents (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO parents SELECT i, 'p' || i FROM generate_series(1, 100) i;
CREATE INDEX parents_sift ON parents USING sift_col (id, label) WITH (track_changes = 'id');
CREATE TABLE pairs (member_id int NOT NULL, scope_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX pairs_uq ON pairs (member_id, scope_id);
INSERT INTO pairs SELECT i, i % 5 FROM generate_series(1, 100) i;
CREATE TABLE facts (id int PRIMARY KEY, member_id int NOT NULL, parent_id int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts_s ON facts USING sift_col (id, member_id, parent_id, val) WITH (scope = 'scope_id: member_id -> pairs(member_id, scope_id)', connect = 'off');
CREATE VIEW edges AS SELECT c.relname AS index, p.relname AS depends_on, coalesce(obj_description(p.oid, 'pg_class') LIKE 'Journal of the pairs of %', false) AS journal FROM pg_depend d
	JOIN pg_class c ON c.oid = d.objid JOIN pg_class p ON p.oid = d.refobjid
WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass AND d.deptype = 'n' AND c.relname LIKE 'facts_%' AND p.relkind = 'i' ORDER BY 1, 2;
CREATE VIEW journals AS SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'pairs'::regclass AND c.relam = (SELECT oid FROM pg_am WHERE amname = 'sift_col');
SELECT index, journal FROM edges WHERE depends_on <> 'pairs_uq';

-- connecting and disconnecting the index leaves the edge to the journal (an empty index: one of format major 1 with data keeps its connections until REINDEX)
ALTER INDEX facts_s SET (connect = 'parent_id -> parents(id)');
SELECT index, depends_on = 'parents_sift' AS parent, journal FROM edges WHERE depends_on <> 'pairs_uq';
ALTER INDEX facts_s SET (connect = 'off');
SELECT index, journal FROM edges WHERE depends_on <> 'pairs_uq';
INSERT INTO facts SELECT i, 1 + i % 100, 1 + i % 100, i FROM generate_series(1, 1000) i;
REINDEX INDEX facts_s;
SELECT index, journal FROM edges WHERE depends_on <> 'pairs_uq';

-- two scope indexes share the journal: DROP INDEX of an unrelated index or of one of them keeps it, of the last drops it
CREATE INDEX facts_plain ON facts USING sift_col (id, val) WITH (connect = 'off');
CREATE INDEX facts_s2 ON facts USING sift_col (id, member_id, parent_id, val) WITH (scope = 'scope_id: member_id -> pairs(member_id, scope_id)', connect = 'parent_id -> parents(id)');
SELECT index, journal FROM edges WHERE depends_on NOT IN ('pairs_uq', 'parents_sift');
DROP INDEX facts_plain;
SELECT * FROM journals;
DROP INDEX facts_s;
SELECT * FROM journals;
SELECT index, journal FROM edges WHERE depends_on NOT IN ('pairs_uq', 'parents_sift');
DROP INDEX facts_s2;
SELECT * FROM journals;

-- a parent of format major 2 back on track_changes = 'auto' is no journal: connect = 'off' removes its edge and keeps the journal's, scope = 'off' removes the journal's and keeps its
SET sift.test_create_format1 = off;
CREATE TABLE parents_a (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
CREATE INDEX parents_a_sift ON parents_a USING sift_col (id, label) WITH (track_changes = 'id');
CREATE TABLE facts_a (id int PRIMARY KEY, member_id int NOT NULL, parent_id int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts_a_s ON facts_a USING sift_col (id, member_id, parent_id, val) WITH (scope = 'scope_id: member_id -> pairs(member_id, scope_id)', connect = 'parent_id -> parents_a(id)');
RESET sift.test_create_format1;
ALTER INDEX parents_a_sift RESET (track_changes);
ALTER INDEX facts_a_s SET (connect = 'off');
SELECT * FROM edges WHERE index = 'facts_a_s';
ALTER INDEX facts_a_s SET (connect = 'parent_id -> parents_a(id)');
ALTER INDEX facts_a_s SET (scope = 'off');
SELECT * FROM edges WHERE index = 'facts_a_s';
DROP TABLE facts_a, parents_a;

-- a quarantined journal tagged by the scope key is passed over for a journal in service that is not tagged yet: the new scope index takes that one
CREATE TABLE pairs2 (member_id int NOT NULL, scope_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX pairs2_uq ON pairs2 (member_id, scope_id);
INSERT INTO pairs2 SELECT i, i % 5 FROM generate_series(1, 100) i;
CREATE INDEX facts_q1 ON facts USING sift_col (id, member_id, val) WITH (scope = 'scope_id: member_id -> pairs2(member_id, scope_id)', connect = 'off');
SET sift.test_create_format1 = on;
CREATE INDEX pairs2_spare ON pairs2 USING sift_col (member_id, scope_id) WITH (track_changes = 'ctid');
RESET sift.test_create_format1;
SET sift.on_corruption = quarantine;
SELECT sift_helpers.statement_outcome($q$ SELECT sift._test_raise_extending('pairs2_member_id_scope_id_sift_journal', 'index') $q$, ': ') <> 'ok' AS raised;
SELECT q.index::regclass AS quarantined FROM sift._quarantine() q;
CREATE INDEX facts_q2 ON facts USING sift_col (id, member_id, val) WITH (scope = 'scope_id: member_id -> pairs2(member_id, scope_id)', connect = 'off');
SELECT * FROM edges WHERE index LIKE 'facts_q%';
RESET sift.on_corruption;

DROP VIEW edges, journals;
DROP TABLE facts, pairs, parents, pairs2;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
