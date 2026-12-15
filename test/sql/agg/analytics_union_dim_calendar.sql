\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'UTC';
SET seq_page_cost = 10;
SET random_page_cost = 10;

CREATE TABLE t_entities (id int PRIMARY KEY, etype text);
CREATE TABLE t_group_members (group_id int, entity_id int);
CREATE TABLE t_channels (id int);
CREATE TABLE t_regions (code varchar(2) PRIMARY KEY);
CREATE TABLE t_facts (id int PRIMARY KEY, entity_id int, event_date date, source_id int, code varchar(2), doc jsonb, metrics jsonb);
INSERT INTO t_entities VALUES (1, 'type_a'), (2, 'type_a');
INSERT INTO t_group_members VALUES (10, 1), (10, 2);
INSERT INTO t_channels VALUES (1), (1), (NULL);
INSERT INTO t_regions VALUES ('aa');
INSERT INTO t_facts
SELECT i, 1 + i % 3, DATE '2024-07-01' + i % 730, i % 3,
       CASE i % 3 WHEN 1 THEN 'aa' WHEN 2 THEN 'bb' END,
       CASE WHEN i % 11 = 0 THEN '{"items":[]}' ELSE '{"items":[{"cat":"x","score":2},{"cat":"x","score":4}]}' END::jsonb,
       CASE WHEN i % 13 = 0 THEN '{}' ELSE '{"x":2,"y":4}' END::jsonb
FROM generate_series(1, 1024) i;
INSERT INTO t_facts VALUES (1025, 1, '300000-01-01', 1, 'aa', '{"items":[{"cat":"x","score":1}]}', '{"x":1}');
CREATE INDEX ON t_facts USING sift_col (id, entity_id, event_date, source_id, code, doc, metrics)
WITH (paths = 'doc.items[]{cat astext, score float8}, metrics.* float8');
VACUUM (FREEZE, ANALYZE) t_facts, t_entities, t_group_members, t_channels, t_regions;

CREATE FUNCTION pg_temp.rollup(dim text, grain text, dual boolean, bounded boolean DEFAULT true) RETURNS text LANGUAGE sql AS $body$
SELECT format($q$
WITH entities AS MATERIALIZED (SELECT id FROM t_entities),
periods(period, rng, shift) AS (VALUES
  ('a', daterange('2025-07-01', '2026-06-30', '[]'), interval '0 days'),
  ('b', daterange('2024-07-01', '2025-06-30', '[]'), interval '1 year')),
all_dates AS (%1$s),
base_facts AS (
  SELECT f.id, f.doc, f.metrics, 'a'::text AS period, %2$s AS dimension, %3$s AS bucket_date
  FROM t_facts f JOIN entities e ON f.entity_id = e.id
  WHERE f.event_date BETWEEN DATE '2025-07-01' AND DATE '2026-06-30'
  UNION ALL
  SELECT f.id, f.doc, f.metrics, 'b'::text, %2$s, %4$s
  FROM t_facts f JOIN entities e ON f.entity_id = e.id
  WHERE f.event_date >= DATE '2024-07-01' %5$s
),
mapped_items AS MATERIALIZED (
  SELECT f.id, f.period, f.dimension, f.bucket_date, i.cat, i.score
  FROM base_facts f CROSS JOIN LATERAL (
    SELECT cat, score FROM jsonb_to_recordset(f.doc -> 'items') i(cat text, score float8) WHERE score IS NOT NULL
  ) i
),
parsed_metrics AS (
  SELECT f.id, f.period, f.dimension, f.bucket_date, m.k, m.v::float8 AS score
  FROM base_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
),
perset_a AS (
  SELECT id, period, dimension, bucket_date, cat, min(score) AS score
  FROM mapped_items GROUP BY id, period, dimension, bucket_date, cat
),
perset_b AS (%6$s),
branch_a AS (
  SELECT d.period, d.bucket_date, p.dimension, p.cat, count(DISTINCT p.id) AS n, min(p.score) AS score,
         jsonb_build_array(d.period, d.bucket_date, p.dimension, p.cat) AS join_key
  FROM all_dates d LEFT JOIN perset_a p USING (period, bucket_date)
  GROUP BY d.period, d.bucket_date, p.dimension, p.cat
  ORDER BY join_key
),
agg_b AS (
  SELECT period, bucket_date, dimension, k, min(score) AS score FROM perset_b GROUP BY 1, 2, 3, 4
),
branch_b AS (
  SELECT d.period, d.bucket_date, p.dimension, p.k, p.score,
         jsonb_build_array(d.period, d.bucket_date, p.dimension, p.k) AS join_key
  FROM all_dates d LEFT JOIN agg_b p USING (period, bucket_date)
  ORDER BY join_key
)
SELECT a.period, a.bucket_date, a.dimension, a.cat, a.n, a.score,
       b.period AS period_b, b.bucket_date AS bucket_date_b, b.dimension AS dimension_b, b.k, b.score AS score_b
FROM branch_a a FULL JOIN branch_b b USING (join_key)
ORDER BY 1, 2, 3, 4, 7, 8, 9, 10
$q$,
CASE WHEN grain IS NULL THEN $$SELECT period, DATE '2025-07-01' AS bucket_date FROM periods$$ ELSE format($dates$
  SELECT period, d::date AS bucket_date FROM periods CROSS JOIN LATERAL generate_series(
    date_trunc(%1$L, lower(rng)::timestamp)::date + shift,
    date_trunc(%1$L, upper(rng) - interval '1 day')::date + shift, %2$L::interval) d
$dates$, grain, CASE grain WHEN 'quarter' THEN '3 months' ELSE '1 ' || grain END) END,
dim,
CASE WHEN grain IS NULL THEN $$DATE '2025-07-01'$$ ELSE format('date_trunc(%L, f.event_date)::date', grain) END,
CASE WHEN grain IS NULL THEN $$DATE '2025-07-01'$$ ELSE format('(date_trunc(%L, f.event_date)::date + interval ''1 year'')::date', grain) END,
CASE WHEN bounded THEN $$AND f.event_date <= DATE '2025-06-30'$$ ELSE '' END,
CASE WHEN dual THEN 'SELECT id, period, dimension, bucket_date, k, min(score) AS score FROM parsed_metrics GROUP BY 1, 2, 3, 4, 5 ORDER BY id'
     ELSE 'SELECT * FROM parsed_metrics' END);
$body$;

CREATE FUNCTION pg_temp.check_rollup(q text) RETURNS TABLE (inlined bool, item_agg bool, metric_agg bool, parity bool)
LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
  inlined := NOT jsonb_path_exists(plan,
    '$.** ? (@."CTE Name" == "base_facts" || @."CTE Name" == "mapped_items" || @."Node Type" == "Append")');
  item_agg := jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  metric_agg := jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') OR
                jsonb_array_length(jsonb_path_query_array(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')) >= 2;
  EXECUTE 'CREATE TEMP TABLE t_on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE t_off ON COMMIT DROP AS ' || q;
  SELECT NOT EXISTS ((TABLE t_on EXCEPT ALL TABLE t_off) UNION ALL (TABLE t_off EXCEPT ALL TABLE t_on)) INTO parity;
  DROP TABLE t_on, t_off;
  RETURN NEXT;
END $$;

SELECT label, c.*
FROM (VALUES
  ('int', $$CASE WHEN f.source_id IN (SELECT id FROM t_channels) THEN jsonb_build_object('id', f.source_id) END$$),
  ('boolean', $$jsonb_build_object('key', f.source_id IN (SELECT id FROM t_channels))$$),
  ('text', $$CASE WHEN f.code IN (SELECT code FROM t_regions) THEN jsonb_build_object('id', f.code) END$$),
  ('array', $$jsonb_build_array(CASE WHEN f.code IN (SELECT code FROM t_regions) THEN jsonb_build_object('id', f.code) END,
                               jsonb_build_object('id', f.source_id))$$)
) v(label, dim) CROSS JOIN LATERAL pg_temp.check_rollup(pg_temp.rollup(dim, NULL, false)) c
ORDER BY label;

SELECT grain, dual, c.*
FROM unnest(ARRAY['day', 'week', 'month', 'quarter', 'year']) g(grain)
CROSS JOIN (VALUES (false), (true)) d(dual)
CROSS JOIN LATERAL pg_temp.check_rollup(pg_temp.rollup($$jsonb_build_object('id', f.source_id)$$, grain, dual)) c
ORDER BY grain, dual;

SET timezone = 'GMT167';
SELECT * FROM pg_temp.check_rollup(pg_temp.rollup(
  $$CASE WHEN f.source_id IN (SELECT id FROM t_channels) THEN jsonb_build_object('id', f.source_id) END$$, 'month', true));
SET timezone = 'UTC';

CREATE FUNCTION pg_temp.periodic_rollup(
  grain text,
  dual boolean,
  spine_mode text DEFAULT 'target_srf',
  perset text DEFAULT 'none',
  yoy boolean DEFAULT true,
  bounded boolean DEFAULT true,
  shift_iv text DEFAULT '0 day',
  branch_order boolean DEFAULT true
) RETURNS text LANGUAGE sql AS $body$
SELECT format($q$
WITH _props AS MATERIALIZED (SELECT id, 'p'::text AS set, etype FROM t_entities),
_with_perset AS MATERIALIZED (
  %s
),
selected_entities AS MATERIALIZED (SELECT * FROM _with_perset),
periods AS (SELECT * FROM (VALUES
  ('current', daterange('2025-07-01', '2026-06-30', '[]'), CAST(%L AS interval))
  %s
) AS p(period, range, interval)),
all_dates AS (%s),
base_facts AS (%s),
mapped_items AS MATERIALIZED (
  SELECT f.id, %s f.bucket_period AS period, f.dimension, f.bucket_date, f.bucket_label, i.cat, i.score
  FROM base_facts f CROSS JOIN LATERAL (
    SELECT cat, score FROM jsonb_to_recordset(f.doc -> 'items') i(cat text, score float8) WHERE score IS NOT NULL
  ) i
),
parsed_metrics AS (
  SELECT f.id, %s f.bucket_period AS period, f.dimension, f.bucket_date, f.bucket_label, m.k, m.v::float8 AS score
  FROM base_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
),
perset_a AS (
  SELECT id, %s period, dimension, bucket_date, bucket_label, cat, min(score) AS score
  FROM mapped_items GROUP BY id, %s period, dimension, bucket_date, bucket_label, cat
),
perset_b AS (%s),
branch_a AS (
  SELECT d.period, d.date AS bucket_date, d.bucket_label, %s p.dimension, p.cat, count(DISTINCT p.id) AS n, min(p.score) AS score,
         jsonb_build_array(d.period, d.date, d.bucket_label, %s p.dimension, p.cat) AS join_key
  FROM all_dates d LEFT JOIN perset_a p ON p.period = d.period AND p.bucket_date = d.date AND p.bucket_label IS NOT DISTINCT FROM d.bucket_label
  GROUP BY %s
  %s
),
agg_b AS (
  SELECT period, bucket_date, bucket_label, %s dimension, k, min(score) AS score
  FROM perset_b
  GROUP BY %s
),
branch_b AS (
  SELECT d.period, d.date AS bucket_date, d.bucket_label, %s p.dimension, p.k, p.score,
         jsonb_build_array(d.period, d.date, d.bucket_label, %s p.dimension, p.k) AS join_key
  FROM all_dates d LEFT JOIN agg_b p ON p.period = d.period AND p.bucket_date = d.date AND p.bucket_label IS NOT DISTINCT FROM d.bucket_label
  %s
)
SELECT a.period, a.bucket_date, %s a.dimension, a.cat, a.n, a.score,
       b.period AS period_b, b.bucket_date AS bucket_date_b, %s b.dimension AS dimension_b, b.k, b.score AS score_b
FROM branch_a a FULL JOIN branch_b b USING (join_key)
ORDER BY 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11
$q$,
CASE perset
  WHEN 'group' THEN $$SELECT g.group_id, g.entity_id AS id, 'group'::text AS set, e.etype FROM t_group_members g JOIN _props e ON e.id = g.entity_id$$
  ELSE $$SELECT id, set, etype FROM _props$$
END,
shift_iv,
CASE WHEN yoy THEN $$, ('current-1', daterange('2024-07-01', '2025-06-30', '[]'), CAST('1 year' AS interval))$$ ELSE '' END,
CASE spine_mode
  WHEN 'values' THEN $$SELECT * FROM (VALUES ('current'::text, DATE '2025-07-01', NULL::jsonb), ('current-1'::text, DATE '2025-08-01', NULL::jsonb)) AS v(period, date, bucket_label)$$
  WHEN 'lateral' THEN format($$
    SELECT period, CAST(d AS date) AS date, CAST(NULL AS jsonb) AS bucket_label
    FROM periods CROSS JOIN LATERAL generate_series(
      (CAST(date_trunc(%1$L, CAST(lower(range) AS date)) AS date) + interval),
      (CAST(date_trunc(%1$L, CAST((upper(range) - CAST('1 day' AS interval)) AS date)) AS date) + interval),
      CAST(%2$L AS interval)
    ) d
  $$, grain, CASE grain WHEN 'quarter' THEN '3 months' ELSE '1 ' || grain END)
  ELSE format($$
    SELECT period,
      CAST(generate_series(
        (CAST(date_trunc(%1$L, CAST(lower(range) AS date)) AS date) + interval),
        (CAST(date_trunc(%1$L, CAST((upper(range) - CAST('1 day' AS interval)) AS date)) AS date) + interval),
        CAST(%2$L AS interval)
      ) AS date) AS date,
      CAST(NULL AS jsonb) AS bucket_label
    FROM periods
  $$, grain, CASE grain WHEN 'quarter' THEN '3 months' ELSE '1 ' || grain END)
END,
CASE WHEN yoy THEN format($$
  SELECT f.id, f.entity_id, f.source_id, f.metrics, f.doc, 'current'::text AS bucket_period, %1$s e.set, e.etype,
         CAST(CAST(date_trunc(%2$L, f.event_date) AS date) AS date) AS bucket_date,
         NULL::jsonb AS bucket_label, jsonb_build_object('id', f.source_id) AS dimension
  FROM t_facts f JOIN selected_entities e ON e.id = f.entity_id
  WHERE f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
  UNION ALL
  SELECT f.id, f.entity_id, f.source_id, f.metrics, f.doc, 'current-1'::text AS bucket_period, %1$s e.set, e.etype,
         CAST((CAST(date_trunc(%2$L, f.event_date) AS date) + CAST('1 year' AS interval)) AS date) AS bucket_date,
         NULL::jsonb AS bucket_label, jsonb_build_object('id', f.source_id) AS dimension
  FROM t_facts f JOIN selected_entities e ON e.id = f.entity_id
  WHERE f.event_date >= '2024-07-01' %3$s
$$,
CASE perset WHEN 'group' THEN 'e.group_id,' ELSE '' END,
grain,
CASE WHEN bounded THEN $$AND f.event_date <= '2025-06-30'$$ ELSE '' END)
ELSE format($$
  SELECT f.id, f.entity_id, f.source_id, f.metrics, f.doc, 'current'::text AS bucket_period, %1$s e.set, e.etype,
         CAST(CAST(date_trunc(%2$L, f.event_date) AS date) AS date) AS bucket_date,
         NULL::jsonb AS bucket_label, jsonb_build_object('id', f.source_id) AS dimension
  FROM t_facts f JOIN selected_entities e ON e.id = f.entity_id
  WHERE f.event_date >= '2025-07-01' %3$s
$$,
CASE perset WHEN 'group' THEN 'e.group_id,' ELSE '' END,
grain,
CASE WHEN bounded THEN $$AND f.event_date <= '2026-06-30'$$ ELSE '' END)
END,
CASE perset WHEN 'group' THEN 'f.group_id, f.set, f.etype,' WHEN 'property' THEN 'f.entity_id, f.set, f.etype,' ELSE '' END,
CASE perset WHEN 'group' THEN 'f.group_id, f.set, f.etype,' WHEN 'property' THEN 'f.entity_id, f.set, f.etype,' ELSE '' END,
CASE perset WHEN 'group' THEN 'group_id, set, etype,' WHEN 'property' THEN 'entity_id, set, etype,' ELSE '' END,
CASE perset WHEN 'group' THEN 'group_id, set, etype,' WHEN 'property' THEN 'entity_id, set, etype,' ELSE '' END,
CASE WHEN dual THEN format(
  'SELECT id, %s period, dimension, bucket_date, bucket_label, k, min(score) AS score FROM parsed_metrics GROUP BY id, %s period, dimension, bucket_date, bucket_label, k ORDER BY id',
  CASE perset WHEN 'group' THEN 'group_id, set, etype,' WHEN 'property' THEN 'entity_id, set, etype,' ELSE '' END,
  CASE perset WHEN 'group' THEN 'group_id, set, etype,' WHEN 'property' THEN 'entity_id, set, etype,' ELSE '' END)
  ELSE 'SELECT * FROM parsed_metrics' END,
CASE perset WHEN 'group' THEN 'p.group_id, p.set, p.etype,' WHEN 'property' THEN 'p.entity_id, p.set, p.etype,' ELSE '' END,
CASE perset WHEN 'group' THEN 'p.group_id, p.set, p.etype,' WHEN 'property' THEN 'p.entity_id, p.set, p.etype,' ELSE '' END,
CASE perset
  WHEN 'group' THEN 'GROUPING SETS ((d.period, d.date, d.bucket_label, p.group_id, p.set, p.etype, p.dimension, p.cat), (d.period, d.date, d.bucket_label, p.set, p.dimension, p.cat))'
  WHEN 'property' THEN 'GROUPING SETS ((d.period, d.date, d.bucket_label, p.entity_id, p.set, p.etype, p.dimension, p.cat), (d.period, d.date, d.bucket_label, p.set, p.dimension, p.cat))'
  ELSE 'd.period, d.date, d.bucket_label, p.dimension, p.cat' END,
CASE WHEN branch_order THEN 'ORDER BY join_key' ELSE '' END,
CASE perset WHEN 'group' THEN 'group_id, set, etype,' WHEN 'property' THEN 'entity_id, set, etype,' ELSE '' END,
CASE perset
  WHEN 'group' THEN 'GROUPING SETS ((period, bucket_date, bucket_label, group_id, set, etype, dimension, k), (period, bucket_date, bucket_label, set, dimension, k))'
  WHEN 'property' THEN 'GROUPING SETS ((period, bucket_date, bucket_label, entity_id, set, etype, dimension, k), (period, bucket_date, bucket_label, set, dimension, k))'
  ELSE 'period, bucket_date, bucket_label, dimension, k' END,
CASE perset WHEN 'group' THEN 'p.group_id, p.set, p.etype,' WHEN 'property' THEN 'p.entity_id, p.set, p.etype,' ELSE '' END,
CASE perset WHEN 'group' THEN 'p.group_id, p.set, p.etype,' WHEN 'property' THEN 'p.entity_id, p.set, p.etype,' ELSE '' END,
CASE WHEN branch_order THEN 'ORDER BY join_key' ELSE '' END,
CASE perset WHEN 'group' THEN 'a.group_id, a.set,' WHEN 'property' THEN 'a.entity_id, a.set,' ELSE '' END,
CASE perset WHEN 'group' THEN 'b.group_id AS group_id_b, b.set AS set_b,' WHEN 'property' THEN 'b.entity_id AS entity_id_b, b.set AS set_b,' ELSE '' END
);
$body$;

SELECT grain, dual, c.*
FROM unnest(ARRAY['day', 'week', 'month', 'quarter', 'year']) g(grain)
CROSS JOIN (VALUES (false), (true)) d(dual)
CROSS JOIN LATERAL pg_temp.check_rollup(pg_temp.periodic_rollup(grain, dual)) c
ORDER BY grain, dual;

SET timezone = 'America/Sao_Paulo';
SELECT label, c.*
FROM (VALUES
  ('target_srf_month_dual_f', pg_temp.periodic_rollup('month', false)),
  ('target_srf_month_dual_t', pg_temp.periodic_rollup('month', true)),
  ('values_spine_date_trunc', pg_temp.periodic_rollup('month', true, 'values')),
  ('lateral_sao_paulo', pg_temp.periodic_rollup('month', true, 'lateral')),
  ('single_period', pg_temp.periodic_rollup('month', true, 'target_srf', 'none', false)),
  ('perset_property', pg_temp.periodic_rollup('month', true, 'target_srf', 'property')),
  ('perset_group_dual_f', pg_temp.periodic_rollup('month', false, 'target_srf', 'group')),
  ('perset_group_dual_t', pg_temp.periodic_rollup('month', true, 'target_srf', 'group'))
) v(label, q) CROSS JOIN LATERAL pg_temp.check_rollup(q) c
ORDER BY label;
SET timezone = 'UTC';

SELECT label, c.*
FROM (VALUES
  ('unsorted_branch_day', pg_temp.periodic_rollup('day', true, 'target_srf', 'none', true, true, '0 day', false)),
  ('unsorted_branch_perset_group', pg_temp.periodic_rollup('month', true, 'target_srf', 'group', true, true, '0 day', false))
) v(label, q) CROSS JOIN LATERAL pg_temp.check_rollup(q) c
ORDER BY label;

CREATE FUNCTION pg_temp.query_state(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN datetime_field_overflow OR division_by_zero THEN
  RETURN SQLSTATE;
END $$;

INSERT INTO t_channels VALUES (0);
SELECT label, sift_helpers.plan_text(q, false) ~ 'CTE Scan on base_facts' AS materialized,
       pg_temp.query_state(q, true) AS enabled, pg_temp.query_state(q, false) AS disabled
FROM (VALUES
  ('unbounded', pg_temp.rollup('NULL::jsonb', 'month', false, false)),
  ('unbounded_target_srf', pg_temp.periodic_rollup('month', false, 'target_srf', 'none', true, false)),
  ('overflow_periods_target_srf', pg_temp.periodic_rollup('month', false, 'target_srf', 'none', true, true, '1000000 years')),
  ('overflow_periods_lateral', pg_temp.periodic_rollup('month', false, 'lateral', 'none', true, true, '1000000 years')),
  ('correlated lookup', pg_temp.rollup(
     $$CASE WHEN f.source_id IN (SELECT id / f.source_id FROM t_channels) THEN jsonb_build_object('id', f.source_id) END$$, NULL, false)),
  ('raising lookup', pg_temp.rollup(
     $$CASE WHEN f.source_id IN (SELECT 1 / id FROM t_channels) THEN jsonb_build_object('id', f.source_id) END$$, NULL, false))
) v(label, q)
ORDER BY label;

DROP TABLE t_facts, t_regions, t_channels, t_group_members, t_entities;
DROP EXTENSION pg_sift_helpers;
\pset format aligned
RESET random_page_cost;
RESET seq_page_cost;
RESET timezone;
RESET jit;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
