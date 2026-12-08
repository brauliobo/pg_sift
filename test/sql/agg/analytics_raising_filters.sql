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

CREATE FUNCTION pg_temp.check_rollup(q text, shape text, want_scans bool) RETURNS text LANGUAGE plpgsql AS $$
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
      EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
      IF (shape <> 'items' AND NOT jsonb_path_exists(plan,
            '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" || @."Custom Plan Provider" == "Sift Scope Aggregate")'))
         OR (shape <> 'metrics' AND NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")'))
         OR jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts" || @."CTE Name" == "mapped_items")') THEN
        RAISE EXCEPTION 'unexpected % plan: %', shape, plan;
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
SELECT shape, pg_temp.check_rollup(pg_temp.rollup(shape, 'lang'), shape, true) AS state
FROM (VALUES ('both'), ('metrics')) shapes(shape) ORDER BY shape;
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

DROP TABLE t_facts, t_entities, t_group_members, t_locales, t_lmap;
RESET sift.agg_force;
RESET enable_memoize;
RESET enable_nestloop;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
\pset format aligned
