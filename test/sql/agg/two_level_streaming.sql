SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE t_entities (id int PRIMARY KEY, kind text NOT NULL, tag text);
CREATE TABLE t_group_members (group_id int, entity_id int, PRIMARY KEY (group_id, entity_id));
CREATE TABLE t_lmap (kind text, cat text, sub text, mapped_cat text, mapped_sub text, PRIMARY KEY (kind, cat, sub));
CREATE TABLE t_sources (id int PRIMARY KEY);
INSERT INTO t_sources VALUES (1), (2);
CREATE TABLE t_facts (id bigint PRIMARY KEY, entity_id int NOT NULL, happened date NOT NULL, dim text, doc jsonb, src_id int);
INSERT INTO t_entities VALUES (1, 'a', 'north'), (2, 'a', 'south'), (3, 'b', NULL), (4, 'a', 'outside');
INSERT INTO t_group_members VALUES (1, 1), (1, 2), (1, 3), (2, 4);
INSERT INTO t_lmap VALUES
  ('a', 'a', 'a', 'm', 's'), ('a', 'a', 'b', 'm', 's'), ('a', 'b', 'a', 'm', NULL),
  ('a', 'b', 'b', NULL, NULL), ('b', 'a', 'a', 'other', 's');
INSERT INTO t_facts
SELECT g, 1 + g % 4, DATE '2025-01-01' + g % 45, CASE WHEN g % 7 <> 0 THEN 'd' || g % 3 END,
       jsonb_build_object('items', CASE WHEN g % 10 = 0 THEN '[]'::jsonb ELSE
         jsonb_build_array(
           jsonb_build_object('cat', 'a', 'sub', 'a', 'pol', 'pos', 'score', 10),
           jsonb_build_object('cat', 'a', 'sub', 'b', 'pol', 'neg', 'score', 4 + g % 4),
           jsonb_build_object('cat', 'b', 'sub', 'a', 'pol', 'neu', 'score', CASE WHEN g % 11 = 0 THEN 'NaN' ELSE '9' END),
           jsonb_build_object('cat', 'b', 'sub', 'b', 'pol', 'neg'),
           jsonb_build_object('cat', 'missing', 'sub', 'x', 'pol', 'pos', 'score', 1))
       END), CASE WHEN g % 5 <> 0 THEN g % 4 END
FROM generate_series(1, 3000) g;
CREATE INDEX t_facts_sift ON t_facts USING sift_col (entity_id, happened, id, dim, doc, src_id)
WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}');
VACUUM (FREEZE, ANALYZE) t_facts, t_entities, t_group_members, t_lmap, t_sources;

CREATE FUNCTION two_stream_query(grain text, dimension text, shifted bool DEFAULT false,
                                 positive_filter text DEFAULT $$pol = 'pos'$$) RETURNS text LANGUAGE sql AS $body$
SELECT format($q$
WITH periods(period, lo, hi, shift) AS (
  VALUES ('cur', DATE '2025-01-01', DATE '2025-02-16', INTERVAL '0 days'),
         ('prev', DATE '2025-01-15', DATE '2025-02-24', INTERVAL '1 month'),
         ('empty', DATE '2025-03-01', DATE '2025-03-01', INTERVAL '0 days')
),
all_dates AS MATERIALIZED (
  SELECT p.period, (d::date%3$s)::date AS day
  FROM periods p CROSS JOIN LATERAL generate_series(date_trunc(%1$L, p.lo::timestamp), date_trunc(%1$L, p.hi::timestamp), ('1 ' || %1$L)::interval) d
),
base AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, f.doc, e.kind, %2$s AS dim, p.period, (date_trunc(%1$L, f.happened)::date%3$s)::date AS day
  FROM t_facts f
  JOIN t_entities e ON e.id = f.entity_id
  JOIN t_group_members m ON m.entity_id = f.entity_id AND m.group_id = 1
  JOIN periods p ON f.happened BETWEEN p.lo AND p.hi
),
mapped AS NOT MATERIALIZED (
  SELECT b.id, b.entity_id, b.day, b.period, b.dim, b.doc, i.pol, i.score,
         CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE l.mapped_cat END AS cat,
         CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE l.mapped_sub END AS sub
  FROM base b
  CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') i(cat text, sub text, pol text, score float8)
  LEFT JOIN LATERAL (
    SELECT mapped_cat, mapped_sub FROM t_lmap l
    WHERE l.kind = b.kind AND l.cat = i.cat AND l.sub = i.sub AND l.mapped_cat IS NOT NULL AND NOT (b.doc ? 'mapped')
    LIMIT 1
  ) l ON true
  WHERE CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE l.mapped_cat END IS NOT NULL
),
per_fact AS (
  SELECT id, entity_id, day, period, dim, cat, sub, avg(score) score,
         count(id) FILTER (WHERE %4$s) pos, count(id) FILTER (WHERE pol = 'neg') neg,
         count(id) FILTER (WHERE pol = 'neu') neu, count(id) n
  FROM mapped GROUP BY id, entity_id, day, period, dim, cat, sub
  UNION ALL
  SELECT id, entity_id, day, period, dim, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE %4$s), count(id) FILTER (WHERE pol = 'neg'),
         count(id) FILTER (WHERE pol = 'neu'), count(id)
  FROM mapped GROUP BY id, entity_id, day, period, dim, cat
  UNION ALL
  SELECT id, entity_id, day, period, dim, NULL::text, NULL::text, avg(i.score),
         count(id) FILTER (WHERE %4$s), count(id) FILTER (WHERE i.pol = 'neg'),
         count(id) FILTER (WHERE i.pol = 'neu'), count(id)
  FROM base CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(cat text, sub text, pol text, score float8)
  GROUP BY id, entity_id, day, period, dim
)
SELECT coalesce(p.cat, 'overall') cat, p.sub, a.day, a.period, p.dim, round(avg(p.score)::numeric, 9) score,
       sum(p.pos) pos, sum(p.neg) neg, sum(p.neu) neu, sum(p.n) n,
       count(DISTINCT p.id) facts, count(DISTINCT p.entity_id) entities,
       count(DISTINCT p.id) FILTER (WHERE p.score >= 8.0) high,
       count(DISTINCT p.id) FILTER (WHERE p.score < 6.0) low,
       count(DISTINCT p.id) FILTER (WHERE p.score >= 6.0 AND p.score < 8.0) middle
FROM all_dates a LEFT JOIN per_fact p USING (period, day)
GROUP BY coalesce(p.cat, 'overall'), p.sub, a.day, a.period, p.dim
$q$, grain, dimension, CASE WHEN shifted THEN ' + p.shift' ELSE '' END, positive_filter)
$body$;

CREATE FUNCTION two_stream_check(q text, expected_arms int, preagg text DEFAULT NULL, loops int DEFAULT 1,
  lookup_scan text DEFAULT NULL, expected_parallel bool DEFAULT NULL)
RETURNS TABLE (parity bool, streaming bool) LANGUAGE plpgsql AS $$
DECLARE
  plan json;
  node jsonb;
BEGIN
  IF (SELECT format_major FROM sift.status('t_facts_sift') LIMIT 1) = 1 THEN
    expected_arms := 0;
    preagg := NULL;
  END IF;
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO plan;
  streaming := coalesce(substring(plan::text from '"Streamed Arms": ([0-9]+)')::int, 0) = expected_arms;
  IF preagg IS NOT NULL THEN
    node := jsonb_path_query_first(plan::jsonb, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    streaming := streaming AND coalesce((node->>'Actual Loops')::int = loops AND CASE preagg
      WHEN 'summary' THEN node->>'Scope Source' = 'Stored summary'
      WHEN 'granules' THEN (node->>'Pre-Aggregated Granules')::int > 0
      WHEN 'scan' THEN NOT (node ? 'Scope Source' OR node ? 'Pre-Aggregated Granules')
    END, false);
  END IF;
  IF expected_parallel IS NOT NULL THEN
    streaming := streaming AND ((plan::text LIKE '%"Parallel Stream Batches":%') = (expected_parallel AND expected_arms > 0));
  END IF;
  EXECUTE 'CREATE TEMP TABLE got ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  IF lookup_scan IS NOT NULL THEN
    EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO plan;
    streaming := streaming AND plan::text ~ ('"Node Type": "' || lookup_scan ||
      '",[^{}]*"Index Name": "t_sources_pkey"');
  END IF;
  EXECUTE 'CREATE TEMP TABLE want ON COMMIT DROP AS ' || q;
  parity := NOT EXISTS ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got));
  DROP TABLE got, want;
  RETURN NEXT;
END
$$;

\pset format unaligned
SELECT grain, dimension, (two_stream_check(two_stream_query(grain, dimension), 3)).*
FROM (VALUES ('day', 'f.dim'), ('month', 'e.tag')) cases(grain, dimension);

SELECT dimension, (two_stream_check(two_stream_query('day', dimension), 3)).*
FROM (VALUES ('jsonb_build_object(''tag'', e.tag)'),
             ('CASE WHEN f.dim IS NOT NULL THEN jsonb_build_object(''tag'', e.tag, ''dim'', f.dim) END'),
             ('COALESCE(jsonb_build_object(''tag'', e.tag), ''{}''::jsonb)'),
             ('NULL::jsonb')) cases(dimension);

SELECT dimension, (two_stream_check(two_stream_query('day', dimension), 3)).*
FROM (VALUES
  ('CASE WHEN f.src_id IN (SELECT id FROM t_sources) THEN jsonb_build_object(''id'', f.src_id, ''type'', ''src'') END'),
  ('jsonb_build_object(''src'', CASE WHEN f.src_id IN (SELECT id FROM t_sources) THEN f.src_id END, ''dim'', f.dim)')
) cases(dimension);

SET max_parallel_workers_per_gather = 2;
SELECT dimension, (two_stream_check(two_stream_query('day', dimension), 3)).*
FROM (VALUES
  ('CASE WHEN f.src_id IN (SELECT id FROM t_sources) THEN jsonb_build_object(''id'', f.src_id, ''type'', ''src'') END'),
  ('jsonb_build_object(''src'', CASE WHEN f.src_id IN (SELECT id FROM t_sources) THEN f.src_id END, ''dim'', f.dim)')
) cases(dimension);
SET max_parallel_workers_per_gather = 0;

SET enable_seqscan = off;
SELECT set_config('max_parallel_workers_per_gather', pw::text, false) AS pw, dimension,
       (two_stream_check(two_stream_query('day', dimension), 3, lookup_scan => 'Index Only Scan')).*
FROM (VALUES (0), (2)) workers(pw)
CROSS JOIN (VALUES
  ($$CASE WHEN f.src_id IN (SELECT id FROM t_sources)
           THEN jsonb_build_object('id', f.src_id, 'type', 'source') END$$),
  ($$jsonb_build_array(CASE WHEN f.src_id IN (SELECT id FROM t_sources)
                          THEN jsonb_build_object('id', f.src_id, 'type', 'source') END,
                     jsonb_build_object('comp', f.dim))$$)
) cases(dimension);
SET enable_indexonlyscan = off;
SELECT * FROM two_stream_check(two_stream_query('day',
  $$CASE WHEN f.src_id IN (SELECT id FROM t_sources WHERE id > 0)
         THEN jsonb_build_object('id', f.src_id, 'type', 'source') END$$), 3, lookup_scan => 'Index Scan');
RESET enable_indexonlyscan;
RESET enable_seqscan;
SET max_parallel_workers_per_gather = 0;

SELECT * FROM two_stream_check(
  replace(replace(two_stream_query('day',
    $$CASE WHEN f.src_id IN (SELECT id FROM t_sources) THEN jsonb_build_object('id', f.src_id, 'type', 'src') END$$),
    'f.id, f.entity_id, f.doc,', 'f.id, f.entity_id, f.doc, f.src_id,'),
    'FROM base CROSS JOIN LATERAL',
    $$FROM (SELECT id, entity_id, doc, day, period,
                   CASE WHEN src_id IN (SELECT id FROM t_sources WHERE id = 1)
                        THEN jsonb_build_object('id', src_id, 'type', 'src') END AS dim FROM base) b CROSS JOIN LATERAL$$), 2);

SELECT * FROM two_stream_check(replace(two_stream_query('day', 'f.dim'),
  'JOIN periods p ON f.happened BETWEEN p.lo AND p.hi',
  'JOIN periods p ON f.happened BETWEEN p.lo AND p.hi WHERE f.id % 5 <> 0'), 3);

-- The overall arm has a different fact filter and cannot share the scan.
SELECT * FROM two_stream_check(replace(two_stream_query('day', 'f.dim'),
  'GROUP BY id, entity_id, day, period, dim' || chr(10) || ')',
  'WHERE id % 5 <> 0 GROUP BY id, entity_id, day, period, dim' || chr(10) || ')'), 2);

SELECT expected_arms, (two_stream_check(replace(two_stream_query('day', 'e.tag'),
  'FROM base CROSS JOIN LATERAL',
  'FROM (SELECT f.id, f.entity_id, f.doc, e.tag AS dim, p.period, date_trunc(''day'', f.happened)::date AS day
         FROM t_facts f
         JOIN periods p ON f.happened BETWEEN p.lo AND p.hi
         ' || members || '
         JOIN t_entities e ON e.id = f.entity_id) b CROSS JOIN LATERAL'), expected_arms)).*
FROM (VALUES ('JOIN t_group_members m ON m.entity_id = f.entity_id AND m.group_id = 1', 3), ('', 0))
  cases(members, expected_arms);

CREATE TABLE f_nopk AS SELECT * FROM t_facts ORDER BY id;
CREATE INDEX f_nopk_sift ON f_nopk USING sift_col (id, entity_id, happened, dim, doc)
WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}');
VACUUM (FREEZE, ANALYZE) f_nopk;
SET sift.agg_force = on;
SELECT parity, NOT streaming AS streaming FROM two_stream_check(
  replace(replace(two_stream_query('day', 'f.dim'), 'FROM t_facts f', 'FROM f_nopk f'),
          'SELECT f.id, f.entity_id', 'SELECT e.id, f.entity_id'), 0);
CREATE VIEW f_nopk_query AS
SELECT replace(replace(two_stream_query('day', 'f.dim'), 'FROM t_facts f', 'FROM f_nopk f'),
               'JOIN periods p ON f.happened BETWEEN p.lo AND p.hi',
               'JOIN periods p ON f.happened BETWEEN p.lo AND p.hi WHERE f.id IS NOT NULL') AS query;
CREATE UNIQUE INDEX f_nopk_id ON f_nopk (id);
SELECT parity, NOT streaming AS streaming FROM f_nopk_query, LATERAL two_stream_check(query, 0);

ALTER TABLE f_nopk ALTER COLUMN id SET NOT NULL;
SELECT parity, streaming FROM f_nopk_query, LATERAL two_stream_check(query, 3);

ALTER TABLE f_nopk ALTER COLUMN id DROP NOT NULL;
DROP INDEX f_nopk_id;
CREATE UNIQUE INDEX f_nopk_id ON f_nopk (id) NULLS NOT DISTINCT;
SELECT parity, streaming FROM f_nopk_query, LATERAL two_stream_check(query, 3);
RESET sift.agg_force;
DROP VIEW f_nopk_query;
DROP TABLE f_nopk;

INSERT INTO t_entities SELECT g, 'a', NULL FROM generate_series(5, 44) g;
INSERT INTO t_group_members SELECT 1, g FROM generate_series(5, 10) g;
ANALYZE t_entities, t_group_members;

CREATE FUNCTION two_stream_folded_query(membership text DEFAULT 'group_id = 1') RETURNS text LANGUAGE sql AS $$
SELECT replace(replace(two_stream_query('day', 'f.dim'),
  'WITH periods', format('WITH selected AS NOT MATERIALIZED (
    SELECT id FROM t_entities WHERE id IN (
      SELECT entity_id FROM t_group_members WHERE (%s) AND id <= entity_id)
  ), periods', membership)),
  'FROM base CROSS JOIN LATERAL jsonb_to_recordset(doc',
  'FROM (
    SELECT f.id, f.entity_id, f.doc, f.dim, p.period, date_trunc(''day'', f.happened)::date AS day
    FROM t_facts f
    JOIN selected e ON e.id = f.entity_id
    JOIN periods p ON f.happened BETWEEN p.lo AND p.hi
  ) b CROSS JOIN LATERAL jsonb_to_recordset(doc')
$$;
SET join_collapse_limit = 1;
SELECT * FROM two_stream_check(two_stream_folded_query(), 3);
SELECT * FROM two_stream_check(two_stream_folded_query('group_id = 1 AND entity_id <> 3'), 2);
SELECT * FROM two_stream_check(two_stream_folded_query('group_id IN (1, 2)'), 2);
BEGIN;
UPDATE t_group_members SET entity_id = 1 WHERE group_id = 2;
SELECT (two_stream_check(two_stream_folded_query('group_id IN (1, 2)'), 2)).parity;
DELETE FROM t_group_members;
SELECT * FROM two_stream_check(two_stream_folded_query(), 0);
ROLLBACK;
RESET join_collapse_limit;
DROP FUNCTION two_stream_folded_query(text);

UPDATE t_facts SET doc = '{"items":[{"cat":"a","sub":"a","pol":"pos","score":9},{"cat":"a","sub":"a","score":null}]}' WHERE id % 199 = 0;
DELETE FROM t_facts WHERE id % 151 = 0;
INSERT INTO t_facts (id, entity_id, happened, dim, doc) VALUES (4001, 2, '2025-01-20', NULL, '{}'), (4002, 2, '2025-01-20', NULL, '{"items":[]}');

SELECT grain, dimension, (two_stream_check(two_stream_query(grain, dimension), 3)).*
FROM (VALUES ('day', 'e.tag'), ('month', 'f.dim')) cases(grain, dimension);

SELECT * FROM two_stream_check(
  two_stream_query('day', 'f.dim', positive_filter => $$jsonb_path_exists(doc, '$.items[*] ? (@.pol == "pos")')$$), 3);

SELECT * FROM two_stream_check(two_stream_query('month', 'f.dim', true), 3);

-- An aggregate outside the streaming shape uses the ordinary third arm.
SELECT * FROM two_stream_check(replace(two_stream_query('day', 'f.dim'), 'avg(i.score)', 'min(i.score)'), 2);

-- An unsupported outer projection keeps the ordinary executor.
SELECT * FROM two_stream_check(replace(two_stream_query('day', 'f.dim'), 'coalesce(p.cat,', 'coalesce(p.cat, p.sub,'), 0);

-- A single fact can span more than one vector of pairs.
UPDATE t_facts SET doc = (
  SELECT jsonb_build_object('items', jsonb_agg(jsonb_build_object('cat', 'a', 'sub', 'a', 'pol', 'pos', 'score', 7 + g % 3)))
  FROM generate_series(1, 2101) g
) WHERE id = 1;
SELECT * FROM two_stream_check(two_stream_query('month', 'f.dim'), 3);

-- A wide fact (>64 groups) grows dynamically and stays streamed, unless the memory budget is exhausted.
INSERT INTO t_lmap
SELECT 'a', 'wide' || g, 'a', 'm' || g, NULL FROM generate_series(1, 70) g;
UPDATE t_facts SET doc = (
  SELECT jsonb_build_object('items', jsonb_agg(jsonb_build_object('cat', 'wide' || g, 'sub', 'a', 'pol', 'pos', 'score', 8)))
  FROM generate_series(1, 70) g
) WHERE id = 1;
SELECT * FROM two_stream_check(two_stream_query('month', 'f.dim'), 3);
SET work_mem = '64kB';
SELECT * FROM two_stream_check(two_stream_query('month', 'f.dim'), 0);
RESET work_mem;

CREATE FUNCTION two_stream_error(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN NULL;
EXCEPTION WHEN data_exception THEN
  RETURN SQLSTATE;
END
$$;
UPDATE t_facts SET doc = '{"items":[{"cat":"a","sub":"b","score":"invalid"}]}' WHERE id = 1;
SELECT two_stream_error(q, true) = '22P02' AND two_stream_error(q, false) = '22P02' AS error_parity
FROM (SELECT two_stream_query('day', 'f.dim') AS q) s;

UPDATE t_facts SET doc = (SELECT doc FROM t_facts WHERE id = 2) WHERE id = 1;
INSERT INTO t_facts
SELECT id + 5000 * copy, entity_id, happened, dim, doc, src_id
FROM t_facts CROSS JOIN generate_series(1, 8) AS copies(copy)
WHERE id <= 3000;
REINDEX INDEX t_facts_sift;
VACUUM (FREEZE, ANALYZE) t_facts;

SELECT workers, checked.*
FROM (VALUES (0), (2), (4)) AS runs(workers)
CROSS JOIN LATERAL (SELECT set_config('max_parallel_workers_per_gather', workers::text, true)) AS config
CROSS JOIN LATERAL (
  SELECT replace(replace(two_stream_query('day', 'f.dim'), 'p.score < 6.0', 'p.score <= 6.0'),
                 'p.score >= 6.0', 'p.score > 6.0') AS q
) AS rollup
CROSS JOIN LATERAL two_stream_check(
  CASE WHEN workers = 4
       THEN 'SELECT v.run_no, q.* FROM generate_series(1, 2) v(run_no) CROSS JOIN LATERAL (' ||
            rollup.q || ' LIMIT (v.run_no + 10000)) q'
       ELSE rollup.q END,
  3, expected_parallel => config.set_config::int > 0) AS checked;

-- The spine has one summary-only period, one streaming-only period, and one unmatched period.
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET sift.agg_force = on;
SET timezone = 'UTC';
DROP INDEX t_facts_sift;
TRUNCATE t_facts;
INSERT INTO t_facts
SELECT g, CASE WHEN g <= 2000 THEN 1 ELSE 4 END,
       CASE WHEN g <= 2000 THEN DATE '2025-01-01' ELSE DATE '2025-02-01' END,
       'a', jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', CASE WHEN g <= 2000 THEN 'missing' ELSE 'a' END, 'sub', 'a', 'pol', 'pos', 'score', 8)))
FROM generate_series(1, 4000) g;
CREATE UNIQUE INDEX t_group_members_entity ON t_group_members (entity_id, group_id);
CREATE INDEX t_group_members_sift ON t_group_members USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) t_facts, t_group_members;
CREATE INDEX t_facts_sift ON t_facts USING sift_col (entity_id, happened, id, dim, doc)
WITH (key_order = 'entity_id, happened', track_changes = 'ctid',
      buckets = 'doc.items[].score: [6.0, 8.0]',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      scope = 'group_id: entity_id -> t_group_members(entity_id, group_id) using t_group_members_entity max_multiplicity(3)');

CREATE FUNCTION pg_temp.preagg_stream_query(spine_join text, paired bool DEFAULT false) RETURNS text LANGUAGE sql AS $body$
SELECT format($q$
WITH periods(period, lo, hi) AS NOT MATERIALIZED (
  VALUES ('summary', DATE '2025-01-01', DATE '2025-01-31'),
         ('stream', DATE '2025-02-01', DATE '2025-02-28'),
         ('empty', DATE '2025-03-01', DATE '2025-03-31')
),
mapped AS NOT MATERIALIZED (
  SELECT f.id, p.period, %3$s AS cat, %4$s AS sub, i.score
  FROM t_facts f
  JOIN periods p ON f.happened BETWEEN p.lo AND p.hi
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') i(cat text, sub text, score float8)
  LEFT JOIN LATERAL (
    SELECT mapped_cat, mapped_sub FROM t_lmap l
    WHERE l.kind = f.dim AND l.cat = i.cat AND l.sub = i.sub %5$s LIMIT 1
  ) l ON true
  WHERE %3$s IS NOT NULL AND i.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE group_id = 2)
),
per_fact AS (
  SELECT id, period, cat, sub, avg(score) score FROM mapped GROUP BY id, period, cat, sub
  UNION ALL
  SELECT id, period, cat, NULL::text, avg(score) FROM mapped GROUP BY id, period, cat
  UNION ALL
  SELECT f.id, p.period, NULL::text, NULL::text, avg(i.score)
  FROM t_facts f
  JOIN periods p ON f.happened BETWEEN p.lo AND p.hi
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') i(score float8)
  WHERE i.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE group_id = 1)
  GROUP BY f.id, p.period
)
SELECT %1$s.period, f.cat, f.sub, avg(f.score) score, count(DISTINCT f.id) n, count(*) cells
FROM %2$s
GROUP BY 1, 2, 3
$q$, CASE WHEN spine_join IS NULL THEN 'f' ELSE 'p' END,
     CASE WHEN spine_join IS NULL THEN 'per_fact f'
          ELSE '(SELECT period FROM periods) p ' || spine_join || ' JOIN per_fact f USING (period)' END,
     CASE WHEN paired THEN $$CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.cat ELSE l.mapped_cat END$$
          ELSE $$CASE WHEN f.doc ? 'mapped' THEN i.cat ELSE l.mapped_cat END$$ END,
     CASE WHEN paired THEN 'i.sub' ELSE $$CASE WHEN f.doc ? 'mapped' THEN i.sub ELSE l.mapped_sub END$$ END,
     CASE WHEN paired THEN $$AND l.mapped_cat IS NOT NULL AND NOT jsonb_exists(f.doc, 'mapped')$$ ELSE '' END)
$body$;

SELECT spine_join, (two_stream_check(pg_temp.preagg_stream_query(spine_join), 2, 'summary')).*
FROM (VALUES ('INNER'), ('LEFT')) cases(spine_join);
SET max_parallel_workers_per_gather = 2;
SELECT spine_join, (two_stream_check(pg_temp.preagg_stream_query(spine_join), 2, 'summary')).*
FROM (VALUES ('INNER'), ('LEFT')) cases(spine_join);

SELECT * FROM two_stream_check(
  'SELECT v.run_no, q.* FROM generate_series(1, 3) v(run_no) CROSS JOIN LATERAL (' ||
  pg_temp.preagg_stream_query('LEFT') || ' LIMIT (v.run_no + 10)) q', 2, 'summary', 3);

SET sift.agg_scope = off;
SELECT * FROM two_stream_check(pg_temp.preagg_stream_query(NULL), 2, 'granules');
SELECT * FROM two_stream_check(replace(pg_temp.preagg_stream_query(NULL),
  'WHERE i.score IS NOT NULL', 'WHERE i.score IS NOT NULL AND i.score <> 7'), 2, 'scan');

-- Store a score cube without cat or sub so the mapped pair must stream.
ALTER INDEX t_facts_sift SET (preagg = 'rollup(doc.items[].pol: doc.items[].score)');
REINDEX INDEX t_facts_sift;
RESET sift.agg_scope;
SET max_parallel_workers_per_gather = 0;
SELECT * FROM two_stream_check(pg_temp.preagg_stream_query('LEFT', true), 2, 'summary');
SET sift.agg_scope = off;
SELECT * FROM two_stream_check(pg_temp.preagg_stream_query('LEFT', true), 2, 'granules');
SELECT * FROM two_stream_check(
  'SELECT v.run_no, q.* FROM generate_series(1, 3) v(run_no) CROSS JOIN LATERAL (' ||
  pg_temp.preagg_stream_query('LEFT', true) || ' LIMIT (v.run_no + 10)) q', 2, 'granules', 3);
SET max_parallel_workers_per_gather = 2;
SELECT * FROM two_stream_check(pg_temp.preagg_stream_query('LEFT', true), 2, 'granules');
RESET sift.agg_scope;
SELECT * FROM two_stream_check(pg_temp.preagg_stream_query('LEFT', true), 2, 'summary');

DROP FUNCTION two_stream_error(text, bool), two_stream_check(text, int, text, int, text, bool), two_stream_query(text, text, bool, text);
DROP TABLE t_sources, t_facts, t_lmap, t_group_members, t_entities;
RESET ALL;
