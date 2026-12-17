-- Inlined MATERIALIZED CTE with a deferred JSONB SRF fence beside a scope index:
-- Sift Scope Summary embeds a native fallback child that would trip the deferred
-- fence and force OFFSET 0, knocking out Sift Aggregate and reverting to a
-- materialized CTE scan. Leaving deferred-fenced joins to Sift Aggregate keeps
-- the CTE inlined with full result and error-order parity.
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET TimeZone = 'UTC';

CREATE TABLE dfc_units (
  unit_id int PRIMARY KEY,
  kind text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dfc_units VALUES (1, 'a'), (2, 'b'), (3, 'c');

CREATE TABLE dfc_links (
  unit_id int NOT NULL,
  band_id int NOT NULL,
  deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX dfc_links_active ON dfc_links (unit_id, band_id) WHERE deleted_at IS NULL;
INSERT INTO dfc_links VALUES (1, 10, NULL), (2, 10, NULL), (3, 20, NULL);

CREATE TABLE dfc_facts (
  id int PRIMARY KEY,
  unit_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL,
  metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dfc_facts
SELECT i,
       1 + (i % 3),
       DATE '2025-01-01' + ((i * 7) % 360),
       NULL,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c' || (i % 3), 'score', (i % 10) + 1))),
       jsonb_build_object('m1', (i % 9) + 1, 'm2', ((i * 3) % 7) + 1)
FROM generate_series(1, 6000) i;

CREATE INDEX dfc_facts_col ON dfc_facts USING sift_col (id, unit_id, event_date, deleted_at, doc, metrics)
WITH (key_order = 'unit_id, event_date',
      paths = 'metrics.* float8, doc.items[]{cat astext, score float8}',
      preagg = 'rollup(metrics.*)',
      scope = 'band_id: unit_id -> dfc_links(unit_id, band_id) using dfc_links_active max_multiplicity(3)');
VACUUM (FREEZE, ANALYZE) dfc_units, dfc_links, dfc_facts;

CREATE FUNCTION pg_temp.dfc_query() RETURNS text LANGUAGE sql AS $$
SELECT $q$
WITH periods(period, rng) AS (
  VALUES ('cur', daterange(DATE '2025-07-01', DATE '2025-12-31', '[]')),
         ('prev', daterange(DATE '2025-01-01', DATE '2025-06-30', '[]'))
),
all_dates AS (SELECT period FROM periods),
base_facts AS MATERIALIZED (
  SELECT f.id, f.unit_id, p.period AS bperiod, f.doc, f.metrics
  FROM dfc_facts f
  JOIN dfc_units u ON u.unit_id = f.unit_id
  JOIN periods p ON f.event_date <@ p.rng
  WHERE f.deleted_at IS NULL
    AND f.unit_id IN (SELECT unit_id FROM dfc_links WHERE deleted_at IS NULL AND band_id = 10)
),
parsed_metrics AS (
  SELECT bperiod, k, CAST(v AS float8) AS val
  FROM base_facts JOIN LATERAL jsonb_each_text(metrics) r(k, v) ON true
),
ratings AS (
  SELECT ad.period AS bperiod, coalesce(a.k, 'overall') AS k, round(a.score::numeric, 6) AS score
  FROM all_dates ad LEFT JOIN (
    SELECT k, bperiod, avg(val) AS score FROM parsed_metrics GROUP BY k, bperiod
  ) a ON ad.period = a.bperiod
),
items AS (
  SELECT bperiod, k, round(sum(val)::numeric, 6) AS item_sum
  FROM parsed_metrics
  GROUP BY bperiod, k
)
SELECT coalesce(r.bperiod, i.bperiod) AS bperiod, coalesce(r.k, i.k) AS k, r.score, i.item_sum
FROM ratings r FULL JOIN items i ON r.bperiod = i.bperiod AND r.k = i.k
ORDER BY 1, 2 NULLS FIRST
$q$;
$$;

CREATE FUNCTION pg_temp.dfc_check() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.dfc_query();
  plan jsonb;
  diff int;
BEGIN
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  EXECUTE 'CREATE TEMP TABLE dfc_on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE dfc_off ON COMMIT DROP AS ' || q;
  SELECT count(*) INTO diff
  FROM ((TABLE dfc_on EXCEPT ALL TABLE dfc_off) UNION ALL (TABLE dfc_off EXCEPT ALL TABLE dfc_on)) d;
  DROP TABLE dfc_on, dfc_off;
  IF diff <> 0 THEN
    RAISE EXCEPTION 'parity mismatch: %', diff;
  END IF;
  IF jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts")') THEN
    RAISE EXCEPTION 'base_facts stayed materialized: %', plan;
  END IF;
  IF NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') THEN
    RAISE EXCEPTION 'expected Sift Aggregate on inlined metrics: %', plan;
  END IF;
  RETURN 'ok';
END $$;

SELECT pg_temp.dfc_check();

-- Bad metric value and bad items shape must raise the same SQLSTATE as PostgreSQL.
CREATE FUNCTION pg_temp.dfc_state(enabled boolean) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE pg_temp.dfc_query();
  RETURN '00000';
EXCEPTION WHEN invalid_parameter_value OR invalid_text_representation THEN
  RETURN SQLSTATE;
END $$;

UPDATE dfc_facts SET metrics = '{"m1":"bad"}' WHERE id = 1;
SELECT 'bad_metrics' AS what, pg_temp.dfc_state(false) AS pg_state, pg_temp.dfc_state(true) AS sift_state;

DROP TABLE dfc_facts, dfc_links, dfc_units CASCADE;
