-- Analytics Track 8B / Worker 1 (RC1): agg_planned_query_may_raise() skips
-- pulled-up and removed-join RTE_SUBQUERY entries and walks subrel->subroot so
-- PG18's remove_unused_subquery_outputs() dead casts do not falsely flag _ranked
-- as raising, while preserving exact raising semantics when a cast is live.
-- F2-focused, <1s wall time, 100% anonymized.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL jit = off;

CREATE TEMP TABLE entities (id int PRIMARY KEY, tier int NOT NULL);
CREATE TEMP TABLE entity_clusters (cluster_id int NOT NULL, entity_id int NOT NULL);
CREATE TEMP TABLE facts (
  id bigserial PRIMARY KEY,
  entity_id int NOT NULL,
  ts date NOT NULL,
  doc jsonb NOT NULL,
  items jsonb NOT NULL
);

INSERT INTO entities SELECT g, (g % 3) + 1 FROM generate_series(1, 500) g;
INSERT INTO entity_clusters SELECT 1, g FROM generate_series(1, 200) g;
INSERT INTO entity_clusters SELECT 2, g FROM generate_series(201, 400) g;
-- Cluster 3: intentionally empty (E1 soundness check)
-- Cluster 4: entity 499 with non-numeric doc->>'overall' (dead vs live cast soundness)
INSERT INTO entity_clusters VALUES (4, 499);

INSERT INTO facts (entity_id, ts, doc, items)
SELECT
  CASE WHEN g <= 6000 THEN ((g - 1) % 15) + 1 ELSE ((g * 37) % 490) + 1 END,
  CASE WHEN g <= 6000 THEN DATE '2025-01-01' + ((g * 7) % 360) ELSE DATE '2024-01-01' + ((g * 13) % 360) END,
  jsonb_build_object(
    'overall',     ((g % 5) + 1)::text,
    'overall_sub', (((g + 1) % 5) + 1)::text,
    'metric_a',    (((g + 2) % 5) + 1)::text,
    'metric_b',    (((g + 3) % 5) + 1)::text,
    'metric_c',    (((g + 4) % 5) + 1)::text
  ),
  jsonb_build_object(
    'entries',
    jsonb_build_array(
      jsonb_build_object(
        'cat',   CASE g % 3 WHEN 0 THEN 'alpha' WHEN 1 THEN 'beta' ELSE 'gamma' END,
        'sub',   CASE g % 2 WHEN 0 THEN 'sub_1' ELSE 'sub_2' END,
        'score', CASE WHEN g % 3 = 0 THEN 1 ELSE -1 END
      ),
      jsonb_build_object(
        'cat',   CASE (g + 1) % 3 WHEN 0 THEN 'alpha' WHEN 1 THEN 'beta' ELSE 'gamma' END,
        'sub',   'sub_3',
        'score', 1
      )
    )
  )
FROM generate_series(1, 20000) g;

INSERT INTO facts (entity_id, ts, doc, items)
VALUES (
  499,
  DATE '2025-06-15',
  '{"overall":"not_a_float","overall_sub":"4"}'::jsonb,
  '{"entries":[{"cat":"alpha","sub":"sub_1","score":1}]}'::jsonb
);

CREATE INDEX facts_sift_idx ON facts USING sift_col (id, entity_id, ts, doc, items);
CREATE INDEX facts_entity_ts_idx ON facts (entity_id, ts);
CREATE INDEX ec_cluster_entity_idx ON entity_clusters (cluster_id, entity_id);
ANALYZE entities, entity_clusters, facts;

CREATE FUNCTION pg_temp.explain_lines(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE rec record;
BEGIN
  FOR rec IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP
    RETURN NEXT rec."QUERY PLAN";
  END LOOP;
END;
$$;

CREATE FUNCTION pg_temp.plan_probe(label text, sql_text text)
RETURNS TABLE(
  case_name text,
  sift_agg int,
  sift_two int,
  pg_fact_scan int,
  why_slug text,
  parity_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
  plan_txt text;
  sift_res text;
  pg_res text;
  slugs text;
BEGIN
  SELECT string_agg(line, E'\n') INTO plan_txt
  FROM pg_temp.explain_lines(sql_text) AS line;

  SELECT
    (SELECT count(*) FROM regexp_matches(plan_txt, 'Sift (Join Key )?Aggregate', 'g')),
    (SELECT count(*) FROM regexp_matches(plan_txt, 'Sift Two-Level Aggregate', 'g')),
    (SELECT count(*) FROM regexp_matches(plan_txt, '(Seq Scan|Bitmap Heap Scan|Index Scan|Index Only Scan)[^\n]* on facts', 'g'))
  INTO sift_agg, sift_two, pg_fact_scan;

  SELECT string_agg(DISTINCT w.slug, ',') INTO slugs
  FROM sift.explain_why(sql_text) w
  WHERE NOT w.used AND w.slug IS NOT NULL;

  EXECUTE format('SELECT coalesce(jsonb_agg(t)::text, ''[]'') FROM (SELECT * FROM (%s) q ORDER BY 1, 2) t', sql_text)
    INTO sift_res;
  SET LOCAL sift.enable_agg = off;
  EXECUTE format('SELECT coalesce(jsonb_agg(t)::text, ''[]'') FROM (SELECT * FROM (%s) q ORDER BY 1, 2) t', sql_text)
    INTO pg_res;
  SET LOCAL sift.enable_agg = on;

  case_name := label;
  why_slug := slugs;
  parity_ok := (sift_res = pg_res);
  RETURN NEXT;
END;
$$;

CREATE FUNCTION pg_temp.err_probe(label text, sql_text text)
RETURNS TABLE(case_name text, sift_out text, pg_out text, match_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE s_out text; p_out text;
BEGIN
  BEGIN EXECUTE sql_text; s_out := 'OK';
  EXCEPTION WHEN OTHERS THEN s_out := 'ERR:' || SQLSTATE;
  END;
  SET LOCAL sift.enable_agg = off;
  BEGIN EXECUTE sql_text; p_out := 'OK';
  EXCEPTION WHEN OTHERS THEN p_out := 'ERR:' || SQLSTATE;
  END;
  SET LOCAL sift.enable_agg = on;
  case_name := label; sift_out := s_out; pg_out := p_out; match_ok := (s_out = p_out);
  RETURN NEXT;
END;
$$;

-- S1_control: unconditionally-first top-N semi-join with dead float8 cast
SELECT * FROM pg_temp.plan_probe(
  'S1_control_uncond_first',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  )
  SELECT p.period_id, r.key,
         round(avg(CAST(r.value AS float8))::numeric, 4) AS avg_val,
         count(*) AS cnt
  FROM facts f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id,
               row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id,
                 count(f2.id) AS cnt,
                 avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked
      WHERE _ranked._rn <= 5
      LIMIT 5
    )
  GROUP BY p.period_id, r.key
  $$
)
UNION ALL
-- S2a: jsonb_each + WHERE r.key filter + outer cluster semi-join + dead float8 cast & useless LEFT JOIN prev
SELECT * FROM pg_temp.plan_probe(
  'S2a_each_filtered_dead_cast',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  )
  SELECT p.period_id, r.key,
         round(avg(CAST(r.value AS float8))::numeric, 4) AS avg_val,
         count(*) AS cnt
  FROM facts f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
    AND ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id,
               row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id,
                 count(f2.id) AS cnt,
                 avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
        LEFT JOIN (
          SELECT f3.entity_id,
                 count(f3.id) AS cnt,
                 avg(CAST(f3.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f3
          WHERE f3.entity_id IN (SELECT ec3.entity_id FROM entity_clusters ec3 WHERE ec3.cluster_id = 1)
            AND f3.ts >= DATE '2024-01-01' AND f3.ts <= DATE '2024-12-31'
          GROUP BY f3.entity_id
        ) prev ON prev.entity_id = cur.entity_id
      ) _ranked
      WHERE _ranked._rn <= 5
    )
  GROUP BY p.period_id, r.key
  $$
)
UNION ALL
-- S2a_dead_bad_cast: cluster 4 (entity 499) has 'not_a_float' in doc->>'overall',
-- but score_avg is dead -> OK + full Sift (no spurious 22P02, pg_fact_scan = 0)
SELECT * FROM pg_temp.plan_probe(
  'S2a_dead_bad_cast_ignored',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
  )
  SELECT p.period_id, r.key, count(*) AS cnt
  FROM facts f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE r.key = 'overall_sub'
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id IN (1, 4))
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id,
               row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id,
                 count(f2.id) AS cnt,
                 avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id IN (1, 4))
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
        LEFT JOIN (
          SELECT f3.entity_id,
                 avg(CAST(f3.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f3
          WHERE f3.entity_id IN (SELECT ec3.entity_id FROM entity_clusters ec3 WHERE ec3.cluster_id IN (1, 4))
            AND f3.ts >= DATE '2025-01-01' AND f3.ts <= DATE '2025-12-31'
          GROUP BY f3.entity_id
        ) prev ON prev.entity_id = cur.entity_id
      ) _ranked
      WHERE _ranked._rn <= 5
    )
  GROUP BY p.period_id, r.key
  $$
)
UNION ALL
-- S3a: 1-arm two-level jsonb_to_recordset (dead cast)
SELECT * FROM pg_temp.plan_probe(
  'S3a_twolevel_1arm_dead',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  )
  SELECT period_id, cat, count(*) AS fact_cnt, sum(pos_cnt) AS pos_total
  FROM (
    SELECT p.period_id, f.id, e.cat, count(*) FILTER (WHERE e.score > 0) AS pos_cnt
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, sub text, score int)
    WHERE ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
      AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
      AND f.entity_id IN (
        SELECT _ranked.entity_id FROM (
          SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
          FROM (
            SELECT f2.entity_id, count(f2.id) AS cnt, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
            FROM facts f2
            WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
              AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
            GROUP BY f2.entity_id
          ) cur
        ) _ranked WHERE _ranked._rn <= 5
      )
    GROUP BY p.period_id, f.id, e.cat
  ) inner_g
  GROUP BY period_id, cat
  $$
);

-- Soundness when the cast IS live (score_avg used in ORDER BY):
-- E1: empty outer cluster (cluster_id = 3) MUST NOT raise when _ranked has a live bad cast (cluster_id = 4)
-- E2: non-empty outer cluster (cluster_id = 1) + live bad cast (cluster_id = 4) MUST raise 22P02
-- S1_live_uncond: unconditionally-first live bad cast MUST raise 22P02 under Sift Aggregate too
SELECT * FROM pg_temp.err_probe(
  'E1_empty_cluster_live_bad_cast',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
  )
  SELECT p.period_id, r.key, count(*)
  FROM facts f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 3)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 4)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5
    )
  GROUP BY p.period_id, r.key
  $$
)
UNION ALL
SELECT * FROM pg_temp.err_probe(
  'E2_nonempty_cluster_live_bad_cast',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
  )
  SELECT p.period_id, r.key, count(*)
  FROM facts f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 4)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5
    )
  GROUP BY p.period_id, r.key
  $$
)
UNION ALL
SELECT * FROM pg_temp.err_probe(
  'S1_live_bad_cast_uncond',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
  )
  SELECT p.period_id, r.key, count(*)
  FROM facts f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 4)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY p.period_id, r.key
  $$
);

ROLLBACK;
