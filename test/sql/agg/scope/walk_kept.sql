-- A latest-N read of a scope key (ORDER BY a time that does not follow the table, LIMIT) is the ring of the key in the summary of the scope. The time may be NULL and the statement puts
-- the NULLs first: no ring keeps a NULL, so the ring answers a key only when every row of it the snapshot sees has a time, and the join answers the others. Every tenant's latest 5 rows, read
-- by the join as written and then from the scope, are those of stock PostgreSQL, before and after the rows of a member lose their time.
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE TABLE grants (id serial PRIMARY KEY, tenant_id int NOT NULL, dim_a_id int, group_id int, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX grants_direct ON grants (dim_a_id, tenant_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX grants_group ON grants (group_id, tenant_id) WHERE deleted_at IS NULL;
CREATE TABLE memberships (id serial PRIMARY KEY, group_id int NOT NULL, dim_a_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX memberships_active ON memberships (group_id, dim_a_id) WHERE deleted_at IS NULL;
CREATE INDEX grants_by_member ON grants USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_by_group ON grants USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX memberships_by_member ON memberships USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');

-- 200 members, each in the group of one of 10 tenants; a member's rows are dated around a date of its own, so the units that are cut by member have bounds that differ;
-- a wide row makes a page hold about 5 rows: 40000 rows are 40 superblocks
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, pad text DEFAULT repeat('x', 1500)) WITH (autovacuum_enabled = false);
ALTER TABLE facts ALTER COLUMN pad SET STORAGE PLAIN;
INSERT INTO memberships (group_id, dim_a_id) SELECT 1 + m % 10, m FROM generate_series(1, 200) m;
INSERT INTO grants (tenant_id, group_id) SELECT t, t FROM generate_series(1, 10) t;
INSERT INTO facts (id, dim_a_id, created_at)
	SELECT i, 1 + i % 200, timestamptz '2026-01-01' + (hashint4(1 + i % 200) & 2147483647) % 40 * interval '30 days' + (hashint4(i) & 2147483647) % 20000 * interval '1 minute'
	FROM generate_series(1, 40000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, created_at)
	WITH (key_order = 'dim_a_id, created_at', scope = 'tenant_id: dim_a_id -> grants(dim_a_id, tenant_id) | grants(group_id, tenant_id) via memberships(group_id, dim_a_id)');
VACUUM (FREEZE, ANALYZE) facts;
VACUUM (ANALYZE) grants, memberships;
CREATE VIEW tenant_pairs AS
	SELECT g.dim_a_id AS member, g.tenant_id FROM grants g WHERE g.deleted_at IS NULL
	UNION
	SELECT m.dim_a_id, g.tenant_id FROM grants g JOIN memberships m ON m.group_id = g.group_id WHERE g.deleted_at IS NULL AND m.deleted_at IS NULL;

CREATE FUNCTION latest_stmt(t int) RETURNS text LANGUAGE sql IMMUTABLE AS
$$ SELECT format('SELECT id, created_at FROM facts WHERE dim_a_id IN (SELECT member FROM tenant_pairs WHERE tenant_id = %s) ORDER BY created_at DESC, id DESC LIMIT 5', t) $$;
CREATE FUNCTION latest_ids(t int) RETURNS int[] LANGUAGE plpgsql AS
$$ DECLARE r int[]; BEGIN EXECUTE 'SELECT array_agg(id ORDER BY created_at DESC, id DESC) FROM (' || latest_stmt(t) || ') x' INTO r; RETURN r; END $$;
-- the statement reads the scope, and its rows are those of the ring
CREATE FUNCTION latest_plan(t int, OUT scope_read bool, OUT ring_read bool) LANGUAGE plpgsql AS
$$ DECLARE line text; plan text := ''; BEGIN
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || latest_stmt(t) LOOP plan := plan || line || E'\n'; END LOOP;
	scope_read := plan ~ 'Scope Index: facts_col'; ring_read := plan ~ 'Scope Source: Stored Top-N'; END $$;

SET sift.enable_agg = off;
CREATE TABLE stock AS SELECT t, latest_ids(t) AS ids FROM generate_series(1, 10) t;
RESET sift.enable_agg;
SET sift.agg_scope = off;
CREATE TABLE joined AS SELECT t, latest_ids(t) AS ids FROM generate_series(1, 10) t;
SET sift.agg_scope = on;
CREATE TABLE scoped AS SELECT t, latest_ids(t) AS ids FROM generate_series(1, 10) t;
SELECT t, j.ids = s.ids AS join_ok, c.ids = s.ids AS scope_ok FROM stock s JOIN joined j USING (t) JOIN scoped c USING (t) ORDER BY t;
SELECT bool_and(scope_read) AS scope_read, bool_and(ring_read) AS ring_read FROM generate_series(1, 10) t, latest_plan(t);

-- the rows of member 1 (tenant 2) lose their time: they are the first of tenant 2, which the join answers, and the rings of the other tenants still serve
UPDATE facts SET created_at = NULL WHERE dim_a_id = 1;
SET sift.enable_agg = off;
CREATE TABLE stock_null AS SELECT t, latest_ids(t) AS ids FROM generate_series(1, 10) t;
RESET sift.enable_agg;
CREATE TABLE scoped_null AS SELECT t, latest_ids(t) AS ids FROM generate_series(1, 10) t;
SELECT t, n.ids = c.ids AS scope_ok, n.ids <> s.ids AS null_first FROM stock_null n JOIN scoped_null c USING (t) JOIN stock s USING (t) ORDER BY t;
SELECT t = 2 AS null_tenant, bool_and(scope_read) AS scope_read, bool_and(ring_read) AS ring_read, bool_or(ring_read) AS any_ring FROM generate_series(1, 10) t, latest_plan(t) GROUP BY 1 ORDER BY 1;
-- the same once VACUUM has put the rows without a time in the summary
VACUUM facts;
SELECT bool_and(latest_ids(t) = ids) AS scope_ok FROM stock_null;
SELECT t = 2 AS null_tenant, bool_and(scope_read) AS scope_read, bool_and(ring_read) AS ring_read, bool_or(ring_read) AS any_ring FROM generate_series(1, 10) t, latest_plan(t) GROUP BY 1 ORDER BY 1;

DROP VIEW tenant_pairs;
DROP FUNCTION latest_plan(int), latest_ids(int), latest_stmt(int);
DROP TABLE stock, joined, scoped, stock_null, scoped_null, facts, grants, memberships;
DROP EXTENSION pg_sift;
