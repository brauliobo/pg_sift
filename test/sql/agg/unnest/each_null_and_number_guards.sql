-- LATERAL jsonb_each(e.metrics) over a shredded numeric map, beside a scoped join: kv.value IS NOT NULL, kv.value <> 'null'::jsonb
-- and CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END are read by the scan without a cast that raises, on
-- compacted granules, rows whose members the leaves cannot hold and live rows, as PostgreSQL computes them, also when a LEFT JOIN
-- extends a row of no member with NULL; an element condition the scan cannot test is refused by name.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE TABLE tenant_entities (tenant_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO tenant_entities SELECT least(3, 1 + (e - 1) / 40), e, NULL FROM generate_series(1, 400) e;
INSERT INTO tenant_entities VALUES (2, 1, TIMESTAMPTZ '2025-01-01 00:00:00+00');
CREATE UNIQUE INDEX tenant_entities_active_pairs ON tenant_entities (tenant_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE events (
	id         int PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	metrics    jsonb,
	payload    jsonb
) WITH (autovacuum_enabled = false);
-- numbers (integers, fractions, negatives, zero), JSON nulls, strings, booleans, arrays, objects, empty maps and SQL NULL
INSERT INTO events
SELECT i, 1 + i % 400, DATE '2025-01-01' + i % 40,
	CASE WHEN i % 29 = 0 THEN TIMESTAMPTZ '2025-02-01 00:00:00+00' END,
	CASE i % 11
		WHEN 0 THEN NULL
		WHEN 1 THEN '{}'::jsonb
		WHEN 2 THEN jsonb_build_object('m_a', NULL, 'm_b', i % 7)
		WHEN 3 THEN jsonb_build_object('m_a', '123', 'm_b', 'bad')
		WHEN 4 THEN jsonb_build_object('m_a', true, 'm_c', false)
		WHEN 5 THEN jsonb_build_object('m_a', jsonb_build_array(1, 2), 'm_b', jsonb_build_object('x', 1))
		WHEN 6 THEN jsonb_build_object('m_a', -(i % 13) - 0.5, 'm_b', 0)
		WHEN 7 THEN jsonb_build_object('m_a', (i % 9) * 1.25, 'm_c', -0.0)
		ELSE jsonb_build_object('m_a', i % 5, 'm_b', (i % 17) * 0.5, 'm_c', NULL)
	END,
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('category', 'c' || i % 3, 'polarity', 'p' || i % 2, 'score', i % 4)))
FROM generate_series(1, 12000) i;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, event_date, deleted_at, metrics, payload)
WITH (key_order = 'entity_id, event_date',
	paths = 'metrics.* float8, payload.items[]{category astext, polarity astext, score float8}',
	scope = 'tenant_id: entity_id -> tenant_entities(entity_id, tenant_id) using tenant_entities_active_pairs max_multiplicity(3)');
VACUUM (FREEZE, ANALYZE) events, tenant_entities;
-- live rows of every JSON type, not yet compacted
INSERT INTO events
SELECT 100000 + i, 41 + i % 40, DATE '2025-03-01' + i % 5, NULL,
	CASE i % 9
		WHEN 0 THEN jsonb_build_object('m_a', NULL, 'm_b', 2.5)
		WHEN 1 THEN jsonb_build_object('m_a', 'NaN', 'm_b', 'Infinity')
		WHEN 2 THEN jsonb_build_object('m_a', true, 'm_c', 7)
		WHEN 3 THEN jsonb_build_object('m_a', jsonb_build_array(), 'm_b', '{}'::jsonb)
		WHEN 4 THEN '{}'::jsonb
		WHEN 5 THEN NULL
		WHEN 6 THEN jsonb_build_object('m_a', -0.0, 'm_b', -3)
		WHEN 7 THEN jsonb_build_object('m_a', 1000000, 'm_c', 'q')
		ELSE jsonb_build_object('m_a', 0, 'm_b', 0.125)
	END, NULL
FROM generate_series(1, 300) i;
ANALYZE events;

SELECT sum(granules) > 1 AS multi_granule FROM sift.parts('events_col') WHERE kind = 'immutable';

SET sift.agg_force = on;

-- provider and route of the plan, whether the route prunes granules, and the rows against PostgreSQL's own plan
CREATE FUNCTION pg_temp.check_route(label text, q text)
RETURNS TABLE (case_name text, provider text, routed bool, pruned bool, parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	node jsonb;
	a jsonb;
	b jsonb;
BEGIN
	case_name := label;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
	provider := coalesce(node->>'Custom Plan Provider', 'PG');
	SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Scope Route"))') n LIMIT 1;
	routed := node IS NOT NULL;
	pruned := (node->>'Scope Granules Kept')::int < (node->>'Scope Granules Total')::int;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	parity := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;

CREATE TEMP TABLE cases (name text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
-- C1: numbers and JSON nulls only, the JSON nulls left out before the cast
('null_guard_avg', $q$
	SELECT kv.key, avg((kv.value)::float8) AS a, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND e.deleted_at IS NULL AND e.id < 100000 AND e.id % 11 IN (2, 6, 7, 8, 9, 10)
	  AND kv.value IS NOT NULL AND kv.value <> 'null'::jsonb
	GROUP BY 1 $q$),
-- C1: every JSON type, compacted and live, counted
('null_guard_count', $q$
	SELECT kv.key, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND e.deleted_at IS NULL AND kv.value IS NOT NULL AND kv.value <> 'null'::jsonb
	GROUP BY 1 $q$),
('null_guard_flipped', $q$
	SELECT kv.key, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND 'null'::jsonb <> kv.value
	GROUP BY 1 $q$),
('null_guard_distinct', $q$
	SELECT kv.key, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND kv.value IS DISTINCT FROM 'null'::jsonb
	GROUP BY 1 $q$),
('jnull_only', $q$
	SELECT kv.key, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND kv.value = 'null'::jsonb
	GROUP BY 1 $q$),
('value_is_null', $q$
	SELECT kv.key, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND kv.value IS NULL
	GROUP BY 1 $q$),
('null_guard_or_key', $q$
	SELECT kv.key, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND (kv.value = 'null'::jsonb OR kv.key = 'm_c')
	GROUP BY 1 $q$),
-- a LEFT JOIN extends a row of no member (SQL NULL or an empty map) with a NULL value: NULL IS DISTINCT FROM 'null'::jsonb holds, NULL <> 'null'::jsonb does not
('left_filter_distinct', $q$
	SELECT e.event_date < DATE '2025-01-20' AS early, count(*) AS n, count(*) FILTER (WHERE kv.value IS DISTINCT FROM 'null'::jsonb) AS distinct_n,
		count(*) FILTER (WHERE kv.value <> 'null'::jsonb) AS ne_n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	LEFT JOIN LATERAL jsonb_each(e.metrics) kv ON true
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL
	GROUP BY 1 $q$),
('left_where_distinct', $q$
	SELECT e.event_date < DATE '2025-01-20' AS early, count(*) AS n, count(kv.key) AS members
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	LEFT JOIN LATERAL jsonb_each(e.metrics) kv ON true
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND kv.value IS DISTINCT FROM 'null'::jsonb
	GROUP BY 1 $q$),
('null_guard_left_on', $q$
	SELECT e.event_date < DATE '2025-01-20' AS early, count(*) AS n, count(kv.key) AS members
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	LEFT JOIN LATERAL jsonb_each(e.metrics) kv ON kv.value <> 'null'::jsonb
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL
	GROUP BY 1 $q$),
-- C2: the number of each member under its type test, NULL for any other JSON value; count(*) still counts every member
('number_guard_aggs', $q$
	SELECT kv.key, count(*) AS n,
		avg(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS a,
		count(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS c,
		sum(CASE WHEN 'number' = jsonb_typeof(kv.value) THEN (kv.value)::float8 ELSE NULL END) AS s,
		min(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS lo,
		max(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS hi
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND e.deleted_at IS NULL
	GROUP BY 1 $q$),
('number_guard_simple_case', $q$
	SELECT kv.key, count(*) AS n, avg(CASE jsonb_typeof(kv.value) WHEN 'number' THEN (kv.value)::float8 END) AS a
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL
	GROUP BY 1 $q$),
('number_guard_with_null_guard', $q$
	SELECT kv.key, count(*) AS n, sum(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS s
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND kv.value IS NOT NULL AND kv.value <> 'null'::jsonb
	GROUP BY 1 $q$),
-- not the number of the member alone: another value for the other JSON types, or a second WHEN
('number_guard_else_zero', $q$
	SELECT kv.key, count(*) AS n, sum(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 ELSE 0.0 END) AS s
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL
	GROUP BY 1 $q$),
('number_guard_two_whens', $q$
	SELECT kv.key, count(*) AS n,
		sum(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 WHEN jsonb_typeof(kv.value) = 'boolean' THEN 1.0 END) AS s
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL
	GROUP BY 1 $q$),
('number_guard_compacted_tenant', $q$
	SELECT kv.key, count(*) AS n, avg(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS a
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 1 AND t.deleted_at IS NULL
	GROUP BY 1 $q$);

SELECT r.* FROM cases, LATERAL pg_temp.check_route(cases.name, cases.q) r ORDER BY 1;

-- the answers themselves: every value a multiple of a power of two, exact whatever the order of the sums
SELECT kv.key, avg((kv.value)::float8) AS a, count(*) AS n
FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
CROSS JOIN LATERAL jsonb_each(e.metrics) kv
WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND e.deleted_at IS NULL AND e.id < 100000 AND e.id % 11 IN (2, 6, 7, 8, 9, 10)
  AND kv.value IS NOT NULL AND kv.value <> 'null'::jsonb
GROUP BY 1 ORDER BY 1;

SELECT kv.key, count(*) AS n,
	count(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS c,
	sum(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS s,
	min(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS lo,
	max(CASE WHEN jsonb_typeof(kv.value) = 'number' THEN (kv.value)::float8 END) AS hi
FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
CROSS JOIN LATERAL jsonb_each(e.metrics) kv
WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND e.deleted_at IS NULL
GROUP BY 1 ORDER BY 1;

-- a number past the range of float8 raises as PostgreSQL's cast does
INSERT INTO events VALUES (200000, 41, DATE '2025-03-01', NULL, '{"m_a": 1e400}', NULL);
\set overflow 'SELECT kv.key, sum(CASE WHEN jsonb_typeof(kv.value) = ''number'' THEN (kv.value)::float8 END) AS s FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id CROSS JOIN LATERAL jsonb_each(e.metrics) kv WHERE t.tenant_id = 2 AND t.deleted_at IS NULL GROUP BY 1'
:overflow;
SET sift.enable_agg = off;
:overflow;
RESET sift.enable_agg;
DELETE FROM events WHERE id = 200000;

-- an element condition the scan cannot test is refused for itself, not for another condition of the statement
RESET sift.agg_force;
SELECT arm, slug, reason FROM sift.explain_why($q$
	SELECT kv.key, count(*) AS n
	FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id
	CROSS JOIN LATERAL jsonb_each(e.metrics) kv
	WHERE t.tenant_id = 2 AND t.deleted_at IS NULL AND e.deleted_at IS NULL AND kv.value > '0'::jsonb
	GROUP BY 1 $q$) WHERE arm = 'single';

DROP TABLE events, tenant_entities;
