-- Analytics Track 8B / Worker 2 (analytics-8b2-dim-guard):
-- Guarded-first raising dimension analysis (dim_guard.c), two-phase guarded dim loading
-- in sift_agg_star_open(), skip semi-dim chaining when a raising dim exists (shape.c),
-- and guard_dims pack/unpack (spec_pack.c).
-- F2-first: full Sift Aggregate / Two-Level plan assertions on Format 2; correctness/no-crash
-- parity on Format 1.
BEGIN;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', true); END IF; END $$;
SET LOCAL client_min_messages = warning;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL jit = off;

CREATE SCHEMA t8b2_dg;
SET LOCAL search_path = t8b2_dg, sift, public;

CREATE TABLE entities (id int PRIMARY KEY, tier int NOT NULL);
CREATE TABLE entity_clusters (cluster_id int NOT NULL, entity_id int NOT NULL);
CREATE TABLE facts (
  id bigserial PRIMARY KEY,
  entity_id int NOT NULL,
  ts date NOT NULL,
  doc jsonb NOT NULL,
  items jsonb NOT NULL
);

INSERT INTO entities SELECT g, (g % 3) + 1 FROM generate_series(1, 500) g;
INSERT INTO entity_clusters SELECT 1, g FROM generate_series(1, 200) g;
INSERT INTO entity_clusters SELECT 2, g FROM generate_series(201, 400) g;
-- Cluster 3: pre-populated for ANALYZE so planner picks the same outer Sift plan as E2, then emptied (E1 soundness)
INSERT INTO entity_clusters SELECT 3, g FROM generate_series(1, 200) g;
-- Cluster 4: entity 499 with non-numeric doc->>'overall' (E1/E2 soundness)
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

CREATE TABLE facts_f1 (LIKE facts);
INSERT INTO facts_f1 SELECT * FROM facts WHERE id <= 2000 OR entity_id = 499;
SET LOCAL sift.test_create_format1 = on;
CREATE INDEX facts_f1_sift_idx ON facts_f1 USING sift_col (id, entity_id, ts, doc, items);
SET LOCAL sift.test_create_format1 = off;
CREATE INDEX facts_f1_entity_ts_idx ON facts_f1 (entity_id, ts);

ANALYZE entities, entity_clusters, facts, facts_f1;
DELETE FROM entity_clusters WHERE cluster_id = 3;

CREATE FUNCTION explain_text(sql_text text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  rec record;
  out_txt text := '';
BEGIN
  FOR rec IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP
    out_txt := out_txt || rec."QUERY PLAN" || E'\n';
  END LOOP;
  RETURN out_txt;
END;
$$;

CREATE FUNCTION plan_probe(label text, sql_text text)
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
  plan_txt := explain_text(sql_text);

  SELECT
    (SELECT count(*) FROM regexp_matches(plan_txt, 'Sift (Join Key )?Aggregate', 'g')),
    (SELECT count(*) FROM regexp_matches(plan_txt, 'Sift Two-Level Aggregate', 'g')),
    (SELECT count(*) FROM regexp_matches(plan_txt, '(Seq Scan|Bitmap Heap Scan|Index Scan|Index Only Scan)[^\n]* on facts\M', 'g'))
  INTO sift_agg, sift_two, pg_fact_scan;

  SELECT coalesce(string_agg(DISTINCT w.slug, ',' ORDER BY w.slug), '') INTO slugs
  FROM sift.explain_why(sql_text) w
  WHERE NOT w.used AND w.slug IS NOT NULL;

  EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text)
    INTO sift_res;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text)
    INTO pg_res;
  PERFORM set_config('sift.enable_agg', 'on', true);

  case_name := label;
  why_slug := slugs;
  parity_ok := (sift_res = pg_res);
  RETURN NEXT;
END;
$$;

CREATE FUNCTION err_probe(label text, sql_text text)
RETURNS TABLE(
  case_name text,
  outer_sift boolean,
  sift_out text,
  pg_out text,
  match_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
  plan_txt text;
  s_out text;
  p_out text;
BEGIN
  plan_txt := explain_text(sql_text);
  outer_sift := split_part(plan_txt, E'\n', 1) LIKE 'Custom Scan (Sift Aggregate)%';

  BEGIN
    EXECUTE sql_text;
    s_out := 'OK';
  EXCEPTION WHEN OTHERS THEN
    s_out := 'ERR:' || SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'off', true);
  BEGIN
    EXECUTE sql_text;
    p_out := 'OK';
  EXCEPTION WHEN OTHERS THEN
    p_out := 'ERR:' || SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'on', true);

  case_name := label;
  sift_out := s_out;
  pg_out := p_out;
  match_ok := (s_out = p_out);
  RETURN NEXT;
END;
$$;

CREATE FUNCTION f1_parity(label text, sql_text text)
RETURNS TABLE(case_name text, sift_out text, pg_out text, parity_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE
  s_out text;
  p_out text;
BEGIN
  BEGIN
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text) INTO s_out;
    s_out := 'OK:' || s_out;
  EXCEPTION WHEN OTHERS THEN
    s_out := 'ERR:' || SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'off', true);
  BEGIN
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text) INTO p_out;
    p_out := 'OK:' || p_out;
  EXCEPTION WHEN OTHERS THEN
    p_out := 'ERR:' || SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'on', true);

  case_name := label;
  sift_out := CASE WHEN s_out LIKE 'ERR:%' THEN s_out ELSE 'OK' END;
  pg_out := CASE WHEN p_out LIKE 'ERR:%' THEN p_out ELSE 'OK' END;
  parity_ok := (s_out = p_out);
  RETURN NEXT;
END;
$$;

-- S2b: jsonb_each_text + WHERE r.key filter + outer cluster semi-join + live float8 cast in ORDER BY
SELECT * FROM plan_probe(
  'S2b_each_filtered_live_cast',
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
               row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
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
);

-- S3b: 1-arm two-level jsonb_to_recordset with live float8 cast in ORDER BY
SELECT * FROM plan_probe(
  'S3b_twolevel_1arm_live',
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
          SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
          FROM (
            SELECT f2.entity_id, count(f2.id) AS cnt, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
            FROM facts f2
            WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
              AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
            GROUP BY f2.entity_id
          ) cur
        ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
      )
    GROUP BY p.period_id, f.id, e.cat
  ) inner_g
  GROUP BY period_id, cat
  $$
);

-- Star join (agg/star/plan.c) with guarded raising dim
SELECT * FROM plan_probe(
  'Star_guarded_raising_dim',
  $$
  SELECT f.entity_id, count(*) AS cnt
  FROM facts f
  WHERE ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY f.entity_id
  $$
);

-- MergeJoin guarded-first path (enable_hashjoin = off)
SET LOCAL enable_hashjoin = off;
SELECT * FROM plan_probe(
  'S2b_mergejoin_guard',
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
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY p.period_id, r.key
  $$
);
SET LOCAL enable_hashjoin = on;

-- Unchained semi-dim beside entities inner join (shape.c:700) with agg_force = on
SET LOCAL sift.agg_force = on;
SELECT * FROM plan_probe(
  'S2b_entities_unchained_guard',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  )
  SELECT p.period_id, e.tier, r.key,
         round(avg(CAST(r.value AS float8))::numeric, 4) AS avg_val,
         count(*) AS cnt
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
    AND ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY p.period_id, e.tier, r.key
  $$
);
SET LOCAL sift.agg_force = off;

-- E1: Soundness — empty outer cluster (cluster_id = 3) MUST NOT raise even when _ranked has live bad cast (cluster_id = 4)
SELECT * FROM err_probe(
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
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY p.period_id, r.key
  $$
);

-- E2: Soundness — non-empty outer cluster (cluster_id = 1) + live bad cast (cluster_id = 4) MUST raise 22P02
SELECT * FROM err_probe(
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
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY p.period_id, r.key
  $$
);

-- ReScan soundness: empty outer cluster repeated across LATERAL rescan
SELECT * FROM f1_parity(
  'E1_rescan_empty_guard',
  $$
  SELECT c.cid, coalesce(sub.cnt, 0) AS cnt
  FROM (VALUES (3), (3)) c(cid)
  LEFT JOIN LATERAL (
    SELECT count(*) AS cnt
    FROM facts f
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = c.cid)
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
        ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
      )
  ) sub ON true
  $$
);

-- Format 1 correctness / no-crash parity
SELECT * FROM f1_parity(
  'F1_S2b_each_filtered_live_cast',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  )
  SELECT p.period_id, r.key,
         round(avg(CAST(r.value AS float8))::numeric, 4) AS avg_val,
         count(*) AS cnt
  FROM facts_f1 f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
    AND ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts_f1 f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY p.period_id, r.key
  $$
);

SELECT * FROM f1_parity(
  'F1_E1_empty_cluster_live_bad_cast',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
  )
  SELECT p.period_id, r.key, count(*)
  FROM facts_f1 f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 3)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts_f1 f2
          WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 4)
            AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5 LIMIT 5
    )
  GROUP BY p.period_id, r.key
  $$
);

SELECT * FROM f1_parity(
  'F1_E2_nonempty_cluster_live_bad_cast',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
  )
  SELECT p.period_id, r.key, count(*)
  FROM facts_f1 f
  JOIN periods p ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each_text(f.doc) r(key, value)
  WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
    AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
    AND f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, avg(CAST(f2.doc ->> 'overall' AS float8)) AS score_avg
          FROM facts_f1 f2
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
