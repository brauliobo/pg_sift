-- The scope aggregate over pairs with a predicate and over a scope of two paths. The pairs of a scope are the rows of its unique btree that satisfy the btree's predicate, so a statement takes the
-- summary only when the rows it reads from the pairs relation are those rows: it states the predicate and the key it binds (or the keys of an array), and adds no other condition. The scope of two paths
-- (the grants a tenant has on a member and on the groups of the member) is written as a UNION of the two paths, or as a LEFT JOIN with COALESCE and DISTINCT over the polymorphic table; the facts may be
-- in a partial index of their live rows. Each statement is asked of the summary and of the join as written, after the build and after each change of the pairs, and the two answers are compared.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE links (id int PRIMARY KEY, dim_a_id int NOT NULL, tenant_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX links_live ON links (dim_a_id, tenant_id) WHERE deleted_at IS NULL;
CREATE INDEX links_journal ON links USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
INSERT INTO links SELECT i, 1 + (i * 7) % 400, 1 + i % 9, CASE WHEN i % 13 = 0 THEN now() END FROM generate_series(1, 1500) i ON CONFLICT DO NOTHING;
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, value_num int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + (i * 31) % 400, timestamptz '2026-01-01' + i * interval '41 minutes', i % 100, CASE WHEN i % 29 = 0 THEN now() END FROM generate_series(1, 6000) i;
CREATE INDEX events_s ON events USING sift_col (id, dim_a_id, created_at, value_num, deleted_at) WITH (scope = 'tenant_id: dim_a_id -> links(dim_a_id, tenant_id)', track_changes = 'ctid');
CREATE INDEX events_live ON events USING sift_col (id, dim_a_id, created_at, value_num, deleted_at) WITH (scope = 'tenant_id: dim_a_id -> links(dim_a_id, tenant_id)', track_changes = 'ctid') WHERE deleted_at IS NULL;
ANALYZE links;
ANALYZE events;

CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; plan text := ''; l text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP plan := plan || l; END LOOP;
	EXECUTE 'SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (' || q || ') r' INTO b;
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || (CASE WHEN plan ~ 'Custom Scan \(Sift Scope (Scan|Summary)\)' THEN 'scope' ELSE 'normal' END) || ' ' || q;
END $$;

CREATE FUNCTION one_path() RETURNS SETOF text LANGUAGE sql AS $$ SELECT unnest(ARRAY[
	'SELECT count(*), sum(e.value_num), min(e.id), max(e.id) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 4 AND s.deleted_at IS NULL',
	'SELECT count(*), sum(e.value_num) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 4',
	'SELECT count(*), sum(e.value_num) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 4 AND s.deleted_at IS NULL AND s.id > 10',
	'SELECT count(*), sum(e.value_num) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = ANY(ARRAY[2, 4, 7]) AND s.deleted_at IS NULL',
	'SELECT count(*), sum(e.value_num) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id IN (2, 4, 4) AND s.deleted_at IS NULL',
	'SELECT s.tenant_id, count(*), sum(e.value_num) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.deleted_at IS NULL GROUP BY s.tenant_id',
	'SELECT count(*), sum(e.value_num) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 4 AND s.deleted_at IS NULL AND e.deleted_at IS NULL',
	'SELECT count(*), sum(e.value_num) FROM events e JOIN links s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 9 AND s.deleted_at IS NULL AND e.created_at >= ''2026-02-10 08:00'' AND e.created_at < ''2026-04-20 17:30''']) $$;
SELECT same(q) FROM one_path() q;
-- pairs change: a link is soft deleted, one moves to another tenant, new ones come in
UPDATE links SET deleted_at = now() WHERE id IN (4, 9, 16, 23);
UPDATE links SET tenant_id = 4 WHERE id IN (5, 12, 33) AND NOT EXISTS (SELECT 1 FROM links l WHERE l.dim_a_id = links.dim_a_id AND l.tenant_id = 4 AND l.deleted_at IS NULL);
INSERT INTO links SELECT 2000 + i, 1 + (i * 11) % 400, 4, NULL FROM generate_series(1, 40) i ON CONFLICT DO NOTHING;
SELECT same(q) FROM one_path() q;
INSERT INTO events SELECT 10000 + i, 1 + (i * 17) % 400, timestamptz '2026-04-01' + i * interval '3 hours', i % 50, NULL FROM generate_series(1, 300) i;
DELETE FROM events WHERE id % 97 = 0;
SELECT same(q) FROM one_path() q;

-- two paths: the direct grants of a tenant on a member, and its grants on a group of members
CREATE TABLE grants (id int PRIMARY KEY, tenant_id int NOT NULL, dim_a_id int, group_id int, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX grants_direct ON grants (dim_a_id, tenant_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX grants_group ON grants (group_id, tenant_id) WHERE deleted_at IS NULL;
CREATE TABLE memberships (id serial PRIMARY KEY, group_id int NOT NULL, dim_a_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX memberships_active ON memberships (group_id, dim_a_id) WHERE deleted_at IS NULL;
ALTER TABLE grants ADD CONSTRAINT grants_one_path CHECK (dim_a_id IS NULL OR group_id IS NULL);
CREATE INDEX grants_by_member ON grants USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_by_group ON grants USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX memberships_by_member ON memberships USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');
INSERT INTO memberships (group_id, dim_a_id, deleted_at) SELECT 1 + m % 6, m, CASE WHEN m % 11 = 0 THEN now() END FROM generate_series(1, 380) m;
INSERT INTO memberships (group_id, dim_a_id) SELECT 1 + (m + 2) % 6, m FROM generate_series(5, 380, 5) m ON CONFLICT DO NOTHING;
INSERT INTO grants (id, tenant_id, dim_a_id, group_id) SELECT i, 1 + i % 5, CASE WHEN i % 3 = 0 THEN 1 + (i * 13) % 380 END, CASE WHEN i % 3 <> 0 THEN 1 + i % 6 END FROM generate_series(1, 90) i ON CONFLICT DO NOTHING;
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, amount int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 29) % 400, timestamptz '2026-01-01' + i * interval '53 minutes', i % 70 FROM generate_series(1, 5000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, created_at, amount) WITH (scope = 'tenant_id: dim_a_id -> grants(dim_a_id, tenant_id) | grants(group_id, tenant_id) via memberships(group_id, dim_a_id)', track_changes = 'ctid');
ANALYZE grants;
ANALYZE memberships;
ANALYZE facts;

CREATE FUNCTION union_shape(tenant int, op text) RETURNS text LANGUAGE sql AS $$ SELECT format($f$SELECT count(*), sum(f.amount), min(f.id) FROM facts f JOIN (
	SELECT dim_a_id AS member FROM grants WHERE tenant_id = %1$s AND deleted_at IS NULL AND dim_a_id IS NOT NULL
	%2$s
	SELECT m.dim_a_id FROM grants g JOIN memberships m ON m.group_id = g.group_id WHERE g.tenant_id = %1$s AND g.deleted_at IS NULL AND m.deleted_at IS NULL) a ON a.member = f.dim_a_id$f$, tenant, op) $$;
CREATE FUNCTION left_shape(tenant int) RETURNS text LANGUAGE sql AS $$ SELECT format($f$WITH allowed AS (
	SELECT DISTINCT COALESCE(g.dim_a_id, m.dim_a_id) AS member FROM grants g LEFT JOIN memberships m ON m.group_id = g.group_id AND m.deleted_at IS NULL
	WHERE g.tenant_id = %1$s AND g.deleted_at IS NULL)
	SELECT count(*), sum(f.amount), min(f.id) FROM facts f JOIN allowed a ON a.member = f.dim_a_id$f$, tenant) $$;
CREATE FUNCTION two_paths() RETURNS SETOF text LANGUAGE sql AS $$ SELECT union_shape(t, 'UNION') FROM generate_series(1, 5) t UNION ALL SELECT union_shape(t, 'UNION ALL') FROM generate_series(1, 2) t
	UNION ALL SELECT left_shape(t) FROM generate_series(1, 5) t $$;
SELECT same(q) FROM two_paths() q;
-- pairs of both paths change
UPDATE grants SET deleted_at = now() WHERE id IN (3, 7, 11);
INSERT INTO grants (id, tenant_id, dim_a_id) VALUES (500, 2, 77), (501, 3, 78) ON CONFLICT DO NOTHING;
UPDATE memberships SET deleted_at = now() WHERE id % 17 = 0;
INSERT INTO memberships (group_id, dim_a_id) VALUES (2, 390), (3, 391) ON CONFLICT DO NOTHING;
SELECT same(q) FROM two_paths() q;
-- a table of its own and a role without the privilege: the summary never answers for a table the statement may not read
CREATE ROLE s48_reader NOLOGIN;
GRANT SELECT ON facts, grants, memberships TO s48_reader;
SET ROLE s48_reader;
SELECT count(*) FROM facts f JOIN (SELECT dim_a_id AS member FROM grants WHERE tenant_id = 1 AND deleted_at IS NULL AND dim_a_id IS NOT NULL UNION SELECT m.dim_a_id FROM grants g JOIN memberships m ON m.group_id = g.group_id WHERE g.tenant_id = 1 AND g.deleted_at IS NULL AND m.deleted_at IS NULL) a ON a.member = f.dim_a_id;
RESET ROLE;
-- row level security on the facts: the node is not chosen
ALTER TABLE facts ENABLE ROW LEVEL SECURITY;
CREATE POLICY facts_all ON facts USING (true);
SELECT same(union_shape(1, 'UNION'));
ALTER TABLE facts DISABLE ROW LEVEL SECURITY;
DROP OWNED BY s48_reader;
DROP ROLE s48_reader;
DROP TABLE events, facts, grants, links, memberships;
DROP FUNCTION left_shape(integer), one_path(), same(text), two_paths(), union_shape(integer, text);
DROP EXTENSION pg_sift;
