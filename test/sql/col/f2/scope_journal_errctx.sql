-- Damage of the journal of a scope found while the scope index reads it (col/f1/conn/conn.c): the error is raised under the scope of the journal, nested in that of the scope index, so the
-- context names the journal first and the quarantine takes the journal out of service, not the healthy scope index that read it. REINDEX of the journal brings the summary back.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.on_corruption = quarantine;
SET sift.agg_force = on;

CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_scope SELECT m, 1 + (m * 31 + j * 13) % 40 FROM generate_series(1, 1500) m, generate_series(0, 5) j WHERE j < m % 7;
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, kind int NOT NULL, value_num int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + (i * 7919) % 1500, i % 7, i % 1000 FROM generate_series(1, 30000) i;
CREATE INDEX events_s ON events USING sift_col (id, dim_a_id, kind, value_num) WITH (scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)', track_changes = 'ctid');
-- pair edits after the build: the summary reads the journal of tenant_scope to know which keys changed
INSERT INTO tenant_scope SELECT m, 41 + m % 3 FROM generate_series(1, 300) m;
DELETE FROM tenant_scope WHERE dim_a_id BETWEEN 900 AND 960 AND tenant_id > 30;
SELECT c.oid::regclass AS journal FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_am am ON am.oid = c.relam
WHERE i.indrelid = 'tenant_scope'::regclass AND am.amname = 'sift_col' \gset
SELECT sift._test_f2_scope_current('events_s', 0) AS summary_current;

-- the SQLSTATE of the statement and the sift scopes of its context, innermost first
CREATE FUNCTION outcome(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	st text;
	ctx text;
BEGIN
	EXECUTE q;
	RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
	GET STACKED DIAGNOSTICS st = RETURNED_SQLSTATE, ctx = PG_EXCEPTION_CONTEXT;
	RETURN st || ': ' || (SELECT string_agg(l, ' < ' ORDER BY n) FROM regexp_split_to_table(ctx, E'\n') WITH ORDINALITY s(l, n) WHERE l LIKE 'sift %');
END $$;
\set scope_query 'SELECT s.tenant_id, count(*) FROM events e JOIN tenant_scope s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 35 GROUP BY 1'
CREATE TABLE answer AS :scope_query;

SELECT sift._test_poke(:'journal', (SELECT min(first_block) FROM sift.col_extents(:'journal') WHERE what = 'write buffer page'), 28, 65535, 2);
SELECT outcome(:'scope_query') AS reading_the_damaged_journal;
SELECT index FROM sift.quarantine ORDER BY index::text;
-- the scope index stays in service: its own reads answer from it
SELECT count(*) FILTER (WHERE index = 'events_s'::regclass) AS scope_index_listed FROM sift.quarantine;
SELECT outcome('SELECT count(*) FROM events WHERE kind = 3') AS scope_index_read, (SELECT count(*) FROM events WHERE kind = 3) AS kind_3;

REINDEX INDEX :journal;
SELECT count(*) AS listed_after_reindex FROM sift.quarantine;
VACUUM events;
SELECT sift._test_f2_scope_current('events_s', 0) AS summary_current, outcome(:'scope_query') AS after_reindex,
	   (SELECT count(*) FROM (:scope_query EXCEPT SELECT * FROM answer) d) AS rows_differ;

-- a damaged granule of a Format 2 sift_table read for a sift index (table/f2/slot.c decodes a column of a row after the fetch returned it): the context names the table innermost,
-- the index stays in service, and sift.check of the table reports the damage without taking anything out of service
CREATE TABLE notes (id int PRIMARY KEY, kind int NOT NULL, v int NOT NULL, note text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO notes SELECT i, i % 7, i % 1000, 'n' || i FROM generate_series(1, 30000) i;
VACUUM notes;
CREATE INDEX notes_b ON notes USING sift (note);
SELECT b AS note_block FROM generate_series(0, pg_relation_size('notes') / 8192 - 1) b WHERE (sift._test_page('notes', b)).type = 4 ORDER BY b OFFSET 1 LIMIT 1 \gset
SELECT count(sift._test_poke('notes', :note_block, o, 0, 8)) AS poked FROM generate_series(24, 8000, 8) o;
SELECT outcome($$ SELECT note FROM notes WHERE note @@> 'n5' $$) AS reading_the_damaged_table;
SELECT count(*) FILTER (WHERE index = 'notes_b'::regclass) AS bm25_index_listed FROM sift.quarantine;
SELECT index, problem FROM sift.check('notes', true);
SELECT count(*) FILTER (WHERE index IN ('notes'::regclass, 'notes_b'::regclass)) AS listed_after_check FROM sift.quarantine;

-- a scope of two paths reads the via relation's journal with the tags of the groups of the keys, filled at its first tagged record from the joined relation (col/scope/journal.c groups_fill):
-- damage the fill finds there (a b-tree page, by checksum or by structure) is not the journal's, so the context names the scope index alone and nothing leaves service
CREATE EXTENSION pg_buffercache;
CREATE TABLE grants (id serial PRIMARY KEY, tenant_id int NOT NULL, dim_a_id int, group_id int) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX grants_direct ON grants (dim_a_id, tenant_id);
CREATE UNIQUE INDEX grants_group ON grants (group_id, tenant_id);
CREATE TABLE memberships (id serial PRIMARY KEY, group_id int NOT NULL, dim_a_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX memberships_by_group ON memberships (group_id, dim_a_id);
CREATE TABLE hop_facts (id int PRIMARY KEY, dim_a_id int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO memberships (group_id, dim_a_id) SELECT 1 + (m - 1) / 10, m FROM generate_series(1, 60) m;
INSERT INTO grants (tenant_id, group_id) SELECT g, g FROM generate_series(1, 6) g;
INSERT INTO hop_facts SELECT i, 1 + (i * 7) % 60, i % 10 FROM generate_series(1, 3000) i;
CREATE INDEX hop_facts_s ON hop_facts USING sift_col (id, dim_a_id, amount)
	WITH (scope = 'tenant_id: dim_a_id -> grants(dim_a_id, tenant_id) | grants(group_id, tenant_id) via memberships(group_id, dim_a_id)');
VACUUM hop_facts;
SELECT sift._test_f2_scope_current('hop_facts_s', 0) AS summary_current;
INSERT INTO memberships (group_id, dim_a_id) VALUES (2, 45);
CHECKPOINT;
SELECT count(pg_buffercache_evict(bufferid)) > 0 AS evicted FROM pg_buffercache
WHERE relfilenode = pg_relation_filenode('grants_group') AND reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database());
SELECT lo_from_bytea(0, set_byte(set_byte(f, 8192 + 16, 0), 8192 + 17, 0)) AS lo FROM pg_read_binary_file(pg_relation_filepath('grants_group')) f \gset
SELECT lo_export(:lo, current_setting('data_directory') || '/' || pg_relation_filepath('grants_group')) AS leaf_damaged, lo_unlink(:lo) AS unlinked;
SELECT o ~ '^XX00[12]: ' AS damage, split_part(o, ': ', 2) AS reading_the_damaged_joined_relation
FROM outcome($$ SELECT count(*), sum(amount) FROM hop_facts f JOIN (SELECT dim_a_id AS member FROM grants WHERE tenant_id = 2 AND dim_a_id IS NOT NULL
	UNION SELECT m.dim_a_id FROM grants g JOIN memberships m ON m.group_id = g.group_id WHERE g.tenant_id = 2) o ON o.member = f.dim_a_id $$) o;
SELECT count(*) AS listed FROM sift.quarantine WHERE index::text ~ '^(hop_facts|memberships|grants)';

DROP TABLE events, tenant_scope, answer, notes, hop_facts, grants, memberships;
DROP FUNCTION outcome(text);
DROP EXTENSION pg_buffercache;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
