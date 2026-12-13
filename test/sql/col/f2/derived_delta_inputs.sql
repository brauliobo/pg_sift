\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
\ir test/common/sql/col/f2/derived_preagg_wal.sql
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE dim_entities (id int PRIMARY KEY, category text, last_seen_at timestamp);
INSERT INTO dim_entities SELECT i, 'a', NULL FROM generate_series(0, 3) i;
CREATE INDEX dim_journal ON dim_entities USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE labels (id int PRIMARY KEY, category text, code text, label text);
INSERT INTO labels VALUES (1, 'a', 'x', 'first'), (2, 'b', 'x', 'second');
CREATE INDEX labels_journal ON labels USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX labels_key ON labels (category, code);
CREATE TABLE memberships (tenant int, entity_id int, last_seen_at timestamp, PRIMARY KEY (tenant, entity_id));
INSERT INTO memberships (tenant, entity_id) VALUES (1, 0), (1, 1);
CREATE TABLE events (id int PRIMARY KEY, entity_id int, event_date date, deleted_at timestamp,
	updated_at timestamp, title text, metrics jsonb, doc jsonb);
INSERT INTO events SELECT i, i % 4, DATE '2025-01-01', NULL, NULL, 'sample', '{"score":2}', '{"items":[{"code":"x","score":3}]}'
FROM generate_series(1, 1024) i;
CREATE INDEX events_title ON events (title);
VACUUM (FREEZE, ANALYZE) events, memberships, dim_entities, labels;
CREATE INDEX events_base ON events USING sift_col (id, entity_id, event_date, deleted_at, updated_at, metrics, doc)
	WITH (paths = 'metrics.* float8, doc.items[]{code astext, score float8}', preagg = 'off', track_changes = 'ctid');
ALTER TABLE events SET (parallel_workers = 2);
SET max_parallel_maintenance_workers = 2;
CREATE INDEX events_partial ON events USING sift_preagg (entity_id)
	WITH (granularity = 'granule') WHERE id <= 1000;
SELECT $$SELECT entity_id, count(*) FROM events WHERE id <= 1000 GROUP BY 1$$ AS partial_q \gset
SELECT 'parallel predicate', workers_launched = 2, pg_temp.derived_same(:'partial_q'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'partial_q'), 'events_partial')
FROM sift._test_build_stats();
DROP INDEX events_partial;
SET max_parallel_maintenance_workers = 0;
ALTER TABLE events RESET (parallel_workers);
CREATE INDEX events_summary ON events USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
	WITH (unnest = 'metrics.*', measures = 'count(value), avg(value)', granularity = 'granule')
	WHERE deleted_at IS NULL;
CREATE INDEX events_total ON events USING sift_preagg (entity_id) INCLUDE (id)
	WITH (granularity = 'part') WHERE deleted_at IS NULL;
CREATE INDEX events_scope ON events USING sift_scope (entity_id, event_date)
	WITH (pairs = 'memberships(entity_id, tenant) using memberships_pkey', measures = 'id', ring_cols = 'id')
	WHERE deleted_at IS NULL;
CREATE INDEX events_lookup ON events USING sift_preagg (entity_id)
	WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), count(score), per_fact',
		granularity = 'granule',
		list_lookup = 'entity_id -> dim_entities(id, category) | labels(category, code=code) -> (label)');
CREATE INDEX events_order ON events USING sift_proj (entity_id, id) INCLUDE (event_date)
	WHERE deleted_at IS NULL;
SELECT $$SELECT m.key, count(m.value::float8), sum(m.value::float8)
	FROM events e CROSS JOIN LATERAL jsonb_each_text(e.metrics) m WHERE deleted_at IS NULL GROUP BY 1$$ AS q \gset
SELECT $$SELECT id, entity_id, event_date FROM events WHERE deleted_at IS NULL ORDER BY entity_id, id$$ AS p \gset
SELECT $$SELECT entity_id, sum(id) FROM events WHERE deleted_at IS NULL GROUP BY entity_id$$ AS total \gset
SELECT $$SELECT count(*), sum(id) FROM events WHERE deleted_at IS NULL AND
	entity_id IN (SELECT entity_id FROM memberships WHERE tenant = 1)$$ AS scoped \gset
SELECT $$SELECT l.label, count(*), sum((it->>'score')::float8)
	FROM events e JOIN dim_entities d ON d.id = e.entity_id
	CROSS JOIN LATERAL jsonb_array_elements(e.doc->'items') it
	JOIN labels l ON l.category = d.category AND l.code = it->>'code' GROUP BY 1$$ AS lookup \gset
CREATE TEMP TABLE lookup_before AS SELECT part_gen FROM sift.parts('events_lookup');
UPDATE memberships SET last_seen_at = '2025-01-01' WHERE entity_id = 1;
UPDATE dim_entities SET last_seen_at = '2025-01-02' WHERE id = 1;
SELECT 'journal dirty', relation, dirty_granules FROM sift.status()
WHERE relation IN ('events_scope'::regclass, 'events_lookup'::regclass) ORDER BY relation::text;
CREATE TEMP TABLE lookup_payload AS SELECT * FROM pg_temp.preagg_payload_blocks('events_lookup') AS payload(blk);
SELECT pg_current_wal_insert_lsn() AS jstart \gset
SELECT NOT busy FROM sift.maintain('events_lookup');
SELECT NOT busy FROM sift.maintain('events_scope');
INSERT INTO preagg_wal_mark DEFAULT VALUES;
SELECT 'journal writes', NOT EXISTS (SELECT FROM pg_temp.preagg_wal_blocks('events_lookup', :'jstart') AS w(blk)
	JOIN lookup_payload USING (blk)), wal_bytes FROM pg_temp.preagg_wal_stats('events_scope', :'jstart');
SELECT 'dimension unused', NOT EXISTS (SELECT part_gen FROM sift.parts('events_lookup') EXCEPT TABLE lookup_before),
	pg_temp.derived_same(:'lookup');
UPDATE dim_entities SET category = 'b' WHERE id = 1;
SELECT NOT busy FROM sift.maintain('events_lookup');
SELECT 'dimension used', EXISTS (SELECT part_gen FROM sift.parts('events_lookup') EXCEPT TABLE lookup_before),
	pg_temp.derived_same(:'lookup');
CREATE FUNCTION pg_temp.stored_granules(q text) RETURNS int LANGUAGE sql AS $$
	SELECT jsonb_path_query_first(pg_temp.derived_plan(q, true, true), '$.**."Answered From Stored Aggregates"')::int
$$;
SELECT sift._test_maint_workers_hold(64) > 0 AS held;
SELECT enqueued FROM sift._test_maint_rel_stats('events_summary', true) \g /dev/null
SELECT * FROM sift._test_derived_requests() \gset before_
SET sift.async_maintenance = on;
SELECT 'initial', pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'events_summary'), pg_temp.derived_same(:'q');
UPDATE events SET title = 'changed' WHERE id = 1;
SELECT 'remap', pg_temp.stored_granules(:'q'), pg_temp.derived_same(:'q');
UPDATE events SET updated_at = '2025-02-01' WHERE id = 2;
SET sift.async_maintenance = off;
SELECT 'enqueued', enqueued, request_keys - :before_request_keys
FROM sift._test_maint_rel_stats('events_summary'), sift._test_derived_requests();
SELECT sift._test_maint_workers_hold(0) \g /dev/null
SELECT 'delta', sum(bytes) > 0 FROM sift.index_size_breakdown('events_base') WHERE category = 'col_delta';
SELECT 'unused', pg_temp.stored_granules(:'q'), pg_temp.derived_same(:'q'),
	pg_temp.derived_same(:'p', true);
SELECT 'part', pg_temp.derived_uses(pg_temp.derived_plan(:'total'), 'events_total'), pg_temp.derived_same(:'total');
SELECT 'scope', pg_temp.derived_uses(pg_temp.derived_plan(:'scoped'), 'events_scope'), pg_temp.derived_same(:'scoped');
SELECT relation, state, dirty_granules FROM sift.status()
WHERE relation IN ('events_summary'::regclass, 'events_order'::regclass, 'events_total'::regclass, 'events_scope'::regclass) ORDER BY relation::text;
SELECT pg_current_wal_insert_lsn() AS start \gset
SELECT NOT busy FROM sift.maintain('events_summary');
SELECT NOT busy FROM sift.maintain('events_order');
SELECT NOT busy FROM sift.maintain('events_total');
SELECT NOT busy FROM sift.maintain('events_scope');
INSERT INTO preagg_wal_mark DEFAULT VALUES;
SELECT idx, wal_bytes FROM unnest(ARRAY['events_summary','events_order','events_total','events_scope']::regclass[]) idx
CROSS JOIN LATERAL pg_temp.preagg_wal_stats(idx, :'start') ORDER BY idx::text;
UPDATE events SET metrics = '{"score":11}' WHERE id = 3;
SELECT 'measure', pg_temp.stored_granules(:'q'), pg_temp.derived_same(:'q');
UPDATE events SET deleted_at = '2025-03-01' WHERE id = 256;
SELECT 'predicate', pg_temp.stored_granules(:'q'), pg_temp.derived_same(:'q'), pg_temp.derived_same(:'p', true);
SELECT 'dirty', relation, dirty_granules > 0, pg_temp.derived_same(:'total'), pg_temp.derived_same(:'scoped')
FROM sift.status() WHERE relation IN ('events_total'::regclass, 'events_scope'::regclass) ORDER BY relation::text;
DELETE FROM events WHERE id IN (1, 2);
SELECT 'delete remapped', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'total'), pg_temp.derived_same(:'scoped');
SELECT NOT busy FROM sift.maintain('events_total');
SELECT 'after maintenance', pg_temp.derived_same(:'total'), pg_temp.derived_same(:'q'), pg_temp.derived_same(:'p', true);
DROP TABLE events, preagg_wal_mark, memberships, labels, dim_entities;

CREATE TABLE wide_events (id int PRIMARY KEY, info jsonb, entity_id int, amount int, updated_at timestamp);
INSERT INTO wide_events SELECT i, '{}', i % 2, i, NULL FROM generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE) wide_events;
SELECT string_agg('info.k' || i || ' int', ', ' ORDER BY i) AS paths FROM generate_series(1, 70) i \gset
CREATE INDEX wide_base ON wide_events USING sift_col (id, info, entity_id, amount, updated_at)
	WITH (paths = :'paths', preagg = 'off', track_changes = 'ctid');
CREATE INDEX wide_summary ON wide_events USING sift_preagg (entity_id) INCLUDE (amount);
SELECT $$SELECT entity_id, sum(amount) FROM wide_events GROUP BY 1$$ AS wide_q \gset
CREATE EXTENSION pageinspect;
CREATE FUNCTION pg_temp.delta_header(rel regclass, page_type int, flag int) RETURNS boolean LANGUAGE sql AS $$
	SELECT bool_and((get_byte(p, CASE WHEN page_type = 42 THEN 28 ELSE 30 END) & flag) <> 0)
	FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) n
	CROSS JOIN LATERAL get_raw_page(rel::text, n::int) p
	WHERE get_byte(p, 8176) = page_type
$$;
SET sift.test_dsm_fail = 'legacy_delta_header';
UPDATE wide_events SET updated_at = '2025-02-01' WHERE id = 1;
RESET sift.test_dsm_fail;
SELECT 'legacy', pg_temp.delta_header('wide_base', 42, 32), pg_temp.derived_same(:'wide_q');
SELECT sift._test_f2_cd_reads() AS reads \gset
SELECT 'legacy dirty', dirty_granules FROM sift.status('wide_summary');
SELECT 'legacy checked', sift._test_f2_cd_reads() > :reads;
UPDATE wide_events SET updated_at = '2025-02-02' WHERE id = 2;
SELECT 'upgraded', pg_temp.delta_header('wide_base', 42, 32);
SELECT sift._test_f2_cd_reads() AS reads \gset
SELECT 'current dirty', dirty_granules FROM sift.status('wide_summary');
SELECT 'header only', sift._test_f2_cd_reads() = :reads;
SELECT 'wide unused', dirty_granules, pg_temp.derived_same(:'wide_q') FROM sift.status('wide_summary');
UPDATE wide_events SET amount = 999 WHERE id = 2;
SELECT 'wide used', dirty_granules > 0, pg_temp.derived_same(:'wide_q') FROM sift.status('wide_summary');
SELECT 'wide delta', sum(bytes) > 0 FROM sift.index_size_breakdown('wide_base') WHERE category = 'col_delta';
DROP TABLE wide_events;
CREATE TABLE many_events (id int PRIMARY KEY, entity_id int, amount int, units int, notes text);
INSERT INTO many_events SELECT i, i % 4, i, i, 'sample' FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) many_events;
CREATE INDEX many_base ON many_events USING sift_col (id, entity_id, amount, units, notes) WITH (preagg = 'off', track_changes = 'ctid');
CREATE INDEX many_summary ON many_events USING sift_preagg (entity_id) INCLUDE (amount);
CREATE INDEX many_units ON many_events USING sift_preagg (entity_id) INCLUDE (units);
SELECT $$SELECT entity_id, sum(units) FROM many_events GROUP BY 1$$ AS units_q \gset
SELECT $$SELECT entity_id, sum(amount) FROM many_events GROUP BY 1$$ AS many_q \gset
SET sift.test_dsm_fail = 'legacy_delta_header';
UPDATE many_events SET units = 0, notes = repeat(md5(id::text), 4) WHERE id <= 400;
RESET sift.test_dsm_fail;
SELECT 'legacy directory', pg_temp.delta_header('many_base', 47, 1), dirty_granules, pg_temp.derived_same(:'many_q')
FROM sift.status('many_summary');
SELECT 'legacy change', dirty_granules > 0, pg_temp.derived_same(:'units_q') FROM sift.status('many_units');
UPDATE many_events SET notes = 'new' WHERE id = 450;
SELECT 'directory', pg_temp.delta_header('many_base', 47, 1), dirty_granules, pg_temp.derived_same(:'many_q')
FROM sift.status('many_summary');
SELECT 'retained change', dirty_granules > 0, pg_temp.derived_same(:'units_q') FROM sift.status('many_units');
UPDATE many_events SET amount = 0 WHERE id = 500;
UPDATE many_events SET notes = repeat(md5(id::text), 4) WHERE id > 600;
SELECT 'earlier page', dirty_granules > 0, pg_temp.derived_same(:'many_q') FROM sift.status('many_summary');
SELECT 'input visits', count(*) = 8 AND min(backend_visits) > 0 FROM sift._test_phases()
WHERE phase_id = 'col.derived.inputs' AND unit = 'count' AND resource_id IN (
	'directory_add.visits',
	'directory_format.visits',
	'directory_widen.visits',
	'ensure_inputs.visits',
	'mark_inputs.visits',
	'scope_attrs.visits',
	'scope_delta_only.visits',
	'source_current.visits');
DROP TABLE many_events;
DROP EXTENSION pageinspect;
DROP EXTENSION pg_walinspect, pg_sift_test, pg_sift;
