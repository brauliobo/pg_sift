-- Parallel REINDEX (including inside a transaction block) of a part-granularity
-- sift_preagg index with list_lookup: build_cube batches lookup parts per granule,
-- so sift_derived_parallel_build must size record_cap by source granules, not part count.
SET client_min_messages = warning;
SET jit = off;
SET sift.test_create_format1 = off;

CREATE TABLE plk_entities (
	id int PRIMARY KEY,
	kind text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO plk_entities
SELECT i, 'k' || (1 + i % 4)
FROM generate_series(1, 500) i;

CREATE TABLE plk_rules (
	id int PRIMARY KEY,
	kind text NOT NULL,
	tag text NOT NULL,
	code text NOT NULL,
	label_a text,
	label_b text
) WITH (autovacuum_enabled = false);
INSERT INTO plk_rules
SELECT (k * 1000) + (t * 30) + c, 'k' || k, 't' || t, 'c' || c,
       'la' || (t % 8), 'lb' || (c % 12)
FROM generate_series(1, 4) k, generate_series(0, 15) t, generate_series(0, 23) c;

CREATE TABLE plk_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO plk_facts
SELECT i, 1 + i % 500,
       date '2025-01-01' + (i % 300) + CASE WHEN i % 2 = 0 THEN 0 ELSE 365 END,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 24), 'flag', 'x', 'val', i % 9),
         jsonb_build_object('tag', 't' || ((i + 1) % 16), 'code', 'c' || ((i + 1) % 24), 'flag', 'y', 'val', i % 9 + 1)))
FROM generate_series(1, 40000) i;

VACUUM (FREEZE, ANALYZE) plk_entities, plk_rules, plk_facts;

CREATE INDEX plk_entities_log ON plk_entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX plk_rules_log ON plk_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX plk_facts_col ON plk_facts USING sift_col (id, entity_id, event_date, doc)
	WITH (key_order = 'entity_id,event_date', time_slice = '1 year',
	      paths = 'doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off');

SELECT count(*) > 1 AS multi_part, sum(granules) > count(*) AS multi_granule
FROM sift.parts('plk_facts_col') WHERE kind = 'immutable';

SET max_parallel_maintenance_workers = 0;
CREATE INDEX plk_facts_pa ON plk_facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
	WITH (base = 'plk_facts_col', unnest = 'doc.items', dims = 'label_a, label_b',
	      measures = 'avg(val), count(val), per_fact', element_enum = flag,
	      list_lookup = 'entity_id -> plk_entities(id, kind) | plk_rules(kind, tag=tag, code=code) -> (label_a, label_b)',
	      granularity = part);

CREATE FUNCTION plk_same() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.enable_agg = on;
	SELECT md5(json_agg(t)::text) INTO a FROM (
		SELECT r.label_a, r.label_b, count(it.val) AS n, round(avg(it.val)::numeric, 6) AS avg_v
		FROM plk_facts f
		JOIN plk_entities e ON e.id = f.entity_id
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(tag text, code text, flag text, val float8)
		JOIN plk_rules r ON r.kind = e.kind AND r.tag = it.tag AND r.code = it.code
		WHERE f.entity_id <= 50 AND f.event_date >= date '2025-01-01' AND f.event_date < date '2026-01-01'
		GROUP BY r.label_a, r.label_b
		ORDER BY r.label_a, r.label_b
	) t;
	SET LOCAL sift.enable_agg = off;
	SELECT md5(json_agg(t)::text) INTO b FROM (
		SELECT r.label_a, r.label_b, count(it.val) AS n, round(avg(it.val)::numeric, 6) AS avg_v
		FROM plk_facts f
		JOIN plk_entities e ON e.id = f.entity_id
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(tag text, code text, flag text, val float8)
		JOIN plk_rules r ON r.kind = e.kind AND r.tag = it.tag AND r.code = it.code
		WHERE f.entity_id <= 50 AND f.event_date >= date '2025-01-01' AND f.event_date < date '2026-01-01'
		GROUP BY r.label_a, r.label_b
		ORDER BY r.label_a, r.label_b
	) t;
	RETURN a IS NOT NULL AND a = b;
END $$;

SELECT plk_same() AS parity_before_reindex;

SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '1MB';

BEGIN;
REINDEX INDEX plk_facts_pa;
COMMIT;

SELECT count(*) > (SELECT count(*) FROM sift.parts('plk_facts_col') WHERE kind = 'immutable') AS batched_records
FROM sift.parts('plk_facts_pa') WHERE kind = 'immutable';
SELECT plk_same() AS parity_after_tx_reindex;

REINDEX INDEX plk_facts_pa;
SELECT plk_same() AS parity_after_plain_reindex;

DROP FUNCTION plk_same();
DROP TABLE plk_facts, plk_rules, plk_entities CASCADE;
