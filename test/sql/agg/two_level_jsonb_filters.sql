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

CREATE FUNCTION pg_temp.rollup(pred text, arg text DEFAULT 'score', raw_arg text DEFAULT 'score',
  direct_avg bool DEFAULT false) RETURNS text LANGUAGE sql AS $$
  SELECT format($q$
    WITH facts AS (
      SELECT f.id, f.doc FROM facts_data f WHERE %1$s
    ), mapped_items AS MATERIALIZED (
      SELECT f.id, i.* FROM facts f CROSS JOIN LATERAL (%2$s) i
      WHERE i.cat IS NOT NULL
    ), arms AS (
      SELECT id, cat, sub, avg(%3$s) score, count(*) n FROM mapped_items GROUP BY 1, 2, 3
      UNION ALL
      SELECT id, cat, NULL::text, avg(%3$s), count(*) FROM mapped_items GROUP BY 1, 2
      UNION ALL
      SELECT f.id, NULL::text, NULL::text, %4$s(%5$s), count(*) FROM facts f
      CROSS JOIN LATERAL (%6$s) i GROUP BY 1
    )
    SELECT cat, sub, count(DISTINCT id), max(score), sum(n) FROM arms GROUP BY 1, 2
  $q$, pred, pg_temp.items(true), arg, CASE WHEN direct_avg THEN 'avg' ELSE 'max' END, raw_arg, pg_temp.items(false));
$$;

CREATE FUNCTION pg_temp.predicates() RETURNS TABLE (label text, pred text) LANGUAGE sql AS $$
  VALUES ('cast', $q$CAST(f.metrics->>'overall' AS float8) = 10$q$),
         ('raw EXISTS', format($q$EXISTS (SELECT * FROM LATERAL (%s) o WHERE o.polarity = 'neg')$q$, pg_temp.items(false))),
         ('mapped EXISTS', format($q$EXISTS (SELECT * FROM LATERAL (%s) o WHERE o.cat = 'c1')$q$, pg_temp.items(true)));
$$;

CREATE FUNCTION pg_temp.check_rollup(label text, q text, expected_state text DEFAULT '00000',
  want_plan bool DEFAULT true, kept_cte text DEFAULT NULL, competing_state text DEFAULT NULL)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  trial record;
  plan jsonb;
  outcome text;
  pg_message text;
  message text;
BEGIN
  FOR trial IN
    SELECT * FROM (VALUES ('off', 'on', ARRAY[expected_state]),
                          ('off', 'off', ARRAY[competing_state]),
                          ('on', 'on', array_remove(ARRAY[expected_state, competing_state], NULL)))
      AS modes(sift, hashagg, states) WHERE states[1] IS NOT NULL ORDER BY sift
  LOOP
    PERFORM set_config('sift.enable_agg', trial.sift, true);
    PERFORM set_config('sift.enable_col_scan', trial.sift, true);
    PERFORM set_config('enable_hashagg', trial.hashagg, true);
    IF trial.sift = 'on' AND (want_plan OR kept_cte IS NOT NULL) THEN
      EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
      IF want_plan AND (
         NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate" && @."Input Aggregate Count" == 3)')
         OR jsonb_path_exists(plan, '$.** ? (@."Node Type" == "CTE Scan" || @."Relation Name" == "facts_data")')) THEN
        RAISE EXCEPTION '% did not inline and fuse: %', label, plan;
      END IF;
      IF kept_cte IS NOT NULL AND NOT jsonb_path_exists(plan,
          '$.** ? (@."Node Type" == "CTE Scan" && @."CTE Name" == $cte)', jsonb_build_object('cte', kept_cte)) THEN
        RAISE EXCEPTION '% inlined %: %', label, kept_cte, plan;
      END IF;
    END IF;
    BEGIN
      EXECUTE format('CREATE TEMP TABLE q_%s ON COMMIT DROP AS %s', trial.sift, q);
      outcome := '00000';
    EXCEPTION WHEN data_exception THEN
      GET STACKED DIAGNOSTICS outcome = RETURNED_SQLSTATE, message = MESSAGE_TEXT;
    END;
    IF outcome <> ALL (trial.states) THEN
      RAISE EXCEPTION '% with sift.enable_agg=%, enable_hashagg=%: expected %, got %',
        label, trial.sift, trial.hashagg, trial.states, outcome;
    END IF;
    IF trial.sift = 'off' THEN
      pg_message := message;
    ELSIF competing_state IS NULL AND message IS DISTINCT FROM pg_message THEN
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
SELECT pg_temp.check_rollup('mapped EXISTS with polarity', pg_temp.rollup(format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.cat IN ('c1') AND o.polarity = 'neg')$q$, pg_temp.items(true))));

SELECT pg_temp.check_rollup('direct reader', pg_temp.rollup(pred, direct_avg => true), want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';
SELECT pg_temp.check_rollup(arm || ': ' || arg,
  pg_temp.rollup(pred, CASE WHEN arm = 'mapped' THEN arg ELSE 'score' END, CASE WHEN arm = 'raw' THEN arg ELSE 'score' END),
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() CROSS JOIN (VALUES ('1 / score'), ('score + score')) args(arg)
CROSS JOIN (VALUES ('mapped'), ('raw')) arms(arm)
WHERE label = 'cast' ORDER BY arm, arg;
SELECT pg_temp.check_rollup('filtered mapped reader',
  replace(pg_temp.rollup(pred), 'FROM mapped_items GROUP BY', 'FROM mapped_items WHERE score > 0 GROUP BY'),
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';
SELECT pg_temp.check_rollup('mapped reader with HAVING',
  replace(pg_temp.rollup(pred), 'GROUP BY 1, 2, 3', 'GROUP BY 1, 2, 3 HAVING avg(score) > 0'),
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';
SELECT pg_temp.check_rollup('limited reader', pg_temp.rollup(pred) || ' ORDER BY 1, 2 LIMIT 1',
  want_plan => false, kept_cte => 'facts')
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
UPDATE facts_data SET doc = '{"items":[{"cat":"r1","sub":"s1","score":0}]}' WHERE id = 1;
SELECT pg_temp.check_rollup('raising division', pg_temp.rollup(pred, '1 / score'), '22012',
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';
ROLLBACK;
BEGIN;
INSERT INTO facts_data VALUES (387, '{"overall":10}',
  '{"mapped":true,"items":[{"cat":"c1","sub":"s1","polarity":"neg","score":1e308},{"cat":"c1","sub":"s1","polarity":"neg","score":1e308}]}');
SELECT pg_temp.check_rollup(label || ': overflow', pg_temp.rollup(pred), '22003')
FROM pg_temp.predicates() ORDER BY label;
SELECT pg_temp.check_rollup('raising addition', pg_temp.rollup(pred, 'score + score'), '22003',
  want_plan => false, kept_cte => 'facts')
FROM pg_temp.predicates() WHERE label = 'cast';

-- Hash aggregation may overflow before PostgreSQL demands the later CTE row. Sort reads that row first.
INSERT INTO facts_data VALUES (388, '{"overall":"invalid"}', '{"items":{}}');
SELECT pg_temp.check_rollup(label || ': competing errors', pg_temp.rollup(pred), '22003',
  competing_state => CASE WHEN label = 'cast' THEN '22P02' ELSE '22023' END)
FROM pg_temp.predicates() ORDER BY label;
ROLLBACK;
BEGIN;
UPDATE item_mappings SET divisor = 0 WHERE src_cat = 'r1';
SELECT pg_temp.check_rollup('raising lookup', pg_temp.rollup(format($q$EXISTS (SELECT * FROM LATERAL (%s) o
  WHERE o.cat IN ('c1'))$q$, replace(pg_temp.items(true), 'AND cat IS NOT NULL', 'AND 1 / divisor > 0 AND cat IS NOT NULL'))),
  '22012', want_plan => false);
ROLLBACK;

DROP TABLE facts_data, item_mappings;
RESET sift.async_maintenance;
RESET max_parallel_workers_per_gather;
RESET jit;
