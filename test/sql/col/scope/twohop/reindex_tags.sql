-- A REINDEX of a journal index of a scope of two paths writes the journal anew (plain: a new file; CONCURRENTLY: the index that replaces it). Its records keep the tag of the column the scope
-- reads them by, so that a read of one key is not charged for the edits of the pairs of others: three hundred of them (more than a read patches) leave the key's summary Current. Table-driven:
-- each state (they accumulate) is one edit, then the read of key 1 against the join (sift.enable_agg off). Counts only, no timings.
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE links (id serial PRIMARY KEY, k int NOT NULL, member_id int, group_id int, meta int NOT NULL DEFAULT 0) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX links_direct ON links (member_id, k);
CREATE UNIQUE INDEX links_group ON links (group_id, k);
CREATE TABLE via (id serial PRIMARY KEY, g int NOT NULL, member_id int NOT NULL, meta int NOT NULL DEFAULT 0) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX via_by_group ON via (g, member_id);
CREATE TABLE facts (id int PRIMARY KEY, member_id int, amount int) WITH (autovacuum_enabled = false);
-- groups 1..6 of ten members each; key k has group k, key 1 member 55 directly as well
INSERT INTO via (g, member_id) SELECT 1 + (m - 1) / 10, m FROM generate_series(1, 60) m;
INSERT INTO links (k, group_id) SELECT g, g FROM generate_series(1, 6) g;
INSERT INTO links (k, member_id) VALUES (1, 55);
INSERT INTO facts SELECT i, 1 + (i * 7) % 60, i % 10 FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) facts, links, via;
-- a journal index is a Format 1 sift_col (col/scope/guard.c): the testing library builds one, and rebuilds it, as the CREATE INDEX of a scope does
SET sift.test_create_format1 = on;
CREATE INDEX links_by_member ON links USING sift_col (member_id, k) WITH (track_changes = 'ctid');
CREATE INDEX links_by_group ON links USING sift_col (group_id, k) WITH (track_changes = 'ctid');
CREATE INDEX via_by_member ON via USING sift_col (member_id, g) WITH (track_changes = 'ctid');
SET sift.test_create_format1 = off;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, amount)
	WITH (scope = 'k: member_id -> links(member_id, k) | links(group_id, k) via via(g, member_id)');
VACUUM (FREEZE, ANALYZE) facts;

-- the read of key 1: the rows against the join's, and its Summary Coverage ('-': none, the join answers)
CREATE FUNCTION read_key(OUT same boolean, OUT cube text) LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT count(*), sum(amount) FROM facts f WHERE f.member_id IN (SELECT member_id FROM links WHERE k = 1 AND member_id IS NOT NULL '
		'UNION SELECT v.member_id FROM links l JOIN via v ON v.g = l.group_id WHERE l.k = 1)';
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT json_agg(t)::text FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT json_agg(t)::text FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
	cube := coalesce(jsonb_path_query_first(p, '$.**."Summary Coverage"') #>> '{}', '-');
END $$;

-- a state's edits are statements of their own (REINDEX CONCURRENTLY and VACUUM refuse a transaction block): a REINDEX is followed by the refresh of the summary its new journal asks for (a
-- concurrently built journal vouches after the next VACUUM)
CREATE TABLE states (n int, label text, edits text[]);
INSERT INTO states VALUES
	(1, 'clean', '{}'),
	(2, 'REINDEX TABLE via', ARRAY['SET sift.test_create_format1 = on', 'REINDEX TABLE via', 'SET sift.test_create_format1 = off', 'SELECT sift.col_maintain(''facts_col'') IS NOT NULL AS refreshed']),
	(3, '300 members added to group 6', ARRAY['INSERT INTO via (g, member_id) SELECT 6, 1000 + i FROM generate_series(1, 300) i']),
	(4, 'REINDEX TABLE CONCURRENTLY links', ARRAY['SET sift.test_create_format1 = on', 'REINDEX TABLE CONCURRENTLY links', 'SET sift.test_create_format1 = off', 'VACUUM links',
		'SELECT sift.col_maintain(''facts_col'') IS NOT NULL AS refreshed']),
	(5, '300 members linked to key 6', ARRAY['INSERT INTO links (k, member_id) SELECT 6, 2000 + i FROM generate_series(1, 300) i']),
	(6, 'refresh', ARRAY['SELECT sift.col_maintain(''facts_col'') IS NOT NULL AS refreshed']),
	(7, 'a member of group 1 moved to group 6', ARRAY['UPDATE via SET g = 6 WHERE member_id = 3']);
SELECT c FROM states, LATERAL unnest(format('SELECT %s AS n, %L AS state', n, label) || edits || 'SELECT * FROM read_key()'::text) WITH ORDINALITY u(c, o) ORDER BY n, o \gexec

-- the tag comes from the catalogs alone: the REINDEX of a journal locks no scope index that reads it nor its table, and passes over a scope index that is not valid (a failed concurrent build)
CREATE INDEX facts_sib ON facts USING sift_col (id, member_id) WITH (scope = 'k: member_id -> links(member_id, k) | links(group_id, k) via via(g, member_id)');
UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'facts_sib'::regclass;
BEGIN;
SET LOCAL sift.test_create_format1 = on;
REINDEX TABLE via;
REINDEX TABLE links;
SELECT count(*) AS scope_locks FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'relation' AND relation IN ('facts'::regclass, 'facts_col'::regclass, 'facts_sib'::regclass);
COMMIT;
SELECT sift.col_maintain('facts_col') IS NOT NULL AS refreshed;
INSERT INTO via (g, member_id) SELECT 6, 3000 + i FROM generate_series(1, 300) i;
INSERT INTO links (k, member_id) SELECT 6, 4000 + i FROM generate_series(1, 300) i;
SELECT 'after REINDEX beside an invalid scope index' AS state, * FROM read_key();

SELECT sift.col_verify('facts_col', true);
DROP TABLE states;
DROP FUNCTION read_key();
DROP TABLE facts, links, via;
DROP EXTENSION pg_sift_test;
