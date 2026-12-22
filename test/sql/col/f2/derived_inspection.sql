\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE EXTENSION pg_sift_test;
CREATE SCHEMA derived_inspection;
SET search_path = derived_inspection, public;

CREATE TABLE members (tenant_id int, member_id int, PRIMARY KEY (tenant_id, member_id));
INSERT INTO members SELECT i % 2, i FROM generate_series(1, 32) i;
CREATE TABLE events (id int, member_id int, event_date date, amount int, archived_at date);
INSERT INTO events SELECT i, i % 32 + 1, DATE '2025-01-01' + i, i % 41, CASE WHEN i % 3 = 0 THEN DATE '2025-01-01' END
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) events, members;
CREATE INDEX events_base ON events USING sift_col (id, member_id, event_date, amount, archived_at)
WITH (key_order = 'member_id, event_date', preagg = 'off', track_changes = 'ctid');
CREATE INDEX events_order ON events USING sift_proj (event_date, id)
WITH (include = 'explicit', refresh = 'manual') WHERE archived_at IS NULL;
CREATE INDEX events_total ON events USING sift_preagg (amount) INCLUDE (id)
WITH (refresh = 'manual') WHERE archived_at IS NULL;
CREATE INDEX events_members ON events USING sift_scope (member_id, event_date)
WITH (pairs = 'members(member_id, tenant_id) using members_pkey',
      measures = 'amount', refresh = 'async') WHERE archived_at IS NULL;

CREATE FUNCTION pg_temp.inspection_ok(idx regclass, expected_am text, row_granules bool)
RETURNS bool LANGUAGE sql AS $$
	SELECT s.am = expected_am AND s.parts > 0 AND s.parts = (SELECT count(*) FROM sift.parts(idx))
		AND s.bytes = (SELECT sum(bytes) FROM sift.parts(idx))
		AND (SELECT count(*) > 0 FROM sift.col_granules(idx)) = row_granules
		AND bool_and(pg_relation_size(idx) = (SELECT sum(bytes) FROM sift.index_size_breakdown(idx, e.exact))
			AND pg_relation_size(idx) = (SELECT sum(bytes) FROM sift.col_sections(idx, e.exact)))
	FROM sift.space(idx) s CROSS JOIN (VALUES (false), (true)) e(exact)
	GROUP BY s.am, s.parts, s.bytes
$$;
CREATE TEMP TABLE derived_indexes (idx regclass, am text, row_granules bool);
INSERT INTO derived_indexes VALUES ('events_order', 'sift_proj', true),
	('events_total', 'sift_preagg', false), ('events_members', 'sift_scope', false);
SELECT 'ready', am, pg_temp.inspection_ok(idx, am, row_granules),
	NOT EXISTS (SELECT FROM sift.health(idx) WHERE check_name LIKE 'derived_%')
FROM derived_indexes ORDER BY am;

CREATE FUNCTION pg_temp.choices_rejected(idx regclass)
RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
	PERFORM FROM sift.index_choices(idx);
	RETURN false;
EXCEPTION WHEN wrong_object_type THEN
	RETURN true;
END $$;
SELECT 'ready choices', am, pg_temp.choices_rejected(idx) FROM derived_indexes ORDER BY am;

CREATE TEMP TABLE diagnostic_queries (am text, ready_query text, refused_query text);
INSERT INTO diagnostic_queries VALUES
	('sift_proj', 'SELECT id, event_date FROM events WHERE archived_at IS NULL ORDER BY event_date, id',
	 'SELECT id, event_date FROM events ORDER BY event_date, id LIMIT 8'),
	('sift_preagg', 'SELECT amount, sum(id) FROM events WHERE archived_at IS NULL GROUP BY amount',
	 'SELECT amount, sum(id) FROM events GROUP BY amount'),
	('sift_scope', 'SELECT sum(amount) FROM events WHERE archived_at IS NULL AND member_id IN (SELECT member_id FROM members WHERE tenant_id = 1)',
	 'SELECT sum(amount) FROM events WHERE member_id IN (SELECT member_id FROM members WHERE tenant_id = 1)');
SET sift.agg_force = on;
SET enable_sort = off;
SELECT 'used', am, EXISTS (SELECT FROM sift.explain_why(ready_query) w WHERE w.arm = am AND w.used AND w.slug IS NULL)
FROM diagnostic_queries ORDER BY am;
SET sift.enable_agg = off;
SELECT 'projection with sift.enable_agg off',
	NOT pg_temp.derived_uses(pg_temp.derived_plan(ready_query, false, true), 'events_order')
FROM diagnostic_queries WHERE am = 'sift_proj';
SET sift.enable_agg = on;
SET sift.enable_scan = off;
SELECT 'projection with sift.enable_scan off',
	NOT pg_temp.derived_uses(pg_temp.derived_plan(ready_query, false, true), 'events_order')
FROM diagnostic_queries WHERE am = 'sift_proj';
SET sift.enable_scan = on;
SELECT 'predicate', am, EXISTS (SELECT FROM sift.explain_why(refused_query) w
	WHERE w.arm = am AND NOT w.used AND w.slug = 'predicate' AND w.action LIKE '%WHERE%')
FROM diagnostic_queries ORDER BY am;
SELECT 'additional filter', EXISTS (SELECT FROM sift.explain_why(
	'SELECT amount, sum(id) FROM events WHERE archived_at IS NULL AND id > 10 GROUP BY amount') w
	WHERE w.arm = 'sift_preagg' AND NOT w.used AND w.slug = 'derived_shape' AND w.action LIKE '%index definition%');
SELECT 'scope shape', EXISTS (SELECT FROM sift.explain_why(
	'SELECT sum(amount) FROM events WHERE archived_at IS NULL AND member_id IN (SELECT member_id FROM members WHERE tenant_id BETWEEN 0 AND 1)') w
	WHERE w.arm = 'sift_scope' AND NOT w.used AND w.slug = 'derived_shape' AND w.action LIKE '%index definition%');

SET enable_sort = on;
SET sift.agg_force = off;
SET random_page_cost = 20;
SELECT 'cost', EXISTS (SELECT FROM sift.explain_why(
	'SELECT id, amount FROM events WHERE archived_at IS NULL ORDER BY event_date, id') w
	WHERE w.arm = 'sift_proj' AND NOT w.used AND w.slug = 'cost' AND w.scan_cost > w.normal_cost);
RESET random_page_cost;
SET sift.agg_force = on;
BEGIN ISOLATION LEVEL SERIALIZABLE;
SELECT 'serializable', am, EXISTS (SELECT FROM sift.explain_why(ready_query) w
	WHERE w.arm = am AND NOT w.used AND w.slug = 'serializable' AND w.action LIKE '%READ COMMITTED%')
FROM diagnostic_queries WHERE am IN ('sift_preagg', 'sift_scope') ORDER BY am;
COMMIT;

CREATE INDEX events_granule ON events USING sift_preagg (amount) INCLUDE (id)
WITH (granularity = 'granule', refresh = 'manual') WHERE archived_at IS NULL;
BEGIN ISOLATION LEVEL SERIALIZABLE;
SELECT 'serializable mixed', pg_temp.derived_uses(pg_temp.derived_plan(ready_query, false), 'events_granule'),
	EXISTS (SELECT FROM sift.explain_why(ready_query) w WHERE w.arm = am AND w.used AND w.slug IS NULL),
	pg_temp.derived_same(ready_query)
FROM diagnostic_queries WHERE am = 'sift_preagg';
COMMIT;
DROP INDEX events_granule;

UPDATE members SET tenant_id = 1 - tenant_id WHERE member_id = 2;
SELECT 'pairs dirty', EXISTS (SELECT FROM sift.scope_stats('events_members') WHERE dirty_keys IS NULL);
SET sift.async_maintenance = on;
SELECT enqueued, coalesced, spawned FROM sift._test_maint_stats() \gset before_health_
BEGIN READ ONLY;
SELECT 'pairs lag',
	EXISTS (SELECT FROM sift.health('events_members') WHERE check_name = 'derived_lag'
		AND detail LIKE '%pairs relation' AND action_sql LIKE 'SELECT * FROM sift.maintain%');
COMMIT;
SET sift.async_maintenance = off;
SELECT 'pairs inspection side effects',
	NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation = 'events_members'::regclass),
	(enqueued, coalesced, spawned) = (:before_health_enqueued, :before_health_coalesced, :before_health_spawned)
FROM sift._test_maint_stats();
ALTER INDEX events_members SET (refresh = 'manual');
SELECT 'pairs refreshed', NOT busy FROM sift.maintain('events_members');
SELECT 'pairs current', EXISTS (SELECT FROM sift.scope_stats('events_members') WHERE dirty_keys = 0),
	NOT EXISTS (SELECT FROM sift.health('events_members') WHERE check_name = 'derived_lag');

INSERT INTO events SELECT i, i % 32 + 1, DATE '2025-01-01' + i, i % 41, NULL FROM generate_series(20001, 22000) i;
VACUUM (FREEZE, ANALYZE) events;
SELECT 'lagged', am, pg_temp.inspection_ok(idx, am, row_granules), EXISTS (
	SELECT FROM sift.health(idx) WHERE check_name = 'derived_lag' AND action_sql LIKE 'SELECT * FROM sift.maintain%')
FROM derived_indexes ORDER BY am;
SELECT 'refreshed', am, NOT busy FROM derived_indexes CROSS JOIN LATERAL sift.maintain(idx) ORDER BY am;
SELECT 'caught up', am, NOT EXISTS (SELECT FROM sift.health(idx) WHERE check_name = 'derived_lag')
FROM derived_indexes ORDER BY am;

REINDEX INDEX events_base;
SELECT 'stale', am, pg_temp.inspection_ok(idx, am, row_granules), EXISTS (
	SELECT FROM sift.health(idx) WHERE check_name = 'derived_stale' AND action_sql LIKE 'SELECT * FROM sift.maintain%')
FROM derived_indexes ORDER BY am;
SELECT 'stale plan', am, EXISTS (SELECT FROM sift.explain_why(ready_query) w
	WHERE w.arm = am AND NOT w.used AND w.slug = 'stale' AND w.action LIKE '%sift.maintain%')
FROM diagnostic_queries ORDER BY am;

BEGIN;
-- Dropping the base normally also drops or rebinds these indexes. Remove only the bindings to exercise detached storage.
DELETE FROM pg_depend WHERE classid = 'pg_class'::regclass AND refclassid = 'pg_class'::regclass
	AND objid IN (SELECT idx::oid FROM derived_indexes) AND refobjid = 'events_base'::regclass AND deptype = 'n';
SELECT 'detached', am, pg_temp.inspection_ok(idx, am, row_granules), EXISTS (
	SELECT FROM sift.health(idx) WHERE check_name = 'derived_detached' AND action_sql LIKE 'ALTER INDEX%')
FROM derived_indexes ORDER BY am;
SELECT 'detached plan', am, EXISTS (SELECT FROM sift.explain_why(ready_query) w
	WHERE w.arm = am AND NOT w.used AND w.slug = 'detached' AND w.action LIKE '%base%')
FROM diagnostic_queries ORDER BY am;
ROLLBACK;

DROP INDEX events_order, events_total, events_members;
CREATE INDEX events_order ON events USING sift_proj (event_date, id)
WITH (populate = 'async', refresh = 'manual') WHERE archived_at IS NULL;
CREATE INDEX events_total ON events USING sift_preagg (amount) INCLUDE (id)
WITH (populate = 'async', refresh = 'manual') WHERE archived_at IS NULL;
CREATE INDEX events_members ON events USING sift_scope (member_id, event_date)
WITH (pairs = 'members(member_id, tenant_id) using members_pkey',
      measures = 'amount', populate = 'async', refresh = 'manual') WHERE archived_at IS NULL;
UPDATE derived_indexes SET idx = (CASE am WHEN 'sift_proj' THEN 'events_order'
	WHEN 'sift_preagg' THEN 'events_total' ELSE 'events_members' END)::regclass;
SELECT 'building', i.am, s.state = 'building' AND sp.parts = 0 AND sp.rows = 0
	AND NOT EXISTS (SELECT FROM sift.parts(i.idx))
	AND NOT EXISTS (SELECT FROM sift.col_granules(i.idx))
	AND (SELECT sum(bytes) = pg_relation_size(i.idx) FROM sift.index_size_breakdown(i.idx, true))
	AND (SELECT sum(bytes) = pg_relation_size(i.idx) FROM sift.col_sections(i.idx, false))
FROM derived_indexes i CROSS JOIN LATERAL sift.space(i.idx) sp CROSS JOIN LATERAL sift.status(i.idx) s
ORDER BY i.am;
SELECT 'unlinked', am, EXISTS (SELECT FROM sift.explain_why(ready_query) w
	WHERE w.arm = am AND NOT w.used AND w.slug = 'unlinked' AND w.action LIKE '%sift.maintain%')
FROM diagnostic_queries ORDER BY am;

SELECT 'building choices', am, pg_temp.choices_rejected(idx) FROM derived_indexes ORDER BY am;

CREATE TABLE table_events (amount int, id int) USING sift_table;
INSERT INTO table_events SELECT amount, id FROM events;
VACUUM (FREEZE, ANALYZE) table_events;
CREATE INDEX table_events_global ON table_events USING sift_preagg (amount) INCLUDE (id)
WITH (granularity = 'global', refresh = 'manual');
SELECT 'table global', pg_temp.inspection_ok('table_events_global', 'sift_preagg', false),
	pg_temp.choices_rejected('table_events_global'), EXISTS (SELECT FROM sift.index_choices('table_events'));

DROP TABLE table_events, events, members, derived_indexes, diagnostic_queries;
DROP SCHEMA derived_inspection;
DROP EXTENSION pg_sift_test;
