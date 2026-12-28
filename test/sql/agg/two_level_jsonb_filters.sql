\pset format unaligned
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE facts_data (id int PRIMARY KEY, metrics jsonb, doc jsonb);
CREATE TABLE dim_map (src_k1 text, src_k2 text, kk1 text, kk2 text, divisor int, kind text);
CREATE UNIQUE INDEX dim_map_key ON dim_map (src_k1, src_k2);
INSERT INTO dim_map VALUES ('r1', 's1', 'c1', 's1', 1, 'b'), ('r2', 's2', 'c2', 's2', 1, 'b');
INSERT INTO facts_data
SELECT i, CASE i % 5 WHEN 0 THEN NULL WHEN 1 THEN '{}' WHEN 2 THEN '{"overall":null}'
                     WHEN 3 THEN '{"overall":10}' ELSE '{"overall":9}' END::jsonb,
       CASE WHEN i % 2 = 0 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('kk1', CASE WHEN i % 2 = 0 THEN 'c1' ELSE 'r1' END,
                            'kk2', 's1', 'tag_code', CASE i % 3 WHEN 0 THEN 'qqq' WHEN 1 THEN 'ppp' END,
                            'val00', 2),
         jsonb_build_object('kk1', CASE WHEN i % 2 = 0 THEN 'c2' ELSE 'r2' END,
                            'kk2', 's2', 'tag_code', 'qqq', 'val00', CASE WHEN i % 4 <> 0 THEN 6 END)))
FROM generate_series(1, 384) i;
INSERT INTO facts_data VALUES (385, '{"overall":10}', '{}'), (386, '{"overall":10}', NULL);
UPDATE facts_data SET metrics = '{"overall":"10"}' WHERE id = 1;
VACUUM (FREEZE, ANALYZE) facts_data, dim_map;
CREATE INDEX facts_col ON facts_data USING sift_col (id, metrics, doc)
WITH (paths = 'metrics.overall float8, doc.mapped astext, doc.items[]{kk1 astext, kk2 astext, tag_code astext, val00 float8}');
CREATE STATISTICS facts_stats ON (((metrics->>'overall')::float8)) FROM facts_data;
ANALYZE facts_data;

CREATE FUNCTION pg_temp.items(mapped bool, entity_kind text DEFAULT NULL) RETURNS text LANGUAGE sql AS $$
  SELECT format($q$
    SELECT %s, i.tag_code, i.val00
    FROM LATERAL (
      SELECT kk1, kk2, tag_code, val00
      FROM jsonb_to_recordset(f.doc['items']) AS o(kk1 text, kk2 text, tag_code text, val00 float8)
      WHERE val00 IS NOT NULL
    ) i %s
  $q$,
    CASE WHEN mapped THEN $m$
      CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.kk1 ELSE m.kk1 END AS kk1,
      CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.kk2 ELSE m.kk2 END AS kk2
    $m$ ELSE 'i.kk1, i.kk2' END,
    CASE WHEN mapped THEN format($m$
      LEFT JOIN LATERAL (
        SELECT kk1, kk2 FROM dim_map
        WHERE src_k1 = i.kk1 AND src_k2 = i.kk2 AND kk1 IS NOT NULL
          AND NOT jsonb_exists(f.doc, 'mapped') %s
        LIMIT 1
      ) m ON true
    $m$, CASE WHEN entity_kind IS NULL THEN '' ELSE 'AND kind = ' || entity_kind END) ELSE '' END);
$$;

CREATE FUNCTION pg_temp.rollup(pred text, arg text DEFAULT 'val00', raw_arg text DEFAULT 'val00',
  direct_avg bool DEFAULT false, mapped_agg text DEFAULT 'max') RETURNS text LANGUAGE sql AS $$
  SELECT format($q$
    WITH facts AS (
      SELECT f.id, f.doc FROM facts_data f WHERE %1$s
    ), mapped_items AS MATERIALIZED (
      SELECT f.id, i.* FROM facts f CROSS JOIN LATERAL (%2$s) i
      WHERE i.kk1 IS NOT NULL
    ), arms AS (
      SELECT id, kk1, kk2, %7$s(%3$s) val00, count(*) n FROM mapped_items GROUP BY 1, 2, 3
      UNION ALL
      SELECT id, kk1, NULL::text, %7$s(%3$s), count(*) FROM mapped_items GROUP BY 1, 2
      UNION ALL
      SELECT f.id, NULL::text, NULL::text, %4$s(%5$s), count(*) FROM facts f
      CROSS JOIN LATERAL (%6$s) i GROUP BY 1
    )
    SELECT kk1, kk2, count(DISTINCT id), max(val00), sum(n) FROM arms GROUP BY 1, 2
  $q$, pred, pg_temp.items(true), arg, CASE WHEN direct_avg THEN 'avg' ELSE 'max' END, raw_arg, pg_temp.items(false), mapped_agg);
$$;

CREATE FUNCTION pg_temp.predicates() RETURNS TABLE (label text, pred text) LANGUAGE sql AS $$
  VALUES ('cast', $q$CAST(f.metrics->>'overall' AS float8) = 10$q$),
         ('raw EXISTS', format($q$EXISTS (SELECT * FROM LATERAL (%s) o WHERE o.tag_code = 'qqq')$q$, pg_temp.items(false))),
         ('mapped EXISTS', format($q$EXISTS (SELECT * FROM LATERAL (%s) o WHERE o.kk1 = 'c1')$q$, pg_temp.items(true)));
$$;

CREATE FUNCTION pg_temp.check_rollup(label text, q text, expected_state text DEFAULT '00000',
  want_plan bool DEFAULT true, kept_cte text DEFAULT NULL, competing_state text DEFAULT NULL,
  join_filter bool DEFAULT false, inlined_cte text DEFAULT NULL)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  trial record;
  plan jsonb;
  outcome text;
  pg_message text;
  message text;
BEGIN
  FOR trial IN
    SELECT * FROM (VALUES ('off', 'on', expected_state), ('on', 'on', expected_state),
                          ('off', 'off', competing_state), ('on', 'off', competing_state))
      AS modes(sift, hashagg, state) WHERE state IS NOT NULL ORDER BY hashagg DESC, sift
  LOOP
    PERFORM set_config('sift.enable_agg', trial.sift, true);
    PERFORM set_config('sift.enable_col_scan', trial.sift, true);
    PERFORM set_config('enable_hashagg', trial.hashagg, true);
    IF trial.sift = 'off' AND join_filter AND current_setting('server_version_num')::int >= 180000 THEN
      EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
      IF NOT jsonb_path_exists(plan, '$.** ? (@."Join Filter" like_regex "EXISTS")') THEN
        RAISE EXCEPTION '% did not use an EXISTS join filter: %', label, plan;
      END IF;
    ELSIF trial.sift = 'on' AND (want_plan OR kept_cte IS NOT NULL OR inlined_cte IS NOT NULL) THEN
      EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
      IF want_plan AND (
         NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate" && @."Input Aggregate Count" == 3)')
         OR jsonb_path_exists(plan, '$.** ? (@."Node Type" == "CTE Scan" || @."Relation Name" == "facts_data")')) THEN
        RAISE EXCEPTION '% did not inline and fuse: %', label, plan;
      END IF;
      IF inlined_cte IS NOT NULL AND jsonb_path_exists(plan,
          '$.** ? (@."Node Type" == "CTE Scan" && @."CTE Name" == $cte)', jsonb_build_object('cte', inlined_cte)) THEN
        RAISE EXCEPTION '% kept %: %', label, inlined_cte, plan;
      END IF;
      IF kept_cte IS NOT NULL AND NOT jsonb_path_exists(plan,
          '$.** ? ((@."Node Type" == "CTE Scan" && @."CTE Name" == $cte) || @."Subplan Name" == $kk2)',
          jsonb_build_object('cte', kept_cte, 'kk2', 'CTE ' || kept_cte)) THEN
        RAISE EXCEPTION '% inlined %: %', label, kept_cte, plan;
      END IF;
    END IF;
    BEGIN
      EXECUTE format('CREATE TEMP TABLE q_%s ON COMMIT DROP AS %s', trial.sift, q);
      outcome := '00000';
    EXCEPTION WHEN data_exception THEN
      GET STACKED DIAGNOSTICS outcome = RETURNED_SQLSTATE, message = MESSAGE_TEXT;
    END;
    IF outcome <> trial.state THEN
      RAISE EXCEPTION '% with sift.enable_agg=%, enable_hashagg=%: expected %, got %',
        label, trial.sift, trial.hashagg, trial.state, outcome;
    END IF;
    IF trial.sift = 'off' THEN
      pg_message := message;
    ELSIF message IS DISTINCT FROM pg_message THEN
      RAISE EXCEPTION '% error differs: % versus %', label, message, pg_message;
    END IF;
  END LOOP;
  IF expected_state = '00000' THEN
    IF EXISTS ((TABLE q_on EXCEPT ALL TABLE q_off) UNION ALL (TABLE q_off EXCEPT ALL TABLE q_on)) THEN
      RAISE EXCEPTION '% row mismatch', label;
    END IF;
    DROP TABLE q_on, q_off;
  END IF;
  RETURN label || ': ok';
END $$;

SELECT pg_temp.check_rollup(label, pg_temp.rollup(pred)) FROM pg_temp.predicates() ORDER BY label;
SELECT pg_temp.check_rollup('mapped EXISTS with tag_code', pg_temp.rollup(format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.kk1 IN ('c1') AND o.tag_code = 'qqq')$q$, pg_temp.items(true))));

SELECT pg_temp.check_rollup('direct reader', pg_temp.rollup(pred, direct_avg => true), want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';
SELECT pg_temp.check_rollup(arm || ': ' || arg,
  pg_temp.rollup(pred, CASE WHEN arm = 'mapped' THEN arg ELSE 'val00' END, CASE WHEN arm = 'raw' THEN arg ELSE 'val00' END,
    direct_avg => arm = 'raw', mapped_agg => CASE WHEN arm = 'mapped' THEN 'avg' ELSE 'max' END),
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() CROSS JOIN (VALUES ('1 / val00'), ('val00 + val00')) args(arg)
CROSS JOIN (VALUES ('mapped'), ('raw')) arms(arm)
WHERE label = 'cast' ORDER BY arm, arg;
SELECT pg_temp.check_rollup('filtered mapped reader',
  replace(pg_temp.rollup(pred), 'FROM mapped_items GROUP BY', 'FROM mapped_items WHERE val00 > 0 GROUP BY'),
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';
SELECT pg_temp.check_rollup('mapped reader with HAVING',
  replace(pg_temp.rollup(pred), 'GROUP BY 1, 2, 3', 'GROUP BY 1, 2, 3 HAVING avg(val00) > 0'),
  want_plan => true)
FROM pg_temp.predicates() WHERE label = 'cast';
SELECT pg_temp.check_rollup('limited reader', pg_temp.rollup(pred) || ' ORDER BY 1, 2 LIMIT 1',
  want_plan => true)
FROM pg_temp.predicates() WHERE label = 'cast';

BEGIN;
UPDATE facts_data SET metrics = '{"overall":"invalid"}', doc = '{"items":[]}' WHERE id = 1;
SELECT pg_temp.check_rollup('malformed float', pg_temp.rollup(pred), '22P02')
FROM pg_temp.predicates() WHERE label = 'cast';
ROLLBACK;
BEGIN;
UPDATE facts_data SET doc = '{"items":{}}' WHERE id = 1;
SELECT pg_temp.check_rollup(label || ': non-array items', pg_temp.rollup(pred), '22023')
FROM pg_temp.predicates() WHERE label <> 'cast' ORDER BY label;
ROLLBACK;
BEGIN;
UPDATE facts_data SET doc = '{"items":[{"kk1":"r1","kk2":"s1","val00":0}]}' WHERE id = 1;
SELECT pg_temp.check_rollup('raising division', pg_temp.rollup(pred, '1 / val00', mapped_agg => 'avg'), '22012',
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';
ROLLBACK;
BEGIN;
INSERT INTO facts_data VALUES (387, '{"overall":10}',
  '{"mapped":true,"items":[{"kk1":"c1","kk2":"s1","tag_code":"qqq","val00":1e308},{"kk1":"c1","kk2":"s1","tag_code":"qqq","val00":1e308}]}');
SELECT pg_temp.check_rollup(label || ': overflow', pg_temp.rollup(pred, mapped_agg => 'avg'), '22003',
  want_plan => false, kept_cte => 'mapped_items')
FROM pg_temp.predicates() ORDER BY label;
SELECT pg_temp.check_rollup('raising addition', pg_temp.rollup(pred, 'val00 + val00', mapped_agg => 'avg'), '22003',
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';

-- Hash aggregation may overflow before PostgreSQL demands the later CTE row. Sort reads that row first.
INSERT INTO facts_data VALUES (388, '{"overall":"invalid"}', '{"items":{}}');
SELECT pg_temp.check_rollup(label || ': competing errors', pg_temp.rollup(pred, mapped_agg => 'avg'), '22003',
  want_plan => false, kept_cte => 'mapped_items', competing_state => CASE WHEN label = 'cast' THEN '22P02' ELSE '22023' END)
FROM pg_temp.predicates() ORDER BY label;
ROLLBACK;
BEGIN;
UPDATE dim_map SET divisor = 0 WHERE src_k1 = 'r1';
SELECT pg_temp.check_rollup('raising lookup', pg_temp.rollup(format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.kk1 IN ('c1'))$q$, replace(pg_temp.items(true), 'AND kk1 IS NOT NULL', 'AND 1 / divisor > 0 AND kk1 IS NOT NULL'))),
  '22012', want_plan => false);
ROLLBACK;

ALTER TABLE facts_data ADD COLUMN day date, ADD COLUMN deleted_at date, ADD COLUMN entity int;
UPDATE facts_data SET day = DATE '2025-01-01' + id % 32, entity = CASE WHEN id % 8 = 3 THEN 1 ELSE 1 + id % 2 END;
CREATE TABLE entities_data (id int PRIMARY KEY, kind text);
INSERT INTO entities_data VALUES (1, 'a'), (2, 'b');
CREATE INDEX facts_days_col ON facts_data USING sift_col (id, day, deleted_at, entity, metrics, doc)
WITH (key_order = 'entity, day',
      paths = 'metrics.overall float8, doc.mapped astext, doc.items[]{kk1 astext, kk2 astext, tag_code astext, val00 float8}');
DROP INDEX facts_col;
VACUUM (FREEZE, ANALYZE) facts_data, entities_data;

CREATE FUNCTION pg_temp.union_rollup(pred text, dimension text DEFAULT 'MATERIALIZED',
  inner_agg text DEFAULT 'max(val00)', outer_agg text DEFAULT 'max(val00)') RETURNS text LANGUAGE sql AS $$
  SELECT format($q$
    WITH entities AS %3$s (SELECT * FROM entities_data), facts AS (
      SELECT f.id, f.doc, e.kind, 'first'::text AS period
      FROM facts_data f JOIN entities e ON e.id = f.entity
      WHERE f.deleted_at IS NULL AND f.day >= DATE '2025-01-01' AND f.day < DATE '2025-01-17' AND %1$s
      UNION ALL
      SELECT f.id, f.doc, e.kind, 'second'::text AS period
      FROM facts_data f JOIN entities e ON e.id = f.entity
      WHERE f.deleted_at IS NULL AND f.day >= DATE '2025-01-17' AND f.day < DATE '2025-02-02' AND %1$s
    ), mapped_items AS MATERIALIZED (
      SELECT f.id, f.period, f.kind, i.* FROM facts f CROSS JOIN LATERAL (%2$s) i
    ), arms AS (
      SELECT id, period, kind, kk1, kk2, %4$s val00, count(*) n
      FROM mapped_items WHERE kk1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
      UNION ALL
      SELECT id, period, kind, kk1, NULL::text, %4$s, count(*)
      FROM mapped_items WHERE kk1 IS NOT NULL GROUP BY 1, 2, 3, 4
      UNION ALL
      SELECT id, period, kind, NULL::text, NULL::text, %4$s, count(*) FROM mapped_items GROUP BY 1, 2, 3
    ), grouped AS (
      SELECT period, kind, kk1, kk2, count(DISTINCT id), %5$s, sum(n) FROM arms GROUP BY 1, 2, 3, 4
    )
    SELECT * FROM grouped
  $q$, pred, pg_temp.items(true, 'f.kind'), dimension, inner_agg, outer_agg);
$$;

CREATE FUNCTION pg_temp.union_predicates() RETURNS TABLE (label text, pred text, state text) LANGUAGE sql AS $$
  VALUES ('cast', $q$(f.metrics->>'overall')::float8 = 10$q$, '22P02'),
         ('raw EXISTS', $q$EXISTS (SELECT FROM jsonb_array_elements(f.doc -> 'items') el
           WHERE el->>'tag_code' = 'qqq')$q$, '22023'),
         ('mapped EXISTS', format($q$EXISTS (SELECT FROM LATERAL (%s) o WHERE o.kk1 = 'c1')$q$,
           pg_temp.items(true, 'e.kind')), '22023');
$$;

BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_nestloop = off;
SELECT pg_temp.check_rollup(label || ': ' || dimension, pg_temp.union_rollup(pred, dimension),
  join_filter => label = 'mapped EXISTS')
FROM pg_temp.union_predicates() CROSS JOIN (VALUES ('MATERIALIZED'), ('NOT MATERIALIZED')) d(dimension)
ORDER BY label, dimension;

SELECT pg_temp.check_rollup(label || ': bounded float8 avg',
  pg_temp.union_rollup(pred, inner_agg => 'avg(id::float8)', outer_agg => 'avg(n::float8)'))
FROM pg_temp.union_predicates() ORDER BY label;
SELECT pg_temp.check_rollup('quiet filter: float8 avg',
  pg_temp.union_rollup('true', inner_agg => 'avg(val00)', outer_agg => 'avg(val00)'));

SELECT pg_temp.check_rollup(label || ': materialized arms',
  replace(pg_temp.union_rollup(pred), 'arms AS (', 'arms AS MATERIALIZED ('),
  want_plan => false, inlined_cte => 'mapped_items', kept_cte => 'arms')
FROM pg_temp.union_predicates() ORDER BY label;

SELECT pg_temp.check_rollup(label || ': overlap',
  replace(pg_temp.union_rollup(pred), 'day >= DATE ''2025-01-17''', 'day >= DATE ''2025-01-02'''))
FROM pg_temp.union_predicates() ORDER BY label;
SELECT pg_temp.check_rollup(label || ': empty arm',
  replace(pg_temp.union_rollup(pred), 'day < DATE ''2025-02-02''', 'day < DATE ''2025-01-10'''))
FROM pg_temp.union_predicates() ORDER BY label;

CREATE FUNCTION pg_temp.union_error_case(test text, filter text, pred text, state text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.union_rollup(pred);
  result text;
BEGIN
  UPDATE facts_data
  SET metrics = CASE WHEN filter = 'cast' THEN '{"overall":"invalid"}'::jsonb ELSE metrics END,
      doc = CASE WHEN filter = 'cast' THEN doc ELSE '{"items":{}}'::jsonb END,
      day = CASE WHEN test = 'outside' THEN DATE '2020-01-01' ELSE day END,
      deleted_at = CASE WHEN test = 'deleted' THEN day END,
      entity = CASE WHEN test IN ('orphan', 'indexed orphan') THEN 99 ELSE entity END
  WHERE id = 1;
  IF test = 'gap' THEN
    q := replace(q, 'day >= DATE ''2025-01-01''', 'day >= DATE ''2025-01-03''');
  ELSIF test = 'overlap' THEN
    q := replace(q, 'day >= DATE ''2025-01-17''', 'day >= DATE ''2025-01-02''');
  ELSIF test = 'indexed orphan' THEN
    q := pg_temp.union_rollup(pred, 'NOT MATERIALIZED');
  ELSIF test = 'later overflow' THEN
    q := pg_temp.union_rollup(pred, inner_agg => 'avg(val00)');
  END IF;
  IF test = 'indexed orphan' THEN
    result := pg_temp.check_rollup(filter || ': ' || test, q, '00000', false, 'mapped_items');
  ELSIF test = 'later overflow' THEN
    result := pg_temp.check_rollup(filter || ': ' || test, q, state, false, 'mapped_items');
  ELSE
    result := pg_temp.check_rollup(filter || ': ' || test, q,
      CASE WHEN test IN ('outside', 'deleted', 'gap') OR (test = 'orphan' AND filter = 'mapped EXISTS')
           THEN '00000' ELSE state END);
  END IF;
  RAISE SQLSTATE 'P0002' USING MESSAGE = result;
EXCEPTION WHEN no_data_found THEN
  RETURN SQLERRM;
END $$;

SELECT pg_temp.union_error_case(test, label, pred, state)
FROM pg_temp.union_predicates()
CROSS JOIN (VALUES ('inside'), ('outside'), ('deleted'), ('gap'), ('orphan'), ('overlap')) t(test)
ORDER BY label, test;
COMMIT;

BEGIN;
CREATE INDEX facts_entity_day ON facts_data (entity, day);
INSERT INTO facts_data (id, day, entity)
SELECT i, DATE '2025-01-01' + i % 32, i FROM generate_series(401, 6000) s(i);
ANALYZE facts_data;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_memoize = off;
SELECT pg_temp.union_error_case('indexed orphan', label, pred, state)
FROM pg_temp.union_predicates() WHERE label = 'raw EXISTS';
ROLLBACK;

SELECT pg_temp.check_rollup(label || ': raising ' || level || ' avg argument',
  pg_temp.union_rollup(pred, inner_agg => inner_agg, outer_agg => outer_agg),
  want_plan => false, kept_cte => 'mapped_items')
FROM pg_temp.union_predicates()
CROSS JOIN (VALUES ('inner', 'avg(val00 + val00)', 'max(val00)'),
                   ('outer', 'max(val00)', 'avg(val00 + val00)')) a(level, inner_agg, outer_agg)
ORDER BY label, level;

SELECT pg_temp.check_rollup('ordinary avg beside a two-level rollup',
  pg_temp.union_rollup(pred) || ' UNION ALL
    SELECT period, kind, NULL, NULL, count(DISTINCT id), avg(val00), count(*)::numeric
    FROM mapped_items GROUP BY period, kind',
  want_plan => false, kept_cte => 'mapped_items')
FROM pg_temp.union_predicates() WHERE label = 'cast';

BEGIN;
SET LOCAL enable_nestloop = off;
SET LOCAL enable_mergejoin = off;
SELECT pg_temp.check_rollup('mapped EXISTS: hash join', pg_temp.union_rollup(pred), join_filter => true)
FROM pg_temp.union_predicates() WHERE label = 'mapped EXISTS';
SELECT pg_temp.union_error_case('orphan', label, pred, state)
FROM pg_temp.union_predicates() WHERE label = 'mapped EXISTS';
ROLLBACK;

BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_nestloop = off;
UPDATE facts_data SET metrics = '{"overall":10}', day = DATE '2025-01-20',
  doc = '{"mapped":true,"items":[{"kk1":"c1","kk2":"s1","tag_code":"qqq","val00":1e308},{"kk1":"c1","kk2":"s1","tag_code":"qqq","val00":1e308}]}'
WHERE id = 2;
SELECT pg_temp.check_rollup(label || ': union overflow', pg_temp.union_rollup(pred, inner_agg => 'avg(val00)'), '22003',
  want_plan => false, kept_cte => 'mapped_items')
FROM pg_temp.union_predicates() ORDER BY label;
SELECT pg_temp.union_error_case('later overflow', label, pred, state)
FROM pg_temp.union_predicates() ORDER BY label;
ROLLBACK;

BEGIN;
UPDATE facts_data SET doc = '{"items":{}}' WHERE id = 1;
UPDATE facts_data SET doc =
  '{"mapped":true,"items":[{"kk1":"c1","kk2":"s1","val00":1e308},{"kk1":"c1","kk2":"s1","val00":1e308}]}'
WHERE id = 2;
SELECT pg_temp.check_rollup('mapped EXISTS: competing errors',
  pg_temp.union_rollup(pred, inner_agg => 'avg(val00)', outer_agg => 'avg(val00)'),
  CASE WHEN current_setting('server_version_num')::int >= 180000 THEN '22003' ELSE '22023' END,
  want_plan => false, kept_cte => 'mapped_items')
FROM pg_temp.union_predicates() WHERE label = 'mapped EXISTS';
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_nestloop = off;
SELECT pg_temp.check_rollup('mapped EXISTS: competing errors in merge join',
  pg_temp.union_rollup(pred, inner_agg => 'avg(val00)', outer_agg => 'avg(val00)'),
  CASE WHEN current_setting('server_version_num')::int >= 180000 THEN '22003' ELSE '22023' END,
  want_plan => false, kept_cte => 'mapped_items', join_filter => true)
FROM pg_temp.union_predicates() WHERE label = 'mapped EXISTS';
ROLLBACK;

DROP TABLE facts_data, dim_map, entities_data;
RESET sift.async_maintenance;
RESET max_parallel_workers_per_gather;
RESET jit;
