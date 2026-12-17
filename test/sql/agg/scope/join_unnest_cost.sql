-- Selective scoped LATERAL JSONB joins and non-lead Sift Scope Scan cost scaling:
-- verifies that key_prune runs before unnest pair costing, that unnest pair costing
-- scales by key_share and scope-route selectivity, and that non-lead Sift Scope Scan
-- uses scope routing selectivity instead of unconditional 1.0 under default PG costs.
\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE TABLE scope_pairs (
	entity_id int NOT NULL,
	scope_id  int NOT NULL,
	PRIMARY KEY (scope_id, entity_id)
) WITH (autovacuum_enabled = false);
-- 600 entities: scope 1 has 2 entities (0.33%), remaining entities grouped by 10 (1.67%).
INSERT INTO scope_pairs VALUES (1, 1), (2, 1);
INSERT INTO scope_pairs SELECT e, 2 + (e - 3) / 10 FROM generate_series(3, 600) e;
CREATE INDEX scope_pairs_ent ON scope_pairs (entity_id, scope_id);

CREATE TABLE key_mappings (
	raw_key   text PRIMARY KEY,
	group_key text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO key_mappings VALUES
	('m_a', 'grp_alpha'), ('m_b', 'grp_alpha'),
	('m_c', 'grp_beta'),  ('m_d', 'grp_beta');

CREATE TABLE facts_ent (
	id         int PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	status     int NOT NULL,
	amount     int NOT NULL,
	metrics    jsonb NOT NULL,
	items      jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 48,000 rows: 600 entities x 80 rows across 20 dates (~2,400 rows/date, ~10 granules/date).
-- Under key_order = 'event_date, entity_id', entities 1..12 cluster into the first granule of each date.
INSERT INTO facts_ent
SELECT i,
       1 + ((i - 1) % 600),
       date '2025-01-01' + (((i - 1) / 600) % 20),
       i % 8,
       10 + (i % 90),
       jsonb_build_object(
           'm_a', (i % 50)::float8,
           'm_b', ((i * 3) % 50)::float8,
           'm_c', ((i * 7) % 50)::float8,
           'm_d', ((i * 11) % 50)::float8
       ),
       jsonb_build_array(
           jsonb_build_object('kind', 'k' || (i % 4), 'val', (i % 25)::float8),
           jsonb_build_object('kind', 'k' || ((i + 1) % 4), 'val', ((i * 2) % 25)::float8)
       )
FROM generate_series(1, 48000) i;

CREATE TABLE facts_date (LIKE facts_ent INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO facts_date SELECT * FROM facts_ent;

CREATE INDEX facts_ent_bt ON facts_ent (entity_id, event_date);
CREATE INDEX facts_date_bt ON facts_date (entity_id, event_date);

-- Build multi-part F2 indexes for both key orders.
SET maintenance_work_mem = '2MB';
CREATE INDEX facts_ent_col ON facts_ent USING sift_col (id, entity_id, event_date, status, amount, metrics, items)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, items[]{kind text, val float8}',
      scope = 'scope_id: entity_id -> scope_pairs(entity_id, scope_id)',
      preagg = 'off');

CREATE INDEX facts_date_col ON facts_date USING sift_col (id, entity_id, event_date, status, amount, metrics, items)
WITH (key_order = 'event_date, entity_id',
      paths = 'metrics.* float8, items[]{kind text, val float8}',
      scope = 'scope_id: entity_id -> scope_pairs(entity_id, scope_id)',
      preagg = 'off');
RESET maintenance_work_mem;

VACUUM (FREEZE, ANALYZE) facts_ent, facts_date, scope_pairs, key_mappings;

SELECT (SELECT count(*) > 1 FROM sift.parts('facts_ent_col') WHERE kind = 'immutable') AS ent_multipart,
       (SELECT count(*) > 1 FROM sift.parts('facts_date_col') WHERE kind = 'immutable') AS date_multipart;

CREATE FUNCTION pg_temp.check_case(label text, expected_provider text, q text,
	OUT name text, OUT provider text, OUT cost_refusals int, OUT routed bool, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	node jsonb;
	a jsonb;
	b jsonb;
	kept int;
	total int;
	target_arm text := CASE WHEN expected_provider = 'Sift Scope Scan' THEN 'scope' ELSE 'single' END;
BEGIN
	name := label;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO plan;
	SELECT n INTO node
	FROM jsonb_path_query(plan, 'lax $.** ? (exists(@."Custom Plan Provider"))') n
	LIMIT 1;
	provider := coalesce(node ->> 'Custom Plan Provider', 'PG');
	kept := (node ->> 'Scope Granules Kept')::int;
	total := (node ->> 'Scope Granules Total')::int;
	routed := kept IS NOT NULL AND total IS NOT NULL AND kept < total;

	SELECT count(*)::int INTO cost_refusals
	FROM sift.explain_why(q)
	WHERE arm = target_arm AND (NOT used OR slug = 'cost');

	EXECUTE 'SELECT jsonb_agg(to_jsonb(r)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r)) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	parity := a IS NOT DISTINCT FROM b AND provider = expected_provider;
END $$;

WITH cases(ord, label, expected, q) AS (VALUES
	(1, 'ent_each_keymap', 'Sift Aggregate', $$
		SELECT coalesce(km.group_key, e.key) AS grp, count(*) AS n, round(sum((e.value #>> '{}')::float8)::numeric, 2) AS total
		FROM facts_ent f
		JOIN scope_pairs sp ON sp.entity_id = f.entity_id
		CROSS JOIN LATERAL jsonb_each(f.metrics) e
		LEFT JOIN key_mappings km ON km.raw_key = e.key
		WHERE sp.scope_id = 1 AND f.amount >= 10 AND f.event_date >= date '2025-01-01' AND f.event_date < date '2025-01-11'
		GROUP BY 1 ORDER BY 1$$),
	(2, 'ent_recordset', 'Sift Aggregate', $$
		SELECT it.kind, count(*) AS n, round(sum(it.val)::numeric, 2) AS total
		FROM facts_ent f
		JOIN scope_pairs sp ON sp.entity_id = f.entity_id
		CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, val float8)
		WHERE sp.scope_id = 1 AND f.amount >= 10
		GROUP BY 1 ORDER BY 1$$),
	(3, 'date_each_keymap', 'Sift Aggregate', $$
		SELECT coalesce(km.group_key, e.key) AS grp, count(*) AS n, round(sum((e.value #>> '{}')::float8)::numeric, 2) AS total
		FROM facts_date f
		JOIN scope_pairs sp ON sp.entity_id = f.entity_id
		CROSS JOIN LATERAL jsonb_each(f.metrics) e
		LEFT JOIN key_mappings km ON km.raw_key = e.key
		WHERE sp.scope_id = 1 AND f.amount >= 10
		GROUP BY 1 ORDER BY 1$$),
	(4, 'date_recordset', 'Sift Aggregate', $$
		SELECT it.kind, count(*) AS n, round(sum(it.val)::numeric, 2) AS total
		FROM facts_date f
		JOIN scope_pairs sp ON sp.entity_id = f.entity_id
		CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, val float8)
		WHERE sp.scope_id = 1 AND f.amount >= 10
		GROUP BY 1 ORDER BY 1$$),
	(5, 'date_nonlead_scope_scan', 'Sift Scope Scan', $$
		SELECT f.status, count(*) AS n, sum(f.amount) AS total
		FROM facts_date f
		JOIN scope_pairs sp ON sp.entity_id = f.entity_id
		WHERE sp.scope_id = 2 AND f.status < 6 AND f.event_date >= date '2025-01-01' AND f.event_date < date '2025-01-11'
		GROUP BY f.status ORDER BY f.status$$)
)
SELECT c.name, c.provider, c.cost_refusals, c.routed, c.parity
FROM cases, LATERAL pg_temp.check_case(cases.label, cases.expected, cases.q) c
ORDER BY cases.ord;

DROP TABLE facts_ent, facts_date, scope_pairs, key_mappings;
