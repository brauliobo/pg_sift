-- A scope of two paths with a text key: keys the summary has never seen take a code of the statement alone (a negative one), so the groups one such key has
-- are never kept for the next statement, whose unseen key takes the same code. Each read is compared with the join (sift.enable_agg off).
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;
\ir test/common/sql/agg/scope/same.sql

CREATE TABLE grants (id int PRIMARY KEY, tenant_id text NOT NULL, account text, group_id int, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX grants_direct ON grants (account, tenant_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX grants_group ON grants (group_id, tenant_id) WHERE deleted_at IS NULL;
CREATE TABLE memberships (id serial PRIMARY KEY, group_id int NOT NULL, account text NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX memberships_active ON memberships (group_id, account) WHERE deleted_at IS NULL;
CREATE INDEX grants_by_account ON grants USING sift_col (account, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_by_group ON grants USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX memberships_by_account ON memberships USING sift_col (account, group_id) WITH (track_changes = 'ctid');
-- accounts 'acct-1' to 'acct-60' are in group 1 + n % 3
INSERT INTO memberships (group_id, account) SELECT 1 + m % 3, 'acct-' || m FROM generate_series(1, 60) m;
INSERT INTO grants VALUES (1, 'tenant-1', NULL, 1, NULL), (2, 'tenant-2', 'acct-5', NULL, NULL);
CREATE TABLE facts (id int PRIMARY KEY, account text, kind text, amount int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 'acct-' || (1 + (i * 7) % 60), 'k' || i % 4, i % 10 FROM generate_series(1, 3000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, account, kind, amount)
	WITH (scope = 'tenant_id: account -> grants(account, tenant_id) | grants(group_id, tenant_id) via memberships(group_id, account)');
REINDEX INDEX facts_col;
VACUUM (FREEZE, ANALYZE) facts;
VACUUM (ANALYZE) grants, memberships;

CREATE VIEW pair_oracle AS
	SELECT g.account AS member, g.tenant_id FROM grants g WHERE g.deleted_at IS NULL AND g.account IS NOT NULL
	UNION
	SELECT m.account, g.tenant_id FROM grants g JOIN memberships m ON m.group_id = g.group_id WHERE g.deleted_at IS NULL AND m.deleted_at IS NULL;
CREATE FUNCTION q(key text) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT kind, count(*) AS n, sum(amount) AS total FROM facts f WHERE f.account IN (SELECT member FROM pair_oracle WHERE tenant_id = %L) GROUP BY kind', key)
$$;
\set every 'SELECT o.tenant_id, count(*) AS n, sum(amount) AS total FROM facts f JOIN pair_oracle o ON o.member = f.account GROUP BY o.tenant_id'

-- a membership changed since the summary was built: the via journal is read for the groups of the keys
INSERT INTO memberships (group_id, account) VALUES (2, 'acct-61'), (3, 'acct-62');
INSERT INTO facts SELECT 3000 + i, 'acct-' || (60 + i), 'k0', 1 FROM generate_series(1, 2) i;
SELECT scope_same(:'every');
-- a key the summary has never seen, granted a group: its code is the statement's own
INSERT INTO grants VALUES (3, 'tenant-new-a', NULL, 2, NULL);
SELECT scope_same(:'every');
SELECT scope_same(q('tenant-new-a'));
-- another unseen key in its place, through another group: the same code in the next statement names another key
UPDATE grants SET deleted_at = now() WHERE id = 3;
INSERT INTO grants VALUES (4, 'tenant-new-b', NULL, 3, NULL);
SELECT scope_same(q('tenant-new-b'));
SELECT scope_same(:'every');
-- both, and a direct grant to a third
INSERT INTO grants VALUES (5, 'tenant-new-a', NULL, 2, NULL), (6, 'tenant-new-c', 'acct-7', NULL, NULL);
SELECT scope_same(q('tenant-new-a'));
SELECT scope_same(q('tenant-new-c'));
SELECT scope_same(q('tenant-new-b'));
SELECT scope_same(:'every');

DROP FUNCTION scope_same, q;
DROP VIEW pair_oracle;
DROP TABLE facts, grants, memberships;
DROP EXTENSION pg_sift_test;
