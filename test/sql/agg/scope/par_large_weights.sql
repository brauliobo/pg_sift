-- A scope of more than 4096 members reads its rows through the weights of the members, not a member array: the Sift Scope Scan of such a scope runs in parallel workers that share
-- the weights, and folds a member that several named keys hold as many times as it has keys. Every statement equals the serial scan and the heap's join, also when rescanned.
SET client_min_messages = warning;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE tenant_entities (tenant_id int NOT NULL, entity_id int NOT NULL, deleted_at date) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX tenant_entities_active_pairs ON tenant_entities (tenant_id, entity_id) WHERE deleted_at IS NULL;
-- Tenant 1 holds 6000 entities; tenants 2 and 3 hold every third and every fifth of them, so a member of tenant_id IN (1, 2, 3) has one to three keys.
INSERT INTO tenant_entities SELECT 1, e, NULL FROM generate_series(1, 6000) e;
INSERT INTO tenant_entities SELECT 2, e, NULL FROM generate_series(3, 6000, 3) e;
INSERT INTO tenant_entities SELECT 3, e, NULL FROM generate_series(5, 6000, 5) e;
INSERT INTO tenant_entities SELECT 1, e, DATE '2025-01-01' FROM generate_series(6001, 6200) e;
CREATE TABLE events (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, kind int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, 1 + g * 7919 % 7000, DATE '2025-01-01' + g % 120, g % 7, g * 31 % 1000 FROM generate_series(1, 40000) g;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, event_date, kind, amount)
	WITH (key_order = 'entity_id, event_date',
		  scope = 'tenant_id: entity_id -> tenant_entities(entity_id, tenant_id) using tenant_entities_active_pairs max_multiplicity(3)', rollup_columns = 'off');

-- The same scope over a text member.
CREATE TABLE tenant_codes (tenant_id int NOT NULL, code text NOT NULL, deleted_at date) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX tenant_codes_active_pairs ON tenant_codes (tenant_id, code) WHERE deleted_at IS NULL;
INSERT INTO tenant_codes SELECT 1, 'entity-' || e, NULL FROM generate_series(1, 6000) e;
INSERT INTO tenant_codes SELECT 2, 'entity-' || e, NULL FROM generate_series(2, 6000, 2) e;
CREATE TABLE coded_events (id int PRIMARY KEY, code text NOT NULL, event_date date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO coded_events SELECT g, 'entity-' || (1 + g * 7919 % 7000), DATE '2025-01-01' + g % 120, g * 31 % 1000 FROM generate_series(1, 40000) g;
CREATE INDEX coded_events_col ON coded_events USING sift_col (id, code, event_date, amount)
	WITH (key_order = 'code, event_date', scope = 'tenant_id: code -> tenant_codes(code, tenant_id) using tenant_codes_active_pairs max_multiplicity(3)', rollup_columns = 'off');

-- A uuid member, passed by reference with a fixed length, and a text member longer than 127 bytes (a 4-byte varlena header).
CREATE TABLE tenant_uuids (tenant_id int NOT NULL, uid uuid NOT NULL, deleted_at date) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX tenant_uuids_active_pairs ON tenant_uuids (tenant_id, uid) WHERE deleted_at IS NULL;
INSERT INTO tenant_uuids SELECT 1, md5('entity-' || e)::uuid, NULL FROM generate_series(1, 6000) e;
INSERT INTO tenant_uuids SELECT 2, md5('entity-' || e)::uuid, NULL FROM generate_series(2, 6000, 2) e;
CREATE TABLE uuid_events (id int PRIMARY KEY, uid uuid NOT NULL, event_date date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO uuid_events SELECT g, md5('entity-' || (1 + g * 7919 % 7000))::uuid, DATE '2025-01-01' + g % 120, g * 31 % 1000 FROM generate_series(1, 40000) g;
CREATE INDEX uuid_events_col ON uuid_events USING sift_col (id, uid, event_date, amount)
	WITH (key_order = 'uid, event_date', scope = 'tenant_id: uid -> tenant_uuids(uid, tenant_id) using tenant_uuids_active_pairs max_multiplicity(3)', rollup_columns = 'off');
CREATE TABLE tenant_long_codes (tenant_id int NOT NULL, code text NOT NULL, deleted_at date) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX tenant_long_codes_active_pairs ON tenant_long_codes (tenant_id, code) WHERE deleted_at IS NULL;
INSERT INTO tenant_long_codes SELECT 1, repeat('x', 140) || e, NULL FROM generate_series(1, 6000) e;
INSERT INTO tenant_long_codes SELECT 2, repeat('x', 140) || e, NULL FROM generate_series(2, 6000, 2) e;
CREATE TABLE long_coded_events (id int PRIMARY KEY, code text NOT NULL, event_date date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO long_coded_events SELECT g, repeat('x', 140) || (1 + g * 7919 % 7000), DATE '2025-01-01' + g % 120, g * 31 % 1000 FROM generate_series(1, 40000) g;
CREATE INDEX long_coded_events_col ON long_coded_events USING sift_col (id, code, event_date, amount)
	WITH (key_order = 'code, event_date', scope = 'tenant_id: code -> tenant_long_codes(code, tenant_id) using tenant_long_codes_active_pairs max_multiplicity(3)', rollup_columns = 'off');
VACUUM (FREEZE, ANALYZE) tenant_entities, events, tenant_codes, coded_events, tenant_uuids, uuid_events, tenant_long_codes, long_coded_events;

SET min_parallel_table_scan_size = 0;
-- Page costs that price the lookup joins of the heap above the member scan.
SET random_page_cost = 100;
SET seq_page_cost = 1000;
SET max_parallel_workers_per_gather = 4;
SET sift.parallel_scan = on;

-- The node that reads the members of q with sift.parallel_scan on, and whether its rows equal those of the serial scan and of the heap's join.
CREATE FUNCTION pg_temp.check(q text) RETURNS TABLE (node text, source text, workers boolean, members text, serial_parity boolean, heap_parity boolean) LANGUAGE plpgsql
SET sift.parallel_scan FROM CURRENT SET sift.enable_agg FROM CURRENT AS $$
DECLARE plan jsonb; par text; ser text; heap text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO plan;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO par;
	SET LOCAL sift.parallel_scan = off;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO ser;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO heap;
	node := jsonb_path_query_first(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Scan")."Custom Plan Provider"') #>> '{}';
	source := jsonb_path_query_first(plan, 'strict $.**."Scope Source"') #>> '{}';
	workers := (jsonb_path_query_first(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Scan")."Workers Launched"') #>> '{}')::int >= 1;
	members := jsonb_path_query_first(plan, 'strict $.**."Scope Members"') #>> '{}';
	serial_parity := par IS NOT DISTINCT FROM ser;
	heap_parity := par IS NOT DISTINCT FROM heap;
	RETURN NEXT;
END $$;

SELECT tag, c.* FROM (VALUES
	('once_totals', 'SELECT count(*), sum(e.amount), avg(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id = 1 AND te.deleted_at IS NULL AND e.id > 0'),
	('once_by_kind', 'SELECT e.kind, count(*), sum(e.amount), avg(e.amount), min(e.amount), max(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id = 1 AND te.deleted_at IS NULL AND e.id > 0 GROUP BY e.kind'),
	('once_window', 'SELECT e.event_date, count(*), sum(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id = 1 AND te.deleted_at IS NULL AND e.id > 0 AND e.event_date >= DATE ''2025-02-01'' AND e.event_date < DATE ''2025-03-01'' GROUP BY e.event_date'),
	('once_in', 'SELECT e.kind, count(*), sum(e.amount) FROM events e WHERE e.entity_id IN (SELECT entity_id FROM tenant_entities WHERE tenant_id = 1 AND deleted_at IS NULL) AND e.id > 0 GROUP BY e.kind'),
	('weighted_totals', 'SELECT count(*), sum(e.amount), avg(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id IN (1, 2, 3) AND te.deleted_at IS NULL AND e.id > 0'),
	('weighted_by_kind', 'SELECT e.kind, count(*), sum(e.amount), avg(e.amount), min(e.amount), max(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id IN (1, 2, 3) AND te.deleted_at IS NULL AND e.id > 0 GROUP BY e.kind'),
	('weighted_by_day', 'SELECT e.event_date, count(*), sum(e.amount), avg(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id IN (1, 2, 3) AND te.deleted_at IS NULL AND e.id > 0 AND e.event_date < DATE ''2025-02-01'' GROUP BY e.event_date'),
	('weighted_small', 'SELECT e.kind, count(*), sum(e.amount), avg(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id IN (2, 3) AND te.deleted_at IS NULL AND e.id > 0 GROUP BY e.kind'),
	('text_once', 'SELECT count(*), sum(e.amount), avg(e.amount) FROM coded_events e JOIN tenant_codes tc ON tc.code = e.code WHERE tc.tenant_id = 1 AND tc.deleted_at IS NULL AND e.id > 0'),
	('text_weighted', 'SELECT e.event_date, count(*), sum(e.amount), avg(e.amount) FROM coded_events e JOIN tenant_codes tc ON tc.code = e.code WHERE tc.tenant_id IN (1, 2) AND tc.deleted_at IS NULL AND e.id > 0 GROUP BY e.event_date'),
	('uuid_once', 'SELECT count(*), sum(e.amount), avg(e.amount) FROM uuid_events e JOIN tenant_uuids tu ON tu.uid = e.uid WHERE tu.tenant_id = 1 AND tu.deleted_at IS NULL AND e.id > 0'),
	('uuid_weighted', 'SELECT e.event_date, count(*), sum(e.amount), avg(e.amount) FROM uuid_events e JOIN tenant_uuids tu ON tu.uid = e.uid WHERE tu.tenant_id IN (1, 2) AND tu.deleted_at IS NULL AND e.id > 0 GROUP BY e.event_date'),
	('long_text_weighted', 'SELECT e.event_date, count(*), sum(e.amount), avg(e.amount) FROM long_coded_events e JOIN tenant_long_codes tc ON tc.code = e.code WHERE tc.tenant_id IN (1, 2) AND tc.deleted_at IS NULL AND e.id > 0 GROUP BY e.event_date')
) q(tag, sql), pg_temp.check(q.sql) c;

-- Rescans with other keys, scopes above and below 4096 members, each run with workers of its own.
\set rescan 'SELECT t.k, s.* FROM (VALUES (1), (2), (3), (1)) t(k), LATERAL (SELECT count(*), sum(e.amount), avg(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id = t.k AND te.deleted_at IS NULL AND e.id > 0 OFFSET 0) s'
SELECT 'rescan' AS tag, c.* FROM pg_temp.check(:'rescan') c;

-- With no worker to launch the statement runs in the leader alone.
SET max_parallel_workers_per_gather = 0;
SELECT 'serial_only' AS tag, c.* FROM pg_temp.check('SELECT count(*), sum(e.amount), avg(e.amount) FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id IN (1, 2, 3) AND te.deleted_at IS NULL AND e.id > 0') c;
SELECT 'serial_uuid' AS tag, c.* FROM pg_temp.check('SELECT count(*), sum(e.amount), avg(e.amount) FROM uuid_events e JOIN tenant_uuids tu ON tu.uid = e.uid WHERE tu.tenant_id IN (1, 2) AND tu.deleted_at IS NULL AND e.id > 0') c;

DROP TABLE events, tenant_entities, coded_events, tenant_codes, uuid_events, tenant_uuids, long_coded_events, tenant_long_codes;
