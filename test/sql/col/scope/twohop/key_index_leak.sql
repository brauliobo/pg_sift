-- The btrees a scope of two paths probes by key when its declared btrees are not led by the key: a covering btree found after a narrower one (in oid order) is taken and every other
-- btree opened on the way is closed (no "resource was not closed" WARNING at the end of the transaction or of a savepoint), and a btree that differs from the declared one only by
-- leaving out the rows with a NULL in a column the read takes (key, member or group) holds the same pairs. A one-row edit of each relation is then read with the changes.
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
\ir test/common/sql/col/scope/base.sql

CREATE TABLE links (id int PRIMARY KEY, k int NOT NULL, m int, g int, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX links_direct ON links (m, k) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX links_group ON links (g, k) WHERE deleted_at IS NULL;
CREATE TABLE members (id serial PRIMARY KEY, g int NOT NULL, m int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_active ON members (g, m) WHERE deleted_at IS NULL;
CREATE INDEX links_by_member ON links USING sift_col (m, k) WITH (track_changes = 'ctid');
CREATE INDEX links_by_group ON links USING sift_col (g, k) WITH (track_changes = 'ctid');
CREATE INDEX members_by_member ON members USING sift_col (m, g) WITH (track_changes = 'ctid');
-- led by the key: a narrow one first (lower oid), then the ones that hold the member or the group, those of the member without the rows of a NULL member
CREATE INDEX links_key ON links (k) WHERE deleted_at IS NULL;
CREATE INDEX links_key_group ON links (k, g) WHERE deleted_at IS NULL;
CREATE INDEX links_key_member ON links (k) INCLUDE (m) WHERE deleted_at IS NULL AND m IS NOT NULL;
CREATE TABLE facts (id int PRIMARY KEY, m int, ts timestamptz, val int) WITH (autovacuum_enabled = false);

INSERT INTO members (g, m, deleted_at) SELECT 1 + m % 6, m, CASE WHEN m % 11 = 0 THEN now() END FROM generate_series(1, 58) m;
INSERT INTO members (g, m) SELECT 1 + (m + 2) % 6, m FROM generate_series(5, 58, 5) m;
INSERT INTO links VALUES (1, 1, 5, NULL, NULL), (2, 1, 17, NULL, NULL), (3, 1, NULL, 6, NULL), (4, 1, NULL, 2, NULL), (5, 2, NULL, 3, NULL), (6, 2, 8, NULL, now()),
	(7, 3, 1, NULL, NULL), (8, 3, 2, NULL, NULL), (9, 3, NULL, 4, now()), (10, 4, NULL, 5, NULL), (11, 5, 40, 5, NULL);
INSERT INTO facts SELECT i, CASE WHEN i % 17 = 0 THEN NULL ELSE 1 + (i * 7) % 60 END, timestamptz '2026-01-01' + i * interval '9 minutes', i % 10 FROM generate_series(1, 3000) i;
CREATE VIEW pair_oracle AS
	SELECT m, k FROM links WHERE deleted_at IS NULL AND m IS NOT NULL
	UNION
	SELECT s.m, l.k FROM links l JOIN members s ON s.g = l.g WHERE l.deleted_at IS NULL AND s.deleted_at IS NULL;

CREATE INDEX facts_col ON facts USING sift_col (id, m, ts, val)
	WITH (scope = 'k: m -> links(m, k) | links(g, k) via members(g, m)');
REINDEX INDEX facts_col;
VACUUM (FREEZE, ANALYZE) facts;
VACUUM (ANALYZE) links, members;

-- the members of a key and the facts of each key, as the join gives them, and which btrees the reads probed
CREATE FUNCTION check_keys() RETURNS TABLE (k int, same boolean, route text, coverage text) LANGUAGE sql AS $$
	SELECT k, r.same, r.route, r.cube FROM generate_series(1, 5) k,
		scope_read(format('SELECT count(*), sum(val) FROM facts f WHERE f.m IN (SELECT m FROM pair_oracle WHERE k = %s)', k)) r ORDER BY k
$$;
CREATE FUNCTION members_of(key int) RETURNS boolean LANGUAGE sql AS $$
	SELECT array_agg(m ORDER BY m) IS NOT DISTINCT FROM (SELECT array_agg(DISTINCT m ORDER BY m) FROM pair_oracle WHERE k = key)
	FROM (SELECT DISTINCT m FROM facts f WHERE sift.in_scope('facts_col'::regclass, 'k', f.m, key::int8)) x
$$;

SET client_min_messages = notice;
BEGIN;
SAVEPOINT s;
SELECT * FROM check_keys();
RELEASE SAVEPOINT s;
COMMIT;

-- a one-row edit of each relation, each read in a transaction and a savepoint
UPDATE members SET g = 3 WHERE m = 7 AND deleted_at IS NULL;
BEGIN;
SAVEPOINT s;
SELECT * FROM check_keys();
SELECT c.relname, pg_stat_get_xact_numscans(c.oid) > 0 AS probed FROM pg_class c WHERE c.relname LIKE 'links_key%' ORDER BY 1;
RELEASE SAVEPOINT s;
COMMIT;
INSERT INTO links VALUES (12, 4, 9, NULL, NULL);
BEGIN;
SAVEPOINT s;
SELECT * FROM check_keys();
SELECT k, members_of(k) FROM generate_series(1, 5) k;
ROLLBACK TO SAVEPOINT s;
RELEASE SAVEPOINT s;
COMMIT;
UPDATE links SET deleted_at = now() WHERE id = 4;
SELECT * FROM check_keys();
RESET client_min_messages;
DROP FUNCTION check_keys(), members_of(int), scope_run(text, text), scope_group_run(text), scope_reason_ok(text), scope_read(text);
DROP VIEW pair_oracle;
DROP TABLE facts, links, members;
DROP EXTENSION pg_sift_test;
