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

-- Neon Batch G #2: HAVING sum(f.s::int) > 0 raises 22P02 on row 1 before outer NestLoop row 2 (22012)
CREATE TABLE facts_cast (id bigint, entity_id int, tag int, s text, pad text DEFAULT repeat('x', 200));
INSERT INTO facts_cast (id, entity_id, tag, s) VALUES (1, 1, 1, 'bad');
INSERT INTO facts_cast (id, entity_id, tag, s) SELECT g, 2 + (g % 1999), g % 5, '1' FROM generate_series(2, 20000) g;
CREATE INDEX facts_cast_ent_idx ON facts_cast USING hash (entity_id);
CREATE INDEX facts_cast_sift_idx ON facts_cast USING sift_col (id, entity_id, tag, s);
CREATE TABLE dim_div0 (entity_id int, denom int);
INSERT INTO dim_div0 VALUES (1, 1), (2, 0);
ANALYZE facts_cast, dim_div0;

SET LOCAL enable_sort = off;
SELECT * FROM err_probe(
  'E3_nestloop_having_22p02_before_22012',
  $$
  SELECT f.tag
  FROM facts_cast f
  JOIN dim_div0 d ON d.entity_id = f.entity_id
  WHERE 1 / d.denom > 0
  GROUP BY f.tag
  HAVING sum(f.s::int) > 0
  $$
);
SET LOCAL enable_sort = on;

-- Neon Batch G #3: HashJoin with hash_outer_first=true and a NULL-key guard row still builds inner hash (22P02)
CREATE TABLE dim_null_guard (entity_id int);
INSERT INTO dim_null_guard SELECT NULL FROM generate_series(1, 500);
ANALYZE dim_null_guard;

SET LOCAL enable_nestloop = off;
SET LOCAL enable_mergejoin = off;
SET LOCAL sift.agg_force = on;
SELECT * FROM err_probe(
  'E4_hash_outer_first_null_guard',
  $$
  SELECT f.entity_id, count(*)
  FROM facts f
  JOIN dim_null_guard ng ON ng.entity_id = f.entity_id
  WHERE f.ts = DATE '2025-06-15'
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
  GROUP BY f.entity_id
  $$
);
SET LOCAL sift.agg_force = off;
SET LOCAL enable_mergejoin = on;
SET LOCAL enable_nestloop = on;

-- Neon Batch G #4: nested CustomPath (Sift Join Filter) on sift_table with empty ec must not fool own_paths()
INSERT INTO entity_clusters SELECT 5, g FROM generate_series(1, 5) g;
CREATE TABLE facts_tbl (id bigint NOT NULL, entity_id int NOT NULL, ts date NOT NULL, doc jsonb NOT NULL, pad text) USING sift_table;
INSERT INTO facts_tbl SELECT id, entity_id, ts, doc, repeat('x', 200) FROM facts;
ANALYZE entity_clusters, facts_tbl;
DELETE FROM entity_clusters WHERE cluster_id = 5;

SELECT * FROM err_probe(
  'E5_sift_table_nested_join_filter_empty_ec',
  $$
  SELECT f.entity_id, count(*)
  FROM facts_tbl f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id
  WHERE ec.cluster_id = 5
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
  GROUP BY f.entity_id
  $$
);

ROLLBACK;

-- Composite-key partial-NULL guard parity under default GUCs (HashPath !hash_outer_first and MergePath):
-- When dims[g] has composite join keys (entity_id, region_id) and path_hashclauses/path_mergeclauses
-- only covers entity_id, Sift must refuse guarding on dims[g] so (1, NULL) raises 22P02 and (NULL, 1) returns OK.
CREATE SCHEMA t8b2_dg_comp;
SET search_path = t8b2_dg_comp, sift, public;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE facts_comp (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  region_id int NOT NULL,
  val int NOT NULL,
  doc jsonb NOT NULL,
  pad text DEFAULT repeat('x', 400)
);
INSERT INTO facts_comp (id, entity_id, region_id, val, doc)
SELECT g, 1 + (g % 10000), 1, 1, jsonb_build_object('overall', ((g % 5) + 1)::text)
FROM generate_series(1, 40000) g;
INSERT INTO facts_comp (id, entity_id, region_id, val, doc) VALUES (40001, 499, 1, 1, '{"overall":"bad"}'::jsonb);
CREATE INDEX facts_comp_sift_idx ON facts_comp USING sift_col (id, entity_id, region_id, val, doc);
CREATE INDEX facts_comp_reg_ent_idx ON facts_comp (region_id, entity_id);

CREATE TABLE dim_comp_hash (entity_id int, region_id int);
INSERT INTO dim_comp_hash SELECT g, 1 FROM generate_series(1, 50) g;

CREATE TABLE dim_comp_merge (entity_id int, region_id int, pad text DEFAULT repeat('x', 400));
INSERT INTO dim_comp_merge (entity_id, region_id) SELECT g, 1 FROM generate_series(1, 500) g;
CREATE INDEX dim_comp_merge_idx ON dim_comp_merge (entity_id) INCLUDE (region_id);

VACUUM ANALYZE facts_comp, dim_comp_hash, dim_comp_merge;

CREATE FUNCTION comp_err_probe(label text, sql_text text)
RETURNS TABLE(case_name text, outer_sift boolean, sift_out text, pg_out text, match_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE
  plan_txt text := '';
  rec record;
  s_out text;
  p_out text;
BEGIN
  FOR rec IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP
    plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
  END LOOP;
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

-- HashPath (!hash_outer_first): (1, NULL) -> ERR:22P02, (NULL, 1) -> OK; single-key control uses Sift Aggregate
DELETE FROM dim_comp_hash;
INSERT INTO dim_comp_hash VALUES (1, NULL);
SELECT * FROM comp_err_probe('E6_hash_comp_1_null', $$
SELECT count(f.val)
FROM facts_comp f
JOIN dim_comp_hash g ON g.entity_id = f.entity_id AND g.region_id = f.region_id
JOIN (
  SELECT _ranked.entity_id FROM (
    SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
    FROM (
      SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS score_avg
      FROM facts_comp f2
      GROUP BY f2.entity_id
    ) cur
  ) _ranked WHERE _ranked._rn <= 1000 LIMIT 1000
) d ON d.entity_id = g.entity_id
$$);
SELECT * FROM comp_err_probe('E6_hash_single_1_null_ctrl', $$
SELECT count(f.val)
FROM facts_comp f
JOIN dim_comp_hash g ON g.entity_id = f.entity_id
JOIN (
  SELECT _ranked.entity_id FROM (
    SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
    FROM (
      SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS score_avg
      FROM facts_comp f2
      GROUP BY f2.entity_id
    ) cur
  ) _ranked WHERE _ranked._rn <= 1000 LIMIT 1000
) d ON d.entity_id = g.entity_id
$$);

DELETE FROM dim_comp_hash;
INSERT INTO dim_comp_hash VALUES (NULL, 1);
SELECT * FROM comp_err_probe('E7_hash_comp_null_1', $$
SELECT count(f.val)
FROM facts_comp f
JOIN dim_comp_hash g ON g.entity_id = f.entity_id AND g.region_id = f.region_id
JOIN (
  SELECT _ranked.entity_id FROM (
    SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
    FROM (
      SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS score_avg
      FROM facts_comp f2
      GROUP BY f2.entity_id
    ) cur
  ) _ranked WHERE _ranked._rn <= 1000 LIMIT 1000
) d ON d.entity_id = g.entity_id
$$);
SELECT * FROM comp_err_probe('E7_hash_single_null_1_ctrl', $$
SELECT count(f.val)
FROM facts_comp f
JOIN dim_comp_hash g ON g.entity_id = f.entity_id
JOIN (
  SELECT _ranked.entity_id FROM (
    SELECT cur.entity_id, row_number() OVER (ORDER BY cur.score_avg DESC NULLS LAST, cur.entity_id ASC) AS _rn
    FROM (
      SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS score_avg
      FROM facts_comp f2
      GROUP BY f2.entity_id
    ) cur
  ) _ranked WHERE _ranked._rn <= 1000 LIMIT 1000
) d ON d.entity_id = g.entity_id
$$);

-- MergePath: (1, NULL) -> ERR:22P02, (NULL, 1) -> OK; single-key control uses Sift Aggregate
DELETE FROM dim_comp_merge;
INSERT INTO dim_comp_merge (entity_id, region_id) VALUES (1, NULL);
SELECT * FROM comp_err_probe('E8_merge_comp_1_null', $$
SELECT g.entity_id, count(f.val)
FROM facts_comp f
JOIN dim_comp_merge g ON g.entity_id = f.entity_id AND g.region_id = f.region_id
JOIN (
  SELECT d.entity_id FROM (
    SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS s
    FROM facts_comp f2
    GROUP BY f2.entity_id
    HAVING avg(CAST(f2.doc->>'overall' AS float8)) > 0
    ORDER BY f2.entity_id
    LIMIT 2000
  ) d
) q ON q.entity_id = g.entity_id
GROUP BY g.entity_id
$$);
SELECT * FROM comp_err_probe('E8_merge_single_1_null_ctrl', $$
SELECT g.entity_id, count(f.val)
FROM facts_comp f
JOIN dim_comp_merge g ON g.entity_id = f.entity_id
JOIN (
  SELECT d.entity_id FROM (
    SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS s
    FROM facts_comp f2
    GROUP BY f2.entity_id
    HAVING avg(CAST(f2.doc->>'overall' AS float8)) > 0
    ORDER BY f2.entity_id
    LIMIT 2000
  ) d
) q ON q.entity_id = g.entity_id
GROUP BY g.entity_id
$$);

DELETE FROM dim_comp_merge;
INSERT INTO dim_comp_merge (entity_id, region_id) VALUES (NULL, 1);
SELECT * FROM comp_err_probe('E9_merge_comp_null_1', $$
SELECT g.entity_id, count(f.val)
FROM facts_comp f
JOIN dim_comp_merge g ON g.entity_id = f.entity_id AND g.region_id = f.region_id
JOIN (
  SELECT d.entity_id FROM (
    SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS s
    FROM facts_comp f2
    GROUP BY f2.entity_id
    HAVING avg(CAST(f2.doc->>'overall' AS float8)) > 0
    ORDER BY f2.entity_id
    LIMIT 2000
  ) d
) q ON q.entity_id = g.entity_id
GROUP BY g.entity_id
$$);
SELECT * FROM comp_err_probe('E9_merge_single_null_1_ctrl', $$
SELECT g.entity_id, count(f.val)
FROM facts_comp f
JOIN dim_comp_merge g ON g.entity_id = f.entity_id
JOIN (
  SELECT d.entity_id FROM (
    SELECT f2.entity_id, avg(CAST(f2.doc->>'overall' AS float8)) AS s
    FROM facts_comp f2
    GROUP BY f2.entity_id
    HAVING avg(CAST(f2.doc->>'overall' AS float8)) > 0
    ORDER BY f2.entity_id
    LIMIT 2000
  ) d
) q ON q.entity_id = g.entity_id
GROUP BY g.entity_id
$$);

-- Neon td_order fixes (F2 + F1, default GUCs):
-- 1) need_split retry failure with non-equi SEMI filter returns [] vs PG (never drops joins)
-- 2) empty correlated post-td_after INNER & SEMI dim with bad scalar row returns [] vs PG
-- 3) 2-outer-dim parameterized composite index NestLoop(o, NestLoop(e, IndexScan(f))) skips bad row
CREATE TABLE lm_td (id int PRIMARY KEY, kind text NOT NULL, cat text NOT NULL, mapped text NOT NULL);
INSERT INTO lm_td VALUES (1, 'a', 'raw_a', 'cat_a'), (2, 'b', 'raw_b', 'cat_b');
INSERT INTO lm_td SELECT 10 + g, CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END, 'pad_' || g, 'p' || (g % 50) FROM generate_series(1, 12000) g;
CREATE UNIQUE INDEX lm_td_uniq ON lm_td (kind, cat);

CREATE TABLE ent_td (id int PRIMARY KEY, kind text NOT NULL, tier int NOT NULL);
INSERT INTO ent_td SELECT g, CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END, g FROM generate_series(1, 500) g;
CREATE TABLE ec_td (id int PRIMARY KEY, tier int NOT NULL);
INSERT INTO ec_td SELECT g, g FROM generate_series(1, 5000) g;
CREATE TABLE o_td_corr (id int NOT NULL, v int NOT NULL, w int NOT NULL, pad text DEFAULT repeat('x', 800));
INSERT INTO o_td_corr SELECT 1 + (g % 5000), g % 2, g % 2 FROM generate_series(1, 20000) g;

CREATE TABLE f_td2_f2 (id int PRIMARY KEY, entity_id int NOT NULL, o_id int NOT NULL, doc jsonb NOT NULL, tags jsonb NOT NULL);
INSERT INTO f_td2_f2 SELECT g, 1 + (g % 500), 1 + (g % 5000), '{"m1": 5.0}'::jsonb, '["raw_a"]'::jsonb FROM generate_series(1, 20000) g;
INSERT INTO f_td2_f2 VALUES (99998, 2, 99998, '{"m1": 5.0}'::jsonb, '"not_an_array"'::jsonb);
CREATE INDEX f_td2_f2_col ON f_td2_f2 USING sift_col (id, entity_id, o_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
CREATE TABLE f_td2_f1 (LIKE f_td2_f2 INCLUDING CONSTRAINTS);
INSERT INTO f_td2_f1 SELECT * FROM f_td2_f2;
SET sift.test_create_format1 = on;
CREATE INDEX f_td2_f1_col ON f_td2_f1 USING sift_col (id, entity_id, o_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
SET sift.test_create_format1 = off;

CREATE TABLE f_td3_f2 (id int PRIMARY KEY, entity_id int NOT NULL, o_id int NOT NULL, doc jsonb NOT NULL, tags jsonb NOT NULL, pad text DEFAULT repeat('x', 900));
INSERT INTO f_td3_f2 (id, entity_id, o_id, doc, tags)
SELECT g, 1 + (g % 1000), 1 + ((g / 1000) % 40), '{"m1": 5.0}'::jsonb, '["raw_a"]'::jsonb FROM generate_series(1, 40000) g;
INSERT INTO f_td3_f2 (id, entity_id, o_id, doc, tags) VALUES (99998, 2, 99, '{"m1": 5.0}'::jsonb, '"not_an_array"'::jsonb);
CREATE INDEX f_td3_f2_eo_idx ON f_td3_f2 (entity_id, o_id);
CREATE INDEX f_td3_f2_col ON f_td3_f2 USING sift_col (id, entity_id, o_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
CREATE TABLE f_td3_f1 (LIKE f_td3_f2 INCLUDING CONSTRAINTS);
INSERT INTO f_td3_f1 SELECT * FROM f_td3_f2;
CREATE INDEX f_td3_f1_eo_idx ON f_td3_f1 (entity_id, o_id);
SET sift.test_create_format1 = on;
CREATE INDEX f_td3_f1_col ON f_td3_f1 USING sift_col (id, entity_id, o_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
SET sift.test_create_format1 = off;
ANALYZE lm_td, ent_td, ec_td, o_td_corr, f_td2_f2, f_td2_f1, f_td3_f2, f_td3_f1;

CREATE FUNCTION td_parity(label text, sql_text text)
RETURNS TABLE(case_name text, parity_ok boolean) LANGUAGE plpgsql AS $$
DECLARE s_out text; p_out text;
BEGIN
  BEGIN
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text) INTO s_out;
    s_out := 'OK:' || s_out;
  EXCEPTION WHEN OTHERS THEN s_out := 'ERR:' || SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'off', true);
  BEGIN
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text) INTO p_out;
    p_out := 'OK:' || p_out;
  EXCEPTION WHEN OTHERS THEN p_out := 'ERR:' || SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'on', true);
  case_name := label; parity_ok := (s_out = p_out); RETURN NEXT;
END; $$;

SELECT p.* FROM unnest(ARRAY['f_td2_f2', 'f_td2_f1']) tbl, (VALUES
  ('td_need_split_nonequi_empty', $q$
    SELECT d.key, count(*) FROM %I f JOIN ent_td e ON e.id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE f.id <= 10 AND EXISTS (SELECT 1 FROM ec_td ec WHERE ec.tier > e.tier + 10000)
      AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_td lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
    GROUP BY d.key
  $q$),
  ('td_post_inner_empty_corr', $q$
    SELECT d.key, count(*) FROM %I f JOIN ent_td e ON e.id = f.entity_id JOIN o_td_corr o ON o.id = f.o_id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE e.tier <= 5 AND o.v = 0 AND o.w = 1
      AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_td lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
    GROUP BY d.key
  $q$),
  ('td_post_semi_empty_corr', $q$
    SELECT d.key, count(*) FROM %I f JOIN ent_td e ON e.id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE e.tier <= 5 AND EXISTS (SELECT 1 FROM o_td_corr o WHERE o.id = f.o_id AND o.v = 0 AND o.w = 1)
      AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_td lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
    GROUP BY d.key
  $q$)
) v(name, q), td_parity(tbl || '_' || v.name, format(v.q, tbl)) p;

SELECT p.* FROM unnest(ARRAY['f_td3_f2', 'f_td3_f1']) tbl,
  td_parity(tbl || '_2dim_ppi_indexscan', format($q$
    SELECT o.tag, d.key, count(*) FROM %I f
    JOIN (VALUES (2,'a'),(4,'a'),(6,'a'),(8,'a'),(10,'a'),(12,'a'),(14,'a'),(16,'a'),(18,'a'),(20,'a'),(22,'a'),(24,'a'),(26,'a'),(28,'a'),(30,'a'),(32,'a'),(34,'a'),(36,'a'),(38,'a'),(40,'a')) AS e(id, kind) ON e.id = f.entity_id
    JOIN (VALUES (1,'keep'),(2,'keep'),(3,'keep'),(4,'keep'),(5,'keep')) AS o(id, tag) ON o.id = f.o_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_td lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
    GROUP BY o.tag, d.key
  $q$, tbl)) p;

-- Neon td_order r2: all-NULL-key post-td dim under HashJoin(outer: o) + dim_cache hit and MergeJoin(outer: o)
CREATE TABLE o_td_null_hj (id int);
INSERT INTO o_td_null_hj SELECT 1 + (g % 5000) FROM generate_series(1, 20000) g;
ANALYZE o_td_null_hj;
UPDATE o_td_null_hj SET id = NULL;
CREATE INDEX o_td_null_hj_col ON o_td_null_hj USING sift_col (id);
CREATE TABLE o_td_null_mj (id int, v int NOT NULL);
INSERT INTO o_td_null_mj SELECT 1 + (g % 20), g FROM generate_series(1, 200) g;
CREATE INDEX o_td_null_mj_idx ON o_td_null_mj (id, v);
ANALYZE o_td_null_mj;
UPDATE o_td_null_mj SET id = NULL;
VACUUM o_td_null_mj;
CREATE TABLE f_td_mj_f2 (id int PRIMARY KEY, entity_id int NOT NULL, o_id int NOT NULL, doc jsonb NOT NULL, tags jsonb NOT NULL);
INSERT INTO f_td_mj_f2 SELECT g, 1 + (g % 500), 1 + (g % 2), '{"m1": 5.0}'::jsonb, '["raw_a"]'::jsonb FROM generate_series(1, 5000) g;
INSERT INTO f_td_mj_f2 VALUES (99998, 2, 1, '{"m1": 5.0}'::jsonb, '"not_an_array"'::jsonb);
CREATE INDEX f_td_mj_f2_col ON f_td_mj_f2 USING sift_col (id, entity_id, o_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
CREATE TABLE f_td_mj_f1 (LIKE f_td_mj_f2 INCLUDING CONSTRAINTS);
INSERT INTO f_td_mj_f1 SELECT * FROM f_td_mj_f2;
SET sift.test_create_format1 = on;
CREATE INDEX f_td_mj_f1_col ON f_td_mj_f1 USING sift_col (id, entity_id, o_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
SET sift.test_create_format1 = off;
ANALYZE f_td_mj_f2, f_td_mj_f1;
CREATE FUNCTION td_null_chk(label text, sql_text text, want text, is_f1 boolean)
RETURNS TABLE(case_name text, f2_plan_ok boolean, got text, parity_ok boolean) LANGUAGE plpgsql AS $$
DECLARE plan_txt text := ''; rec record; s_out text; p_out text;
BEGIN
  FOR rec IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP plan_txt := plan_txt || rec."QUERY PLAN" || E'\n'; END LOOP;
  BEGIN EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text) INTO s_out; s_out := 'OK:' || s_out;
  EXCEPTION WHEN OTHERS THEN s_out := 'ERR:' || SQLSTATE; END;
  PERFORM set_config('sift.enable_agg', 'off', true);
  BEGIN EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text)::text, ''[]'') FROM (%s) t', sql_text) INTO p_out; p_out := 'OK:' || p_out;
  EXCEPTION WHEN OTHERS THEN p_out := 'ERR:' || SQLSTATE; END;
  PERFORM set_config('sift.enable_agg', 'on', true);
  case_name := label; f2_plan_ok := is_f1 OR split_part(plan_txt, E'\n', 1) LIKE 'Custom Scan (Sift Aggregate)%';
  got := s_out; parity_ok := (s_out = p_out AND s_out = want); RETURN NEXT;
END; $$;
SELECT p.* FROM unnest(ARRAY['f_td2_f2', 'f_td2_f1']) tbl, unnest(ARRAY['hj_outer_run1', 'hj_outer_run2_dimcache']) nm,
  td_null_chk(tbl || '_' || nm, format($q$
    SELECT d.key, count(*) FROM %I f JOIN ent_td e ON e.id = f.entity_id JOIN o_td_null_hj o ON o.id = f.o_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE e.tier <= 5
      AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_td lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
    GROUP BY d.key $q$, tbl), 'ERR:22023', tbl LIKE '%_f1') p;
SELECT p.* FROM unnest(ARRAY['f_td2_f2', 'f_td2_f1']) tbl,
  td_null_chk(tbl || '_mj_outer_regtable', format($q$
    SELECT o.id, o.v, count(*) FROM %I f JOIN ent_td e ON e.id = f.entity_id JOIN o_td_null_mj o ON o.id = f.o_id + 0
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE e.tier <= 150
      AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_td lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
    GROUP BY o.id, o.v ORDER BY o.id, o.v $q$, tbl), 'OK:[]', tbl LIKE '%_f1') p;
SELECT p.* FROM unnest(ARRAY['f_td_mj_f2', 'f_td_mj_f1']) tbl,
  td_null_chk(tbl || '_mj_outer_values', format($q$
    SELECT o.id, o.v, count(*) FROM %I f JOIN ent_td e ON e.id = f.entity_id
    JOIN (VALUES (NULL::int,1),(NULL::int,2),(NULL::int,3),(NULL::int,4),(NULL::int,5),(NULL::int,6),(NULL::int,7),(NULL::int,8),(NULL::int,9),(NULL::int,10)) AS o(id, v) ON o.id = f.o_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE e.tier <= 250
      AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_td lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
    GROUP BY o.id, o.v ORDER BY o.id, o.v $q$, tbl), 'OK:[]', tbl LIKE '%_f1') p;

DROP SCHEMA t8b2_dg_comp CASCADE;
RESET search_path;
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET jit;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN EXECUTE 'RESET sift.test_create_format1'; END IF; END $$;
