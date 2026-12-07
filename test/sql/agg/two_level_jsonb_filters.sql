\pset format unaligned
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE facts_data (id int PRIMARY KEY, metrics jsonb, doc jsonb);
CREATE TABLE item_mappings (src_cat text, src_sub text, cat text, sub text, divisor int);
CREATE UNIQUE INDEX item_mappings_key ON item_mappings (src_cat, src_sub);
INSERT INTO item_mappings VALUES ('r1', 's1', 'c1', 's1', 1), ('r2', 's2', 'c2', 's2', 1);
INSERT INTO facts_data
SELECT i, CASE i % 5 WHEN 0 THEN NULL WHEN 1 THEN '{}' WHEN 2 THEN '{"overall":null}'
                     WHEN 3 THEN '{"overall":10}' ELSE '{"overall":9}' END::jsonb,
       CASE WHEN i % 2 = 0 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', CASE WHEN i % 2 = 0 THEN 'c1' ELSE 'r1' END,
                            'sub', 's1', 'polarity', CASE i % 3 WHEN 0 THEN 'neg' WHEN 1 THEN 'pos' END,
                            'score', 2),
         jsonb_build_object('cat', CASE WHEN i % 2 = 0 THEN 'c2' ELSE 'r2' END,
                            'sub', 's2', 'polarity', 'neg', 'score', CASE WHEN i % 4 <> 0 THEN 6 END)))
FROM generate_series(1, 384) i;
INSERT INTO facts_data VALUES (385, '{"overall":10}', '{}'), (386, '{"overall":10}', NULL);
UPDATE facts_data SET metrics = '{"overall":"10"}' WHERE id = 1;
VACUUM (FREEZE, ANALYZE) facts_data, item_mappings;
CREATE INDEX facts_col ON facts_data USING sift_col (id, metrics, doc)
WITH (paths = 'metrics.overall float8, doc.mapped astext, doc.items[]{cat astext, sub astext, polarity astext, score float8}');
CREATE STATISTICS facts_stats ON (((metrics->>'overall')::float8)) FROM facts_data;
ANALYZE facts_data;

CREATE FUNCTION pg_temp.items(mapped bool) RETURNS text LANGUAGE sql AS $$
  SELECT format($q$
    SELECT %s, i.polarity, i.score
    FROM LATERAL (
      SELECT cat, sub, polarity, score
      FROM jsonb_to_recordset(f.doc['items']) AS o(cat text, sub text, polarity text, score float8)
      WHERE score IS NOT NULL
    ) i %s
  $q$,
    CASE WHEN mapped THEN $m$
      CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.cat ELSE m.cat END AS cat,
      CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.sub ELSE m.sub END AS sub
    $m$ ELSE 'i.cat, i.sub' END,
    CASE WHEN mapped THEN $m$
      LEFT JOIN LATERAL (
        SELECT cat, sub FROM item_mappings
        WHERE src_cat = i.cat AND src_sub = i.sub AND cat IS NOT NULL
          AND NOT jsonb_exists(f.doc, 'mapped')
        LIMIT 1
      ) m ON true
    $m$ ELSE '' END);
$$;

CREATE FUNCTION pg_temp.rollup(pred text) RETURNS text LANGUAGE sql AS $$
  SELECT format($q$
    WITH facts AS (
      SELECT f.id, f.doc FROM facts_data f WHERE %s
    ), mapped_items AS MATERIALIZED (
      SELECT f.id, i.* FROM facts f CROSS JOIN LATERAL (%s) i
      WHERE i.cat IS NOT NULL
    ), arms AS (
      SELECT id, cat, sub, max(score) score, count(*) n FROM mapped_items GROUP BY 1, 2, 3
      UNION ALL
      SELECT id, cat, NULL::text, max(score), count(*) FROM mapped_items GROUP BY 1, 2
      UNION ALL
      SELECT f.id, NULL::text, NULL::text, max(i.score), count(*) FROM facts f
      CROSS JOIN LATERAL (%s) i GROUP BY 1
    )
    SELECT cat, sub, count(DISTINCT id), max(score), sum(n) FROM arms GROUP BY 1, 2
  $q$, pred, pg_temp.items(true), pg_temp.items(false));
$$;

CREATE FUNCTION pg_temp.check_rollup(label text, pred text, expected_state text DEFAULT '00000', want_plan bool DEFAULT true)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.rollup(pred);
  enabled text;
  plan jsonb;
  outcome text;
  pg_message text;
  message text;
BEGIN
  FOREACH enabled IN ARRAY ARRAY['off', 'on'] LOOP
    PERFORM set_config('sift.enable_agg', enabled, true);
    IF enabled = 'on' AND want_plan THEN
      EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
      IF NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate" && @."Input Aggregate Count" == 3)')
         OR jsonb_path_exists(plan, '$.** ? (@."Node Type" == "CTE Scan" || @."Relation Name" == "facts_data")') THEN
        RAISE EXCEPTION '% did not inline and fuse: %', label, plan;
      END IF;
    END IF;
    BEGIN
      EXECUTE format('CREATE TEMP TABLE q_%s ON COMMIT DROP AS %s', enabled, q);
      outcome := '00000';
    EXCEPTION WHEN data_exception THEN
      GET STACKED DIAGNOSTICS outcome = RETURNED_SQLSTATE, message = MESSAGE_TEXT;
    END;
    IF outcome <> expected_state THEN
      RAISE EXCEPTION '% with sift.enable_agg=%: expected %, got %', label, enabled, expected_state, outcome;
    END IF;
    IF enabled = 'off' THEN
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

SELECT pg_temp.check_rollup('cast', $q$CAST(f.metrics->>'overall' AS float8) = 10$q$);
SELECT pg_temp.check_rollup('raw EXISTS', format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.polarity IN ('neg'))$q$, pg_temp.items(false)));
SELECT pg_temp.check_rollup('mapped EXISTS', format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.cat IN ('c1'))$q$, pg_temp.items(true)));
SELECT pg_temp.check_rollup('mapped EXISTS with polarity', format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.cat IN ('c1') AND o.polarity = 'neg')$q$, pg_temp.items(true)));

BEGIN;
UPDATE facts_data SET metrics = '{"overall":"invalid"}', doc = '{"items":[]}' WHERE id = 1;
SELECT pg_temp.check_rollup('malformed float', $q$CAST(f.metrics->>'overall' AS float8) = 10$q$, '22P02');
ROLLBACK;
BEGIN;
UPDATE facts_data SET doc = '{"items":{}}' WHERE id = 1;
SELECT pg_temp.check_rollup('non-array items', format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.polarity IN ('neg'))$q$, pg_temp.items(false)), '22023');
ROLLBACK;
BEGIN;
UPDATE item_mappings SET divisor = 0 WHERE src_cat = 'r1';
SELECT pg_temp.check_rollup('raising lookup', format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.cat IN ('c1'))$q$, replace(pg_temp.items(true), 'AND cat IS NOT NULL', 'AND 1 / divisor > 0 AND cat IS NOT NULL')),
  '22012', false);
ROLLBACK;

DROP TABLE facts_data, item_mappings;
RESET sift.async_maintenance;
RESET max_parallel_workers_per_gather;
RESET jit;
