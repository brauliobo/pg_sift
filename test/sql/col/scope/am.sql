\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS installed_here \gset
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE TABLE events (id int PRIMARY KEY, member int NOT NULL, at date NOT NULL, kind int NOT NULL, score int NOT NULL, archived_at date);
CREATE TABLE org_members (member int NOT NULL, org int NOT NULL, PRIMARY KEY (member, org));
CREATE TABLE tenant_grants (tenant int NOT NULL, org int NOT NULL, PRIMARY KEY (tenant, org));
CREATE TABLE tenant_members (tenant int NOT NULL, member int NOT NULL, PRIMARY KEY (tenant, member));
INSERT INTO events SELECT n, n % 36 + 1, date '2025-01-01' + n % 60, n % 5, n,
	CASE WHEN n % 7 = 0 THEN date '2025-01-01' END FROM generate_series(1, 12000) n;
INSERT INTO org_members SELECT n, n % 3 FROM generate_series(1, 36) n;
INSERT INTO tenant_grants VALUES (1, 2), (2, 0), (3, 1);
INSERT INTO tenant_members SELECT n % 3 + 1, n FROM generate_series(1, 36) n;
CREATE VIEW org_scope AS SELECT member, org FROM org_members
	UNION SELECT m.member, g.org FROM tenant_members m JOIN tenant_grants g USING (tenant);
CREATE INDEX events_base ON events USING sift_col (id, member, at, kind, score, archived_at)
	WITH (track_changes = 'ctid', preagg = 'off');

CREATE INDEX org_members_sift ON org_members USING sift (member, org);
CREATE INDEX CONCURRENTLY invalid_scope ON events USING sift_scope (member, at)
	WITH (pairs = 'org_members(member, org) using org_members_sift', measures = 'score');

BEGIN;
SELECT pg_stat_get_xact_blocks_fetched('events'::regclass) AS before \gset
CREATE INDEX events_scope ON events USING sift_scope (member, at)
	WITH (pairs = 'org_members(member, org)', dims = 'kind', measures = 'score', topk = 32, ring_cols = 'score', refresh = 'vacuum')
	WHERE archived_at IS NULL;
SELECT pg_stat_get_xact_blocks_fetched('events'::regclass) = :before AS zero_heap_blocks;
SELECT pg_stat_get_xact_blocks_fetched('events'::regclass) AS before \gset
CREATE INDEX events_twohop ON events USING sift_scope (member, at)
	WITH (pairs = 'org_members(member, org) | tenant_grants(tenant, org) via tenant_members(tenant, member)',
		dims = 'kind', measures = 'score', populate = 'async', refresh = 'vacuum')
	WHERE archived_at IS NULL;
SELECT pg_stat_get_xact_blocks_fetched('events'::regclass) = :before AS async_zero_heap_blocks;
SELECT state FROM sift.status('events_twohop');
COMMIT;
VACUUM (FREEZE, ANALYZE) events;
ANALYZE org_members;
SELECT state, NOT EXISTS (SELECT FROM sift.check('events_scope')) AS valid FROM sift.status('events_scope');
SELECT state, NOT EXISTS (SELECT FROM sift.check('events_twohop')) AS valid FROM sift.status('events_twohop');

CREATE FUNCTION pg_temp.compare_scope(q text, idx text, OUT same bool, OUT stored bool) LANGUAGE plpgsql AS $$
DECLARE
	a jsonb;
	b jsonb;
	p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	stored := coalesce((jsonb_path_query_first(p, '$.**."Scope Index"') #>> '{}') LIKE idx || ' (%'
		AND (jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}') IN ('Stored summary', 'Stored Top-N'), false);
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a IS NOT DISTINCT FROM b;
END $$;

SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM events e JOIN org_members p USING (member) WHERE p.org = 2 AND e.archived_at IS NULL',
	'events_scope');
SELECT * FROM pg_temp.compare_scope(
	'SELECT e.kind, count(*), sum(e.score) FROM events e JOIN org_members p USING (member) WHERE p.org = 2 AND e.archived_at IS NULL GROUP BY e.kind',
	'events_scope');
SELECT * FROM pg_temp.compare_scope(
	'SELECT e.id, e.score FROM events e JOIN org_members p USING (member) WHERE p.org = 2 AND e.archived_at IS NULL ORDER BY e.score DESC LIMIT 7',
	'events_scope');
SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM events e JOIN org_scope p USING (member) WHERE p.org = 2 AND e.archived_at IS NULL',
	'events_twohop');
INSERT INTO tenant_members VALUES (1, 1);
SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM events e JOIN org_scope p USING (member) WHERE p.org = 2 AND e.archived_at IS NULL',
	'events_twohop');
DELETE FROM tenant_members WHERE tenant = 1 AND member = 1;
SELECT scope_ord, scope_name, nkeys = 3 AS three_keys, dirty_keys FROM sift.scope_stats('events_scope');
SELECT same, stored IS NOT TRUE AS predicate_required FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM events e JOIN org_members p USING (member) WHERE p.org = 2',
	'events_scope');

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT idx_scan > 0 AS counted_scope_scan FROM pg_stat_user_indexes WHERE indexrelid = 'events_scope'::regclass;

CREATE INDEX events_next ON events USING sift_col (member, at, id, kind, score, archived_at)
	WITH (track_changes = 'ctid', preagg = 'off');
DROP INDEX CONCURRENTLY events_base;
SELECT count(*) = 2 AS rebound FROM pg_depend
WHERE objid IN ('events_scope'::regclass, 'events_twohop'::regclass)
	AND refobjid = 'events_next'::regclass AND deptype = 'n';
ALTER INDEX events_scope SET (base = 'events_next');
SELECT NOT EXISTS (SELECT FROM sift.check('events_scope')) AS valid_after_alter;
ALTER INDEX events_scope RESET (base);
VACUUM events;
REINDEX INDEX events_scope;
DROP INDEX events_twohop;
SELECT state, NOT EXISTS (SELECT FROM sift.check('events_scope')) AS valid FROM sift.status('events_scope');
SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM events e JOIN org_members p USING (member) WHERE p.org = 2 AND e.archived_at IS NULL',
	'events_scope');

CREATE TABLE orders (id int NOT NULL, member int NOT NULL, kind int NOT NULL, priority int NOT NULL, score int NOT NULL);
INSERT INTO orders SELECT n, n % 36 + 1, n % 5, n, n FROM generate_series(1, 12000) n;
CREATE INDEX orders_base ON orders USING sift_col (id, member, kind, priority, score)
	WITH (track_changes = 'ctid', preagg = 'off');
CREATE INDEX orders_scope ON orders USING sift_scope (member)
	WITH (pairs = 'org_members(member, org)', measures = 'score', refresh = 'manual');
UPDATE orders SET kind = id, priority = id % 5;
ANALYZE orders;
SET plan_cache_mode = force_generic_plan;
PREPARE group_orders AS
	SELECT kind, count(*), sum(score) FROM orders JOIN org_members USING (member) WHERE org = 2 GROUP BY kind;
DO $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) EXECUTE group_orders' INTO p;
	IF (jsonb_path_query_first(p, '$.**."Scope Index"') #>> '{}') IS DISTINCT FROM 'orders_scope (_scope)' THEN
		RAISE EXCEPTION 'expected the original scope layout in the prepared plan';
	END IF;
END $$;
SELECT busy FROM sift.maintain('orders_scope');
CREATE TEMP TABLE scope_groups AS EXECUTE group_orders;
SELECT count(*) = 4000 AND sum(count) = 4000 AS refreshed_plan FROM scope_groups;
DEALLOCATE group_orders;
RESET plan_cache_mode;
DROP TABLE orders;

DROP INDEX events_scope;
DROP INDEX events_next;
CREATE INDEX events_inline ON events USING sift_col (member, at, id, kind, score, archived_at)
	WITH (scope = 'org: member -> org_members(member, org)') WHERE archived_at IS NULL;
SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM events e JOIN org_members p USING (member) WHERE p.org = 2 AND e.archived_at IS NULL',
	'events_inline');

CREATE TABLE prio_events (id int NOT NULL, member int NOT NULL, at date NOT NULL, kind int NOT NULL, score int NOT NULL, flag int NOT NULL);
INSERT INTO prio_events SELECT n, n % 36 + 1, date '2025-01-01' + n % 60, n % 5, n, n % 2 FROM generate_series(1, 12000) n;
CREATE INDEX prio_inline ON prio_events USING sift_col (id, member, at, kind, score, flag)
	WITH (scope = 'org: member -> org_members(member, org)', track_changes = 'ctid', preagg = 'off');
CREATE INDEX prio_scope ON prio_events USING sift_scope (member, at)
	WITH (pairs = 'org_members(member, org)', dims = 'kind', measures = 'score')
	WHERE flag = 1;
VACUUM (FREEZE, ANALYZE) prio_events;
SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM prio_events e JOIN org_members p USING (member) WHERE p.org = 2 AND e.flag = 1',
	'prio_scope');
DROP TABLE prio_events;

CREATE TABLE part_events (id int NOT NULL, member int NOT NULL, at date NOT NULL, kind int NOT NULL, score int NOT NULL) PARTITION BY RANGE (at);
CREATE TABLE part_events_p1 PARTITION OF part_events FOR VALUES FROM ('2025-01-01') TO ('2025-02-01');
CREATE TABLE part_events_p2 PARTITION OF part_events FOR VALUES FROM ('2025-02-01') TO ('2025-03-01');
INSERT INTO part_events SELECT n, n % 36 + 1, date '2025-01-01' + (n % 58), n % 5, n FROM generate_series(1, 12000) n;
CREATE INDEX part_events_base ON part_events USING sift_col (id, member, at, kind, score)
	WITH (track_changes = 'ctid', preagg = 'off');
CREATE INDEX part_events_scope ON part_events USING sift_scope (member, at)
	WITH (pairs = 'org_members(member, org)', dims = 'kind', measures = 'score');
VACUUM (FREEZE, ANALYZE) part_events;
DO $$
DECLARE
	q text := 'SELECT count(*), sum(e.score) FROM part_events e JOIN org_members p USING (member) WHERE p.org = 2';
	p jsonb;
	a jsonb;
	b jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	IF (jsonb_path_query_first(p, '$.**."Partitions Considered"') #>> '{}')::int IS DISTINCT FROM 2 THEN
		RAISE EXCEPTION 'expected 2 partitions considered, got %', p;
	END IF;
	IF (jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}') IS DISTINCT FROM 'Stored summary' THEN
		RAISE EXCEPTION 'expected Stored summary on partitioned table, got %', p;
	END IF;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	IF a IS DISTINCT FROM b THEN
		RAISE EXCEPTION 'partitioned scope mismatch: % vs %', a, b;
	END IF;
END $$;
DROP TABLE part_events;

SET sift.agg_force = off;
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE skew_orgs (member int NOT NULL, org int NOT NULL, PRIMARY KEY (member, org));
INSERT INTO skew_orgs SELECT g, CASE WHEN g <= 2 THEN 1 ELSE 2 END FROM generate_series(1, 300) g;
CREATE TABLE route_events (id int PRIMARY KEY, member int NOT NULL, at date NOT NULL, kind int NOT NULL, score int NOT NULL);
INSERT INTO route_events SELECT n, 1 + ((n - 1) % 300), date '2025-01-01' + ((n - 1) / 300) % 20, n % 5, n % 101 FROM generate_series(1, 24000) n;
CREATE INDEX route_events_base ON route_events USING sift_col (id, member, at, kind, score)
	WITH (key_order = 'at, member', track_changes = 'ctid', preagg = 'off');
CREATE INDEX route_events_scope ON route_events USING sift_scope (member, at)
	WITH (pairs = 'skew_orgs(member, org)', dims = 'kind', measures = 'score');
VACUUM (FREEZE, ANALYZE) route_events;
DO $$
DECLARE
	q text := 'SELECT count(DISTINCT e.score), sum(e.score) FROM route_events e JOIN skew_orgs p USING (member) WHERE p.org = 1';
	p jsonb;
	n jsonb;
	a jsonb;
	b jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS ON, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	n := jsonb_path_query_first(p, '$.** ? (exists(@."Scope Route"))');
	IF (n ->> 'Scope Route') IS DISTINCT FROM 'route_events_scope (_scope)' THEN
		RAISE EXCEPTION 'expected route_events_scope route, got %', p;
	END IF;
	IF coalesce((n ->> 'Scope Granules Kept')::int >= (n ->> 'Scope Granules Total')::int, true) THEN
		RAISE EXCEPTION 'expected routed granule pruning, got %', n;
	END IF;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r)) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	IF a IS DISTINCT FROM b THEN
		RAISE EXCEPTION 'routed query mismatch: % vs %', a, b;
	END IF;
END $$;
SET plan_cache_mode = force_generic_plan;
PREPARE route_q AS
	SELECT count(DISTINCT e.score), sum(e.score) FROM route_events e JOIN skew_orgs p USING (member) WHERE p.org = 1;
DO $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS ON, FORMAT JSON) EXECUTE route_q' INTO p;
	IF (jsonb_path_query_first(p, '$.** ? (exists(@."Scope Route"))') ->> 'Scope Route') IS DISTINCT FROM 'route_events_scope (_scope)' THEN
		RAISE EXCEPTION 'expected route_events_scope route in prepared plan, got %', p;
	END IF;
END $$;
CREATE TEMP TABLE route_r1 AS EXECUTE route_q;
REINDEX INDEX route_events_scope;
DO $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS ON, FORMAT JSON) EXECUTE route_q' INTO p;
	IF (jsonb_path_query_first(p, '$.** ? (exists(@."Scope Route"))') ->> 'Scope Route') IS DISTINCT FROM 'route_events_scope (_scope)' THEN
		RAISE EXCEPTION 'expected route_events_scope route after REINDEX, got %', p;
	END IF;
END $$;
CREATE TEMP TABLE route_r2 AS EXECUTE route_q;
DROP INDEX route_events_scope;
DO $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS ON, FORMAT JSON) EXECUTE route_q' INTO p;
	IF jsonb_path_query_first(p, '$.** ? (exists(@."Scope Route"))') IS NOT NULL THEN
		RAISE EXCEPTION 'expected prepared route plan invalidation after DROP INDEX, got %', p;
	END IF;
END $$;
CREATE TEMP TABLE route_r3 AS EXECUTE route_q;
SELECT (SELECT r FROM route_r1 r) = (SELECT r FROM route_r2 r) AS reindexed_same,
	(SELECT r FROM route_r1 r) = (SELECT r FROM route_r3 r) AS dropped_same;
DROP TABLE route_r1, route_r2, route_r3;
DEALLOCATE route_q;
RESET plan_cache_mode;
DROP TABLE route_events, skew_orgs;
RESET sift.test_limits;
SET sift.agg_force = on;

CREATE TABLE tbl_events (id int, member int NOT NULL, at date NOT NULL, kind int NOT NULL, score int NOT NULL) USING sift_table;
INSERT INTO tbl_events SELECT n, n % 36 + 1, date '2025-01-01' + n % 60, n % 5, n FROM generate_series(1, 6000) n;
VACUUM (FREEZE, ANALYZE) tbl_events;
CREATE INDEX tbl_scope ON tbl_events USING sift_scope (member, at)
	WITH (pairs = 'org_members(member, org)', dims = 'kind', measures = 'score', refresh = 'vacuum');
SELECT state, dirty_keys FROM sift.status('tbl_scope'), sift.scope_stats('tbl_scope');
UPDATE tbl_events SET score = score + 1 WHERE id <= 10;
SELECT busy FROM sift.maintain('tbl_scope');
SELECT state FROM sift.status('tbl_scope');
SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM tbl_events e JOIN org_members p USING (member) WHERE p.org = 2',
	'tbl_scope');
VACUUM (FREEZE, ANALYZE) tbl_events;
SELECT state, NOT EXISTS (SELECT FROM sift.check('tbl_scope')) AS valid FROM sift.status('tbl_scope');
SELECT * FROM pg_temp.compare_scope(
	'SELECT count(*), sum(e.score) FROM tbl_events e JOIN org_members p USING (member) WHERE p.org = 2',
	'tbl_scope');
DROP TABLE tbl_events;

DROP VIEW org_scope;
DROP TABLE events, org_members, tenant_grants, tenant_members;
\if :installed_here
DROP EXTENSION pg_sift;
\endif
