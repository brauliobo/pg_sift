\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET enable_memoize = off;
SET enable_nestloop = off;

CREATE TABLE t_entities (id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE t_group_members (entity_id int PRIMARY KEY, group_id int);
CREATE TABLE t_locales (code text PRIMARY KEY, name text);
CREATE TABLE t_lmap (etype text, cat text, sub text, mapped_cat text, PRIMARY KEY (etype, cat, sub));
CREATE TABLE t_facts (id int PRIMARY KEY, entity_id int, day date, deleted_at date, doc jsonb, metrics jsonb, composition int);
INSERT INTO t_entities VALUES (1, 'a'), (2, 'b'), (3, 'b');
INSERT INTO t_group_members VALUES (1, 1), (2, 1), (3, 2);
INSERT INTO t_locales VALUES ('a', 'x'), ('b', 'a'), ('c', 'c');
INSERT INTO t_lmap VALUES ('a', 'x', 'a', 'k'), ('b', 'x', 'a', 'j'), ('b', 'y', 'a', 'k');
INSERT INTO t_facts
SELECT i, 1 + i % 3, date '2025-01-01' + i % 32, NULL,
       jsonb_build_object('lang', chr(97 + i % 3), 'items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'pol', CASE WHEN i % 5 = 0 THEN 'x' ELSE 'y' END, 'score', 1),
         jsonb_build_object('cat', 'y', 'sub', 'a', 'pol', 'y', 'score', 2))),
       jsonb_build_object('k', 9 + i % 2, 'j', 4), i % 4
FROM generate_series(0, 1023) i;
CREATE INDEX t_facts_col ON t_facts USING sift_col (id, entity_id, day, deleted_at, doc, metrics, composition)
WITH (key_order = 'entity_id, day',
      paths = 'metrics.* float8, doc.lang astext, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}');
VACUUM (FREEZE, ANALYZE) t_facts, t_entities, t_group_members, t_locales, t_lmap;

CREATE FUNCTION pg_temp.items(doc text, etype text DEFAULT NULL) RETURNS text LANGUAGE sql AS $$
  SELECT format($q$
    SELECT %s AS cat, o.sub, o.pol, o.score
    FROM LATERAL (
      SELECT cat, sub, pol, score
      FROM jsonb_to_recordset(%s['items']) AS i(cat text, sub text, pol text, score float8)
    ) o %s
  $q$, CASE WHEN etype IS NULL THEN 'o.cat'
            ELSE format('CASE WHEN jsonb_exists(%s, ''mapped'') THEN o.cat ELSE m.mapped_cat END', doc) END, doc,
    CASE WHEN etype IS NULL THEN '' ELSE format($m$
      LEFT JOIN LATERAL (
        SELECT mapped_cat FROM t_lmap m
        WHERE m.etype = %s AND m.cat = o.cat AND m.sub = o.sub AND m.mapped_cat IS NOT NULL
        LIMIT 1
      ) m ON true
    $m$, etype) END);
$$;

CREATE FUNCTION pg_temp.rollup(shape text, pred text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  join_entities bool := shape <> 'metrics' OR pred IN ('mapped', 'mapped pol');
  from_sql text := 't_facts f';
  filter_sql text;
  base text;
BEGIN
  IF join_entities THEN
    from_sql := from_sql || ' JOIN entities e ON e.id = f.entity_id';
  END IF;
  IF pred = 'lang' THEN
    from_sql := from_sql || ' JOIN t_locales l ON l.code = (f.doc->>''lang'')';
  END IF;
  filter_sql := CASE pred
    WHEN 'cast' THEN $q$(f.metrics->>'k')::float8 = 10$q$
    WHEN 'raw' THEN format('EXISTS (SELECT * FROM LATERAL (%s) o WHERE o.pol IN (''x''))', pg_temp.items('f.doc'))
    WHEN 'mapped' THEN format('EXISTS (SELECT * FROM LATERAL (%s) o WHERE o.cat IN (''k''))', pg_temp.items('f.doc', 'e.etype'))
    WHEN 'mapped pol' THEN format('EXISTS (SELECT * FROM LATERAL (%s) o WHERE o.cat IN (''k'') AND o.pol IN (''x''))',
      pg_temp.items('f.doc', 'e.etype'))
    WHEN 'lang' THEN $q$(l.code IN ('a') OR l.name IN ('a'))$q$
    WHEN 'composition' THEN $q$(f.composition IN (1, 2) OR (f.composition IS NULL AND f.entity_id IN (1, 2)))$q$
    ELSE 'true' END;
  SELECT string_agg(format($q$
    SELECT f.id, f.entity_id, f.doc, f.metrics, %L::text AS p%s
    FROM %s
    WHERE f.deleted_at IS NULL AND f.day BETWEEN %L::date AND %L::date
      AND f.entity_id IN (SELECT entity_id FROM selected) AND %s
  $q$, p, CASE WHEN join_entities THEN ', e.etype' ELSE '' END, from_sql, lo, hi, filter_sql), ' UNION ALL ' ORDER BY p)
  INTO base FROM (VALUES ('a', '2025-01-01', '2025-01-16'), ('b', '2025-01-17', '2025-02-01')) ranges(p, lo, hi);
  RETURN $q$
    WITH selected AS MATERIALIZED (SELECT entity_id FROM t_group_members WHERE group_id = 1),
    entities AS MATERIALIZED (SELECT * FROM t_entities),
  $q$ || 'base_facts AS (' || base || ')' ||
  CASE WHEN shape <> 'items' THEN $q$,
    parsed_metrics AS (
      SELECT f.p, m.key AS cat, (m.value #>> '{}')::float8 AS val
      FROM base_facts f CROSS JOIN LATERAL jsonb_each(f.metrics) m
    ),
    metrics_rollup AS (SELECT p, cat, avg(val) AS score FROM parsed_metrics GROUP BY 1, 2)
  $q$ ELSE '' END ||
  CASE WHEN shape <> 'metrics' THEN format($q$,
    mapped_items AS MATERIALIZED (
      SELECT f.id, f.entity_id, f.p, i.* FROM base_facts f CROSS JOIN LATERAL (%s) i
    ),
    per_fact AS (
      SELECT id, p, cat, sub, avg(score) AS score, count(*) AS n
      FROM mapped_items WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
      UNION ALL
      SELECT id, p, cat, NULL::text, avg(score), count(*)
      FROM mapped_items WHERE cat IS NOT NULL GROUP BY 1, 2, 3
      UNION ALL
      SELECT id, p, NULL::text, NULL::text, avg(score), count(*)
      FROM mapped_items GROUP BY 1, 2
    ),
    items_rollup AS (SELECT p, coalesce(cat, 'j') AS cat, sub, avg(score) AS score, sum(n) AS n FROM per_fact GROUP BY p, per_fact.cat, sub)
  $q$, pg_temp.items('f.doc', 'f.etype')) ELSE '' END ||
  CASE shape
    WHEN 'metrics' THEN 'SELECT * FROM metrics_rollup'
    WHEN 'items' THEN 'SELECT * FROM items_rollup'
    ELSE 'SELECT a.*, m.p AS mp, m.cat AS mc, m.score AS ms FROM items_rollup a FULL JOIN metrics_rollup m ON a.p = m.p AND a.cat = m.cat' END;
END $$;

CREATE FUNCTION pg_temp.check_rollup(q text, shape text, want_scans bool, want_stored_map bool DEFAULT false) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  enabled bool;
  rows jsonb;
  pg_rows jsonb;
  state text;
  pg_state text;
BEGIN
  FOREACH enabled IN ARRAY ARRAY[false, true] LOOP
    PERFORM set_config('sift.enable_agg', enabled::text, true);
    PERFORM set_config('sift.enable_col_scan', enabled::text, true);
    IF enabled AND want_scans THEN
      EXECUTE CASE WHEN want_stored_map THEN 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) '
                   ELSE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' END || q INTO plan;
      IF (shape <> 'items' AND NOT jsonb_path_exists(plan,
            '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" || @."Custom Plan Provider" == "Sift Scope Aggregate")'))
         OR (shape <> 'metrics' AND NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")'))
         OR jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts" || @."CTE Name" == "mapped_items")') THEN
        RAISE EXCEPTION 'unexpected % plan: %', shape, plan;
      END IF;
      IF want_stored_map AND NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" &&
          @."Expanded Value Source" == "metrics.*.value" && @."Actual Loops" > 0 && @."Rows Reread From Heap" == 0)') THEN
        RAISE EXCEPTION 'stored map lane did not execute for %: %', shape, plan;
      END IF;
    END IF;
    BEGIN
      EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (%s) r', q) INTO rows;
      state := '00000';
    EXCEPTION WHEN data_exception THEN
      state := SQLSTATE;
    END;
    IF NOT enabled THEN
      pg_rows := rows;
      pg_state := state;
    ELSIF state IS DISTINCT FROM pg_state OR (state = '00000' AND rows IS DISTINCT FROM pg_rows) THEN
      RAISE EXCEPTION 'rollup parity: PostgreSQL %, Sift %', pg_state, state;
    END IF;
  END LOOP;
  RETURN state;
END $$;

SELECT shape, pred, pg_temp.check_rollup(pg_temp.rollup(shape, pred), shape, pred IN ('true', 'lang', 'composition')) AS state
FROM (VALUES ('metrics'), ('items'), ('both')) shapes(shape)
CROSS JOIN (VALUES ('true'), ('cast'), ('raw'), ('mapped'), ('mapped pol'), ('lang'), ('composition')) preds(pred)
ORDER BY shape, pred;

RESET sift.agg_force;
RESET enable_memoize;
RESET enable_nestloop;
RESET max_parallel_workers_per_gather;
SELECT shape, pred, pg_temp.check_rollup(pg_temp.rollup(shape, pred), shape, true, want_stored_map => true) AS state
FROM (VALUES ('both'), ('metrics')) shapes(shape)
CROSS JOIN (VALUES ('lang'), ('composition')) preds(pred)
ORDER BY shape, pred;
SET sift.agg_force = on;
SET enable_memoize = off;
SET enable_nestloop = off;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION pg_temp.check_error(shape text, pred text, input text, pos text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  state text;
BEGIN
  UPDATE t_facts SET
    day = CASE WHEN pos = 'outside' THEN DATE '2024-01-01' WHEN pos = 'second' THEN DATE '2025-01-18' ELSE day END,
    entity_id = CASE WHEN pos = 'orphan' THEN 99 WHEN pos = 'unselected' THEN 3 ELSE entity_id END,
    deleted_at = CASE WHEN pos = 'deleted' THEN day ELSE deleted_at END,
    doc = CASE input
      WHEN 'array' THEN jsonb_set(doc, '{items}', '{}')
      WHEN 'record' THEN jsonb_set(doc, '{items}', '[null]')
      WHEN 'score' THEN jsonb_set(doc, '{items,0,score}', '"bad"')
      ELSE doc END,
    metrics = CASE input
      WHEN 'object' THEN '[]'::jsonb
      WHEN 'key' THEN jsonb_set(metrics, '{k}', '"bad"')
      WHEN 'value' THEN jsonb_set(metrics, '{j}', '"bad"')
      ELSE metrics END
  WHERE id = 1;
  state := pg_temp.check_rollup(pg_temp.rollup(shape, pred), shape, false);
  RAISE SQLSTATE 'P0002' USING MESSAGE = state;
EXCEPTION WHEN no_data_found THEN
  RETURN SQLERRM;
END $$;

-- Positions are first period, second period, out of range, deleted, unselected, and orphaned.
SELECT shape, pred, input, string_agg(pg_temp.check_error(shape, pred, input, pos), ' ' ORDER BY n) AS states
FROM (VALUES ('metrics'), ('items'), ('both')) shapes(shape)
CROSS JOIN (VALUES ('cast'), ('raw'), ('mapped'), ('mapped pol'), ('lang'), ('composition')) preds(pred)
CROSS JOIN (VALUES ('array'), ('record'), ('score'), ('object'), ('key'), ('value')) inputs(input)
CROSS JOIN (VALUES (1, 'first'), (2, 'second'), (3, 'outside'), (4, 'deleted'), (5, 'unselected'), (6, 'orphan')) positions(n, pos)
GROUP BY shape, pred, input ORDER BY shape, pred, input;

BEGIN;
UPDATE t_facts
SET metrics = CASE id WHEN 1 THEN '{"k":10,"j":"1e10000"}'::jsonb ELSE '{"k":"bad"}' END
WHERE id IN (1, 16);
SELECT pg_temp.check_rollup(pg_temp.rollup('metrics', 'cast'), 'metrics', false) AS first_state;
ROLLBACK;

BEGIN;
UPDATE t_facts SET metrics = '{"j":"bad"}' WHERE id = 10;
UPDATE t_facts SET doc = '{"items":{}}' WHERE id = 16;
SELECT pg_temp.check_rollup(pg_temp.rollup('metrics', 'raw'), 'metrics', false) AS first_state;
ROLLBACK;

BEGIN;
UPDATE t_facts SET metrics = '{"j":"bad"}' WHERE id = 1;
UPDATE t_facts SET doc = '{"items":{}}' WHERE id = 18;
SELECT pg_temp.check_rollup(pg_temp.rollup('metrics', 'mapped'), 'metrics', false) AS first_state;
ROLLBACK;

BEGIN;
UPDATE t_facts SET metrics = '{"j":"bad"}' WHERE id = 15;
UPDATE t_facts SET doc = '{"items":{}}' WHERE id = 16;
SELECT pg_temp.check_rollup(pg_temp.rollup('metrics', 'mapped pol'), 'metrics', false) AS first_state;
ROLLBACK;

DROP TABLE t_facts;
RESET sift.agg_force;
RESET enable_memoize;
RESET enable_nestloop;
RESET max_parallel_workers_per_gather;

CREATE TABLE t_rmap (source_id int, metric text, mapped_cat text, mapped_sub text, PRIMARY KEY (source_id, metric));
CREATE TABLE t_full_facts (id int PRIMARY KEY, entity_id int NOT NULL, source_id int NOT NULL, event_date date NOT NULL, deleted_at timestamp, doc jsonb, metrics jsonb, comp text);
INSERT INTO t_rmap VALUES (1, 'k', 'k', 'sa'), (2, 'k', 'k', 'sa');
INSERT INTO t_full_facts
SELECT i, 1 + i % 3, 1 + i % 2,
       CASE WHEN i % 2 = 0 THEN DATE '2025-07-01' + (i % 180) ELSE DATE '2024-07-01' + (i % 180) END,
       NULL,
       jsonb_build_object('lang', chr(97 + i % 3), 'items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'pol', CASE WHEN i % 5 = 0 THEN 'pos' ELSE 'neg' END, 'score', 6 + i % 4),
         jsonb_build_object('cat', 'y', 'sub', 'a', 'pol', 'pos', 'score', 8 + i % 3))),
       jsonb_build_object('k', 9 + i % 2, 'j', 4 + i % 3),
       (ARRAY['pair', 'pairs', 'solo', 'group'])[1 + i % 4]
FROM generate_series(1, 1024) i;
CREATE INDEX t_full_facts_col ON t_full_facts USING sift_col (id, entity_id, source_id, event_date, deleted_at, doc, metrics, comp)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, doc.lang astext, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'metrics.*: [6.0, 8.0]; doc.items[].score: [6.0, 8.0]');
VACUUM (FREEZE, ANALYZE) t_full_facts, t_rmap;

CREATE FUNCTION pg_temp.full_rollup(mode text, per_mode text) RETURNS text LANGUAGE sql AS $$
SELECT format($q$
WITH
  selected_entities AS MATERIALIZED (
    SELECT e.id, e.etype, 'base'::text AS set, jsonb_build_object('id', e.id) AS perset
    FROM t_entities e
    WHERE e.id IN (SELECT entity_id FROM t_group_members WHERE group_id = 1)
  ),
  periods(period, range, shift) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), interval '0 year'),
           ('current-1', daterange('2024-07-01', '2025-06-30', '[]'), interval '1 year')
  ),
  all_dates AS (%3$s),
  base_facts AS (
    SELECT f.id, f.entity_id, f.source_id, f.metrics, f.doc,
           'current'::text AS bucket_period, e.set, e.etype,
           %4$s AS bucket_date, NULL::jsonb AS bucket_label, NULL::jsonb AS dimension
    FROM t_full_facts f
    JOIN selected_entities e ON e.id = f.entity_id
    %1$s
    WHERE f.deleted_at IS NULL AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
      AND %2$s
    UNION ALL
    SELECT f.id, f.entity_id, f.source_id, f.metrics, f.doc,
           'current-1'::text AS bucket_period, e.set, e.etype,
           %5$s AS bucket_date, NULL::jsonb AS bucket_label, NULL::jsonb AS dimension
    FROM t_full_facts f
    JOIN selected_entities e ON e.id = f.entity_id
    %1$s
    WHERE f.deleted_at IS NULL AND f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'
      AND %2$s
  ),
  mapped_items AS MATERIALIZED (
    SELECT f.id, f.entity_id, f.bucket_period, f.set, f.bucket_date, f.bucket_label, f.dimension,
           mi.cat, mi.sub, mi.pol, mi.score
    FROM base_facts f
    JOIN LATERAL (
      SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN o.cat ELSE m.mapped_cat END AS cat,
             CASE WHEN jsonb_exists(f.doc, 'mapped') THEN o.sub ELSE m.mapped_sub END AS sub,
             o.pol, o.score
      FROM LATERAL (
        SELECT cat, sub, pol, score FROM jsonb_to_recordset(f.doc['items']) AS i(cat text, sub text, pol text, score float8)
      ) o
      LEFT JOIN LATERAL (
        SELECT mapped_cat, NULL::text AS mapped_sub FROM t_lmap m
        WHERE m.etype = f.etype AND m.cat = o.cat AND m.sub = o.sub AND m.mapped_cat IS NOT NULL
        LIMIT 1
      ) m ON true
    ) mi ON true
  ),
  arms AS (
    SELECT id, entity_id, bucket_period, set, bucket_date, bucket_label, dimension, cat, sub,
           avg(score) AS score, count(*) FILTER (WHERE pol = 'pos') AS pos_cnt, count(*) AS cnt
    FROM mapped_items WHERE cat IS NOT NULL GROUP BY 1,2,3,4,5,6,7,8,9
    UNION ALL
    SELECT id, entity_id, bucket_period, set, bucket_date, bucket_label, dimension, cat, NULL::text,
           avg(score), count(*) FILTER (WHERE pol = 'pos'), count(*)
    FROM mapped_items WHERE cat IS NOT NULL GROUP BY 1,2,3,4,5,6,7,8
    UNION ALL
    SELECT id, entity_id, bucket_period, set, bucket_date, bucket_label, dimension, NULL::text, NULL::text,
           avg(score), count(*) FILTER (WHERE pol = 'pos'), count(*)
    FROM mapped_items GROUP BY 1,2,3,4,5,6,7
  ),
  branch_a AS (
    SELECT coalesce(cat, 'overall') AS cat, sub, set, entity_id, period, date, season, dimension,
           avg(score) AS value, count(DISTINCT id) AS n_facts, sum(pos_cnt) AS pos_cnt, sum(cnt) AS cnt
    FROM (
      SELECT a.*, d.date, d.period, d.season
      FROM all_dates d
      LEFT JOIN arms a ON a.bucket_period = d.period %6$s
    ) x
    GROUP BY GROUPING SETS (
      (cat, sub, set, entity_id, period, date, season, dimension),
      (cat, sub, set, period, date, season, dimension),
      (cat, sub, entity_id, period, date, season, dimension)
    )
  ),
  parsed_metrics AS (
    SELECT f.id, f.entity_id, f.bucket_period AS period, f.set, f.bucket_date AS date, f.bucket_label AS season, f.dimension,
           coalesce(rm.mapped_cat, split_part(m.key, '_', 1)) AS cat,
           coalesce(rm.mapped_sub, nullif(split_part(m.key, '_', 2), '')) AS sub,
           (m.value #>> '{}')::float8 AS val
    FROM base_facts f
    CROSS JOIN LATERAL jsonb_each(f.metrics) m
    LEFT JOIN t_rmap rm ON rm.source_id = f.source_id AND rm.metric = m.key
  ),
  branch_b_agg AS (
    SELECT coalesce(cat, 'overall') AS cat, sub, set, entity_id, period, date, season, dimension,
           avg(val) AS value, count(DISTINCT id) AS n_facts
    FROM parsed_metrics
    GROUP BY GROUPING SETS (
      (cat, sub, set, entity_id, period, date, season, dimension),
      (cat, sub, set, period, date, season, dimension),
      (cat, sub, entity_id, period, date, season, dimension)
    )
  ),
  branch_b AS (
    SELECT m.cat, m.sub, m.set, m.entity_id, d.period, d.date, d.season, m.dimension,
           m.value, coalesce(m.n_facts, 0) AS n_facts
    FROM all_dates d
    LEFT JOIN branch_b_agg m ON m.period = d.period %7$s
  ),
  joined AS (
    SELECT coalesce(a.cat, b.cat) AS cat, coalesce(a.sub, b.sub) AS sub,
           coalesce(a.set, b.set) AS set, coalesce(a.entity_id, b.entity_id) AS entity_id,
           coalesce(a.period, b.period) AS period, coalesce(a.date, b.date) AS date,
           coalesce(a.season, b.season) AS season, coalesce(a.dimension, b.dimension) AS dimension,
           coalesce((coalesce(a.value * a.n_facts, 0) + coalesce(b.value * b.n_facts, 0)) / nullif(coalesce(a.n_facts, 0) + coalesce(b.n_facts, 0), 0), a.value, b.value) AS value,
           coalesce(b.n_facts, a.n_facts) AS n_facts,
           a.value AS a_value, a.n_facts AS a_n_facts,
           b.value AS b_value, b.n_facts AS b_n_facts,
           a AS a_rec, b AS b_rec
    FROM branch_a a
    FULL JOIN branch_b b ON a.cat = b.cat
      AND coalesce(a.sub, '') = coalesce(b.sub, '') AND (a.sub IS NULL) = (b.sub IS NULL)
      AND coalesce(a.set, '') = coalesce(b.set, '') AND (a.set IS NULL) = (b.set IS NULL)
      AND coalesce(a.entity_id, 0) = coalesce(b.entity_id, 0) AND (a.entity_id IS NULL) = (b.entity_id IS NULL)
      AND a.period = b.period
      AND coalesce(a.date, date '0001-01-01') = coalesce(b.date, date '0001-01-01') AND (a.date IS NULL) = (b.date IS NULL)
      AND coalesce(a.season, 'null'::jsonb) = coalesce(b.season, 'null'::jsonb) AND (a.season IS NULL) = (b.season IS NULL)
      AND coalesce(a.dimension, 'null'::jsonb) = coalesce(b.dimension, 'null'::jsonb) AND (a.dimension IS NULL) = (b.dimension IS NULL)
  ),
  blended_trended AS (
    SELECT * FROM (
      SELECT w.*,
             json_build_object('previous', json_build_object('value', _lag_value), 'change', json_build_object('value', 100 * ((value::float8 / nullif(_lag_value::float8, 0)) - 1))) AS trend,
             json_build_object('previous', json_build_object('value', _lag_a_value), 'change', json_build_object('value', 100 * ((a_value::float8 / nullif(_lag_a_value::float8, 0)) - 1))) AS a_trend,
             json_build_object('previous', json_build_object('value', _lag_b_value), 'change', json_build_object('value', 100 * ((b_value::float8 / nullif(_lag_b_value::float8, 0)) - 1))) AS b_trend
      FROM (
        SELECT joined.*,
               lag(value, 1) OVER (PARTITION BY set, entity_id, cat, sub, date ORDER BY period DESC) AS _lag_value,
               lag(a_value, 1) OVER (PARTITION BY set, entity_id, cat, sub, date ORDER BY period DESC) AS _lag_a_value,
               lag(b_value, 1) OVER (PARTITION BY set, entity_id, cat, sub, date ORDER BY period DESC) AS _lag_b_value
        FROM joined
      ) w
    ) t WHERE period = 'current'
  ),
  trended AS (
    SELECT cat, sub, set, entity_id, period, date, season, dimension, value, n_facts, trend,
           CASE WHEN (a_rec).value IS NOT NULL THEN jsonb_build_object('value', (a_rec).value, 'trend', a_trend::jsonb)::json END AS a_obj,
           CASE WHEN (b_rec).value IS NOT NULL THEN jsonb_build_object('value', (b_rec).value, 'trend', b_trend::jsonb)::json END AS b_obj
    FROM blended_trended
  ),
  nested_subitems AS (
    SELECT * FROM (
      SELECT trended.*,
             json_agg(json_build_object('sub', sub, 'value', value, 'n_facts', n_facts)) FILTER (WHERE sub IS NOT NULL)
               OVER (PARTITION BY cat, date, set, entity_id ORDER BY sub ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS subitems
      FROM trended
    ) rows WHERE sub IS NULL
  ),
  _with_perset AS (%8$s)
SELECT * FROM _with_perset ORDER BY (cat = 'overall') DESC, entity_id NULLS FIRST, date, cat, sub
$q$,
CASE WHEN mode = 'locale' THEN 'JOIN t_locales l ON l.code = (f.doc ->> ''lang'')' ELSE '' END,
CASE WHEN mode = 'locale' THEN '(l.code IN (''a'') OR l.name IN (''a''))' ELSE '(lower(f.comp) IN (''pair'', ''pairs''))' END,
CASE WHEN per_mode = 'month' THEN 'SELECT period, generate_series(date_trunc(''month'', lower(range)::timestamp) + shift, date_trunc(''month'', (upper(range) - 1)::timestamp) + shift, interval ''1 month'')::date AS date, NULL::jsonb AS season FROM periods' ELSE 'SELECT period, NULL::date AS date, NULL::jsonb AS season FROM periods' END,
CASE WHEN per_mode = 'month' THEN 'date_trunc(''month'', f.event_date)::date' ELSE 'NULL::date' END,
CASE WHEN per_mode = 'month' THEN '(date_trunc(''month'', f.event_date) + interval ''1 year'')::date' ELSE 'NULL::date' END,
CASE WHEN per_mode = 'month' THEN 'AND a.bucket_date = d.date' ELSE '' END,
CASE WHEN per_mode = 'month' THEN 'AND m.date = d.date' ELSE '' END,
CASE WHEN per_mode = 'month' THEN 'SELECT * FROM (SELECT DISTINCT id AS entity_id, perset FROM selected_entities) pj FULL JOIN nested_subitems USING (entity_id) WHERE entity_id IS NOT NULL' ELSE 'SELECT nested_subitems.*, pj.perset FROM nested_subitems LEFT JOIN (SELECT DISTINCT id AS entity_id, perset FROM selected_entities) pj ON pj.entity_id = nested_subitems.entity_id' END);
$$;

CREATE FUNCTION pg_temp.check_full_rollup(q text, check_plan bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  enabled bool;
  rows jsonb;
  pg_rows jsonb;
  state text;
  pg_state text;
BEGIN
  FOREACH enabled IN ARRAY ARRAY[false, true] LOOP
    PERFORM set_config('sift.enable_agg', enabled::text, true);
    PERFORM set_config('sift.enable_col_scan', enabled::text, true);
    IF enabled AND check_plan THEN
      EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
      IF NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")')
         OR NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')
         OR jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts" || @."CTE Name" == "mapped_items")')
         OR jsonb_path_exists(plan, '$.** ? (@."Relation Name" == "t_full_facts")') THEN
        RAISE EXCEPTION 'unexpected full rollup plan: %', plan;
      END IF;
    END IF;
    BEGIN
      EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (%s) r', q) INTO rows;
      state := '00000';
    EXCEPTION WHEN data_exception THEN
      state := SQLSTATE;
    END;
    IF NOT enabled THEN
      pg_rows := rows;
      pg_state := state;
    ELSIF state IS DISTINCT FROM pg_state OR (state = '00000' AND rows IS DISTINCT FROM pg_rows) THEN
      RAISE EXCEPTION 'full rollup parity: PostgreSQL %, Sift %', pg_state, state;
    END IF;
  END LOOP;
  RETURN state;
END $$;

SELECT mode, per_mode, pg_temp.check_full_rollup(pg_temp.full_rollup(mode, per_mode), true) AS state
FROM (VALUES ('locale'), ('composition')) modes(mode)
CROSS JOIN (VALUES ('all'), ('month')) pers(per_mode)
ORDER BY mode, per_mode;

CREATE FUNCTION pg_temp.check_full_error(mode text, kind text, pos text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  state text;
BEGIN
  UPDATE t_full_facts SET
    event_date = CASE WHEN pos = 'outside' THEN DATE '2024-01-01' ELSE event_date END,
    entity_id = CASE WHEN pos = 'unselected' THEN 3 ELSE entity_id END,
    deleted_at = CASE WHEN pos = 'deleted' THEN TIMESTAMPTZ '2025-08-01 00:00:00Z' ELSE deleted_at END,
    comp = CASE WHEN pos = 'nonmatch' THEN 'solo' ELSE 'pair' END,
    doc = CASE WHEN pos = 'nonmatch' AND mode = 'locale' THEN '{"lang":"c","items":{}}'::jsonb
               WHEN kind IN ('doc', 'both') THEN '{"lang":"a","items":{}}'::jsonb
               ELSE '{"lang":"a","items":[{"cat":"x","sub":"a","pol":"pos","score":7}]}'::jsonb END,
    metrics = CASE WHEN kind IN ('metrics', 'both') THEN '{"k":"bad"}'::jsonb ELSE '{"k":9}'::jsonb END
  WHERE id = 1;
  state := pg_temp.check_full_rollup(pg_temp.full_rollup(mode, 'all'), false);
  RAISE SQLSTATE 'P0002' USING MESSAGE = state;
EXCEPTION WHEN no_data_found THEN
  RETURN SQLERRM;
END $$;

SELECT mode, kind, string_agg(pg_temp.check_full_error(mode, kind, pos), ' ' ORDER BY n) AS states
FROM (VALUES ('locale'), ('composition')) modes(mode)
CROSS JOIN (VALUES ('doc'), ('metrics'), ('both')) kinds(kind)
CROSS JOIN (VALUES (1, 'match'), (2, 'outside'), (3, 'deleted'), (4, 'unselected'), (5, 'nonmatch')) positions(n, pos)
GROUP BY mode, kind ORDER BY mode, kind;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT mode, pg_temp.check_full_rollup(pg_temp.full_rollup(mode, 'month'), true) AS parallel_quiet_state
FROM (VALUES ('locale'), ('composition')) modes(mode)
ORDER BY mode;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET max_parallel_workers_per_gather;

DROP TABLE t_full_facts, t_rmap, t_entities, t_group_members, t_locales, t_lmap;
RESET sift.agg_force;
RESET enable_memoize;
RESET enable_nestloop;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
\pset format aligned
