-- A scope of two paths with a text key: keys the summary has never seen take a code of the statement alone (a negative one), so the groups one such key has
-- are never kept for the next statement, whose unseen key takes the same code. A read of one key takes the summary (Scope Source) and, with the memberships
-- changed since it, the groups of the key from the journal of the memberships. Each read is compared with the join (sift.enable_agg off), and the second unseen
-- key reads as many memos as the first (sift._test_catalog_memos): none of them is the groups the first kept under the same code.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
\ir test/common/sql/agg/scope/same.sql

CREATE TABLE grants (id int PRIMARY KEY, tenant_id text NOT NULL, member_id int, group_id int, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX grants_direct ON grants (member_id, tenant_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX grants_group ON grants (group_id, tenant_id) WHERE deleted_at IS NULL;
CREATE TABLE memberships (id serial PRIMARY KEY, group_id int NOT NULL, member_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX memberships_active ON memberships (group_id, member_id) WHERE deleted_at IS NULL;
CREATE INDEX grants_by_member ON grants USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_by_group ON grants USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX memberships_by_member ON memberships USING sift_col (member_id, group_id) WITH (track_changes = 'ctid');
-- members 1 to 60 are in group 1 + m % 3
INSERT INTO memberships (group_id, member_id) SELECT 1 + m % 3, m FROM generate_series(1, 60) m;
INSERT INTO grants VALUES (1, 'tenant-1', NULL, 1, NULL), (2, 'tenant-2', 5, NULL, NULL);
CREATE TABLE facts (id int PRIMARY KEY, member_id int, created_at timestamptz, amount int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 7) % 62, timestamptz '2026-01-01' + i * interval '9 minutes', i % 10 FROM generate_series(1, 3000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, created_at, amount)
	WITH (scope = 'tenant_id: member_id -> grants(member_id, tenant_id) | grants(group_id, tenant_id) via memberships(group_id, member_id)');
REINDEX INDEX facts_col;
VACUUM (FREEZE, ANALYZE) facts;
VACUUM (ANALYZE) grants, memberships;

CREATE VIEW pair_oracle AS
	SELECT g.member_id AS member, g.tenant_id FROM grants g WHERE g.deleted_at IS NULL AND g.member_id IS NOT NULL
	UNION
	SELECT m.member_id, g.tenant_id FROM grants g JOIN memberships m ON m.group_id = g.group_id WHERE g.deleted_at IS NULL AND m.deleted_at IS NULL;
CREATE FUNCTION q(key text) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT count(*) AS n, sum(amount) AS total FROM facts f WHERE f.member_id IN (SELECT member FROM pair_oracle WHERE tenant_id = %L)', key)
$$;
\set every 'SELECT o.tenant_id, count(*) AS n, sum(amount) AS total FROM facts f JOIN pair_oracle o ON o.member = f.member_id GROUP BY o.tenant_id'

-- members 61 and 62 join groups 2 and 3 since the summary was built: a read of a key takes the groups of the key from the journal of the memberships
INSERT INTO memberships (group_id, member_id) VALUES (2, 61), (3, 62);
SELECT scope_same(q('tenant-1'));
SELECT scope_same(:'every');
-- a key the summary has never seen, granted group 2: its code is the statement's own
INSERT INTO grants VALUES (3, 'tenant-new-a', NULL, 2, NULL);
SELECT sift._test_catalog_memos() AS memos \gset
SELECT scope_same(q('tenant-new-a'));
SELECT sift._test_catalog_memos() - :memos AS memos_a \gset
-- another unseen key in its place, granted group 3: the same code in the next statement names another key, with other groups
UPDATE grants SET deleted_at = now() WHERE id = 3;
INSERT INTO grants VALUES (4, 'tenant-new-b', NULL, 3, NULL);
SELECT sift._test_catalog_memos() AS memos \gset
SELECT scope_same(q('tenant-new-b'));
SELECT sift._test_catalog_memos() - :memos - :memos_a AS stale_memo_reads;
SELECT scope_same(:'every');
-- both, and a direct grant to a third
INSERT INTO grants VALUES (5, 'tenant-new-a', NULL, 2, NULL), (6, 'tenant-new-c', 7, NULL, NULL);
SELECT scope_same(q('tenant-new-a'));
SELECT scope_same(q('tenant-new-c'));
SELECT scope_same(q('tenant-new-b'));
SELECT scope_same(:'every');

DROP FUNCTION scope_same, q;
DROP VIEW pair_oracle;
DROP TABLE facts, grants, memberships;
DROP EXTENSION pg_sift_test;
