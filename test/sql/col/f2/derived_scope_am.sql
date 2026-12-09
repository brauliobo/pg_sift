\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA derived_scope_am;
SET search_path = derived_scope_am, public;

CREATE TABLE tenants (id int PRIMARY KEY);
CREATE TABLE org_members (org_id int NOT NULL, member_id int NOT NULL, tenant_id int NOT NULL);
CREATE UNIQUE INDEX org_members_one ON org_members (tenant_id, member_id);
CREATE UNIQUE INDEX org_members_two ON org_members (org_id, member_id);
CREATE INDEX org_members_col ON org_members USING sift_col (org_id, member_id, tenant_id) WITH (track_changes = 'ctid');

CREATE TABLE tenant_grants (tenant_id int, org_id int, member_id int);
CREATE INDEX tenant_grants_direct ON tenant_grants (tenant_id, member_id);
CREATE INDEX tenant_grants_org ON tenant_grants (tenant_id, org_id);
CREATE INDEX tenant_grants_col ON tenant_grants USING sift_col (tenant_id, org_id, member_id) WITH (track_changes = 'ctid');

INSERT INTO tenants VALUES (1), (2), (3);
INSERT INTO org_members SELECT i % 6, i, 1 + i % 3 FROM generate_series(1, 48) i;
INSERT INTO tenant_grants VALUES (1, 3, NULL), (1, 4, NULL), (1, NULL, 3), (1, NULL, 11), (2, 0, NULL);

CREATE TABLE events (id int, member_id int, event_date date, kind int, amount int, archived_at date)
	WITH (autovacuum_enabled = off);
INSERT INTO events
SELECT i, i % 48 + 1, DATE '2025-01-01' + i, i % 5, i % 23,
	CASE WHEN i % 7 = 0 THEN DATE '2025-01-01' END
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) events, org_members, tenant_grants;
CREATE INDEX events_col ON events USING sift_col (id, member_id, event_date, kind, amount, archived_at)
	WITH (key_order = 'member_id, event_date', preagg = 'off', track_changes = 'ctid');

CREATE INDEX events_direct ON events USING sift_scope (member_id, event_date)
	WITH (pairs = 'org_members(member_id, tenant_id) using org_members_one',
		dims = 'kind', measures = 'amount', topk = '32', ring_cols = 'id, kind, amount')
	WHERE archived_at IS NULL;
CREATE INDEX events_via ON events USING sift_scope (member_id, event_date)
	WITH (pairs = 'tenant_grants(member_id, tenant_id) using tenant_grants_direct | tenant_grants(org_id, tenant_id) using tenant_grants_org via org_members(org_id, member_id) using org_members_two',
		dims = 'kind', measures = 'amount', topk = '32', ring_cols = 'id, kind, amount')
	WHERE archived_at IS NULL;

SELECT $$SELECT kind, count(*), sum(amount), min(amount), max(amount)
FROM events WHERE archived_at IS NULL AND member_id IN (SELECT member_id FROM org_members WHERE tenant_id = 1)
GROUP BY kind$$ AS direct_q,
$$SELECT kind, count(*), sum(amount)
FROM events WHERE archived_at IS NULL AND member_id IN (
	SELECT member_id FROM tenant_grants WHERE tenant_id = 1
	UNION ALL
	SELECT m.member_id FROM tenant_grants g JOIN org_members m USING (org_id) WHERE g.tenant_id = 1
) GROUP BY kind$$ AS via_q,
$$SELECT id, event_date, kind, amount FROM events
WHERE archived_at IS NULL AND member_id IN (SELECT member_id FROM org_members WHERE tenant_id = 1)
ORDER BY event_date DESC LIMIT 32$$ AS top_q \gset

SELECT 'one hop', pg_temp.derived_same(:'direct_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'direct_q'), 'events_direct');
SELECT 'two hops', pg_temp.derived_same(:'via_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'via_q'), 'events_via');
SELECT 'top 32', pg_temp.derived_same(:'top_q', true), pg_temp.derived_uses(pg_temp.derived_plan(:'top_q'), 'events_direct');
SELECT pg_relation_filenode('events_col') AS base_file, pg_relation_filenode('events_direct') AS direct_file,
	pg_relation_filenode('events_via') AS via_file \gset

REINDEX INDEX events_direct;
SELECT 'independent reindex', pg_relation_filenode('events_direct') <> :direct_file,
	pg_relation_filenode('events_col') = :base_file, pg_relation_filenode('events_via') = :via_file,
	pg_temp.derived_same(:'direct_q'), pg_temp.derived_clean('events_col', 'events_direct', 'events_via');
DROP INDEX events_direct;
SELECT 'independent drop', pg_relation_filenode('events_col') = :base_file, pg_relation_filenode('events_via') = :via_file,
	pg_temp.derived_same(:'via_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'via_q'), 'events_via');

CREATE INDEX events_fused ON events USING sift_col (id, member_id, event_date, kind, amount, archived_at)
	WITH (key_order = 'member_id, event_date', scope = 'tenant_id: member_id -> org_members(member_id, tenant_id) using org_members_one',
		preagg = 'off', track_changes = 'ctid')
	WHERE archived_at IS NULL;
SELECT 'monolith parity', pg_temp.derived_same(:'direct_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'direct_q'), 'events_fused'),
	pg_temp.derived_clean('events_fused', 'events_via');
CREATE TABLE native_events USING sift_table AS TABLE events;
VACUUM (FREEZE, ANALYZE) native_events;
CREATE INDEX native_scope ON native_events USING sift_scope (member_id, event_date)
	WITH (pairs = 'org_members(member_id, tenant_id) using org_members_one',
		dims = 'kind', measures = 'amount', refresh = 'manual')
	WHERE archived_at IS NULL;
SELECT replace(:'direct_q', 'FROM events', 'FROM native_events') AS native_q \gset
SELECT 'table scope ready', state FROM sift.status('native_scope');
INSERT INTO native_events VALUES (20001, 3, date '2025-01-02', 1, 1000000, NULL);
SELECT * FROM sift.maintain('native_scope') \gset
SELECT 'table scope with PartTail', state, pg_temp.derived_same(:'native_q') FROM sift.status('native_scope');
VACUUM (FREEZE, ANALYZE) native_events;
SELECT * FROM sift.maintain('native_scope') \gset
SELECT 'table scope settled', state, pg_temp.derived_same(:'native_q'), pg_temp.derived_clean('native_scope')
FROM sift.status('native_scope');

DROP TABLE native_events, events, tenant_grants, org_members, tenants;
DROP SCHEMA derived_scope_am;
