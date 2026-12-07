-- Track 8B / Worker 3: hoist nested window+agg top-N ANY_SUBLINKs into a single
-- MATERIALIZED CTE and inline shared CTE chains (f_base -> mapped_rows) under UNION ALL.
-- F2-first, <1s wall time, 100% anonymized and domain-neutral.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;
SET sift.test_create_format1 = off;

BEGIN;

CREATE TEMP TABLE entities (id int PRIMARY KEY, tier int NOT NULL);
CREATE TEMP TABLE entity_clusters (cluster_id int NOT NULL, entity_id int NOT NULL);
CREATE TEMP TABLE label_maps (src text NOT NULL, dst text NOT NULL);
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
-- Cluster 3: empty outer cluster; Cluster 4: entity 499 with non-numeric overall
INSERT INTO entity_clusters VALUES (4, 499);
INSERT INTO label_maps VALUES ('alpha', 'cat_a'), ('beta', 'cat_b'), ('gamma', 'cat_c');

INSERT INTO facts (entity_id, ts, doc, items)
SELECT
  CASE WHEN g <= 6000 THEN ((g - 1) % 15) + 1 ELSE ((g * 37) % 490) + 1 END,
  CASE WHEN g <= 6000 THEN DATE '2025-01-01' + ((g * 7) % 360) ELSE DATE '2024-01-01' + ((g * 13) % 360) END,
  jsonb_build_object(
    'overall',     ((g % 5) + 1)::text,
    'overall_sub', (((g + 1) % 5) + 1)::text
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
ANALYZE entities, entity_clusters, label_maps, facts;

CREATE FUNCTION pg_temp.plan_probe(label text, sql_text text)
RETURNS TABLE(
  case_name text,
  sift_agg int,
  sift_two int,
  pg_fact_scan int,
  cte_scan_cnt int,
  hoisted_ctes int,
  parity_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
  plan_txt text := '';
  ln text;
  sift_res text;
  pg_res text;
BEGIN
  FOR ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP
    plan_txt := plan_txt || ln || E'\n';
  END LOOP;

  SELECT
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'Sift (Join Key )?Aggregate', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'Sift Two-Level Aggregate', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, '(Seq Scan|Bitmap Heap Scan|Index Scan|Index Only Scan)[^\n]* on facts', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE Scan on (f_base|mapped_rows)', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE sift_hoisted_', 'g'))
  INTO sift_agg, sift_two, pg_fact_scan, cte_scan_cnt, hoisted_ctes;

  EXECUTE format('SELECT coalesce(jsonb_agg(t)::text, ''[]'') FROM (SELECT * FROM (%s) q ORDER BY 1, 2) t', sql_text)
    INTO sift_res;
  SET LOCAL sift.enable_agg = off;
  EXECUTE format('SELECT coalesce(jsonb_agg(t)::text, ''[]'') FROM (SELECT * FROM (%s) q ORDER BY 1, 2) t', sql_text)
    INTO pg_res;
  SET LOCAL sift.enable_agg = on;

  case_name := label;
  parity_ok := (sift_res = pg_res);
  RETURN NEXT;
END;
$$;

CREATE FUNCTION pg_temp.err_probe(label text, sql_text text, force_agg bool DEFAULT false)
RETURNS TABLE(
  case_name text,
  cte_scan_cnt int,
  hoisted_ctes int,
  sift_out text,
  pg_out text,
  match_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
  plan_txt text := '';
  ln text;
  s_out text;
  p_out text;
BEGIN
  IF force_agg THEN
    SET LOCAL sift.agg_force = on;
  END IF;
  FOR ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP
    plan_txt := plan_txt || ln || E'\n';
  END LOOP;
  cte_scan_cnt := (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE Scan on (f_base|mapped_rows)', 'g'));
  hoisted_ctes := (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE sift_hoisted_', 'g'));

  BEGIN
    EXECUTE format('SELECT count(*) FROM (%s) q', sql_text);
    s_out := 'OK';
  EXCEPTION WHEN OTHERS THEN
    s_out := 'ERR:' || SQLSTATE;
  END;

  SET LOCAL sift.enable_agg = off;
  BEGIN
    EXECUTE format('SELECT count(*) FROM (%s) q', sql_text);
    p_out := 'OK';
  EXCEPTION WHEN OTHERS THEN
    p_out := 'ERR:' || SQLSTATE;
  END;
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.agg_force = off;

  case_name := label;
  sift_out := s_out;
  pg_out := p_out;
  match_ok := (s_out = p_out);
  RETURN NEXT;
END;
$$;

-- 1. Quiet nested top-N ANY_SUBLINK + stacked f_base (refcount=1) -> mapped_rows (refcount=3): full Sift plan
SELECT case_name,
       (sift_agg + sift_two >= 3) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       cte_scan_cnt = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS one_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'S4_quiet_topn_3arm',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
      AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
      AND f.entity_id IN (
        SELECT _ranked.entity_id FROM (
          SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
          FROM (
            SELECT f2.entity_id, count(f2.id) AS cnt
            FROM facts f2
            WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
              AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
            GROUP BY f2.entity_id
          ) cur
        ) _ranked WHERE _ranked._rn <= 5
      )
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub, e.score
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text, score int)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  UNION ALL
  SELECT period_id, '__all__', count(*) AS fact_cnt
  FROM (SELECT period_id, id FROM mapped_rows GROUP BY period_id, id) a3
  GROUP BY period_id
  $$
);

-- 2. Section 0 S4_recordset_3arm_shared_cte (live float8 cast in _ranked): hoisted + both CTEs inlined + exact parity
SELECT case_name,
       sift_agg >= 1 AS inner_sift,
       cte_scan_cnt = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS one_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'S4_recordset_3arm_shared_cte',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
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
        ) _ranked WHERE _ranked._rn <= 5
      )
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub, e.score
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text, score int)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  UNION ALL
  SELECT period_id, '__all__', count(*) AS fact_cnt
  FROM (SELECT period_id, id FROM mapped_rows GROUP BY period_id, id) a3
  GROUP BY period_id
  $$
);

-- 3. Shared f_base (refcount=2: mapped_rows + Arm 3) -> mapped_rows (refcount=2): full Sift plan
SELECT case_name,
       (sift_agg + sift_two >= 3) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       cte_scan_cnt = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS one_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'S4_shared_fbase_and_mapped',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE ((f.ts >= '2025-01-01' AND f.ts <= '2025-12-31') OR (f.ts >= '2024-01-01' AND f.ts <= '2024-12-31'))
      AND f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
      AND f.entity_id IN (
        SELECT _ranked.entity_id FROM (
          SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
          FROM (
            SELECT f2.entity_id, count(f2.id) AS cnt
            FROM facts f2
            WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
              AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
            GROUP BY f2.entity_id
          ) cur
        ) _ranked WHERE _ranked._rn <= 5
      )
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub, e.score
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text, score int)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  UNION ALL
  SELECT b.period_id, '__all__', count(*) AS fact_cnt
  FROM (
    SELECT b.period_id, b.id
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text, score int)
    GROUP BY b.period_id, b.id
  ) b
  GROUP BY b.period_id
  $$
);

-- 4. Error parity on S4 with live bad cast (non-empty vs empty outer cluster + LIMIT 0 conditional guard)
SELECT case_name, cte_scan_cnt = 0 AS no_cte_scan, hoisted_ctes = 1 AS one_hoist, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'S4_err_nonempty_live_bad_cast',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  $$,
  true
);

SELECT case_name, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'S4_err_empty_cluster_live_bad_cast',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 3)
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
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  $$
);

-- 5. Negative guards: LIMIT 0 conditional outer, volatile ANY_SUBLINK, correlated ANY_SUBLINK, raising testexpr
SELECT case_name, cte_scan_cnt > 0 AS kept_materialized, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'G1_limit0_outer_guard',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  LIMIT 0
  $$,
  true
);

SELECT case_name, hoisted_ctes = 0 AS not_hoisted, cte_scan_cnt > 0 AS kept_materialized, parity_ok
FROM pg_temp.plan_probe(
  'G2_volatile_sublink_guard',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, count(f2.id) AS cnt
          FROM facts f2
          WHERE f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31' AND random() >= 0.0
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5
    )
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  $$
);

SELECT case_name, hoisted_ctes = 0 AS not_hoisted, cte_scan_cnt > 0 AS kept_materialized, parity_ok
FROM pg_temp.plan_probe(
  'G3_correlated_sublink_guard',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, count(f2.id) AS cnt
          FROM facts f2
          WHERE f2.ts <= f.ts AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5
    )
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  $$
);

SELECT case_name, cte_scan_cnt > 0 AS kept_materialized, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'G4_raising_testexpr_guard',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE (1 / (f.entity_id - f.entity_id)) IN (
      SELECT _ranked.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
        FROM (
          SELECT f2.entity_id, count(f2.id) AS cnt
          FROM facts f2
          WHERE f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
          GROUP BY f2.entity_id
        ) cur
      ) _ranked WHERE _ranked._rn <= 5
    )
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  LIMIT 0
  $$,
  true
);

-- 6. Format 1 correctness / no-crash parity check
SET LOCAL sift.test_create_format1 = on;
CREATE TEMP TABLE facts_f1 (LIKE facts);
INSERT INTO facts_f1 SELECT * FROM facts WHERE id <= 1000;
CREATE INDEX facts_f1_sift_idx ON facts_f1 USING sift_col (id, entity_id, ts, doc, items);
ANALYZE facts_f1;

SELECT case_name, parity_ok
FROM pg_temp.plan_probe(
  'F1_s4_parity',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts_f1 f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
      AND f.entity_id IN (
        SELECT _ranked.entity_id FROM (
          SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id ASC) AS _rn
          FROM (
            SELECT f2.entity_id, count(f2.id) AS cnt
            FROM facts_f1 f2
            WHERE f2.entity_id IN (SELECT ec2.entity_id FROM entity_clusters ec2 WHERE ec2.cluster_id = 1)
              AND f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
            GROUP BY f2.entity_id
          ) cur
        ) _ranked WHERE _ranked._rn <= 5
      )
  ),
  mapped_rows AS (
    SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
    LEFT JOIN label_maps lm ON lm.src = e.cat
  )
  SELECT period_id, cat, count(*) AS fact_cnt
  FROM (SELECT period_id, id, cat FROM mapped_rows GROUP BY period_id, id, cat) a1
  GROUP BY period_id, cat
  UNION ALL
  SELECT period_id, sub, count(*) AS fact_cnt
  FROM (SELECT period_id, id, sub FROM mapped_rows GROUP BY period_id, id, sub) a2
  GROUP BY period_id, sub
  $$
);

-- Sibling hoists use the format selected by the regression cluster.
RESET sift.test_create_format1;
CREATE TEMP TABLE sibling_facts (LIKE facts);
INSERT INTO sibling_facts SELECT * FROM facts;
CREATE INDEX sibling_facts_sift_idx ON sibling_facts USING sift_col (id, entity_id, ts, doc, items);
ANALYZE sibling_facts;

-- WITH RECURSIVE sorts a forward dependency before its reader during parse analysis.
\pset format unaligned
WITH cases (label, entities_sql, outer_ids, second_reader, forward_ref, body_with, want_hoist) AS (
  VALUES
    ('single_inline', 'NOT MATERIALIZED (SELECT id FROM entities WHERE tier = 1)', false, false, false, false, true),
    ('single_materialized', 'MATERIALIZED (SELECT id FROM entities WHERE tier = 1)', false, false, false, false, true),
    ('shared_inline', 'NOT MATERIALIZED (SELECT id FROM entities WHERE tier = 1)', false, true, false, false, true),
    ('shared_materialized', 'MATERIALIZED (SELECT id FROM entities WHERE tier = 1)', false, true, false, false, true),
    ('outer_scope', 'NOT MATERIALIZED (SELECT id FROM entities WHERE tier = 1)', true, true, false, false, true),
    ('forward_reference', '(SELECT id FROM entities WHERE tier = 1)', false, true, true, false, true),
    ('body_scope', '(SELECT id FROM entities WHERE tier = 1)', false, true, false, true, false),
    ('recursive_sibling', '(SELECT 3 UNION ALL SELECT id + 3 FROM selected_entities WHERE id < 30)', false, true, false, false, false),
    ('volatile_sibling', 'NOT MATERIALIZED (SELECT id FROM entities WHERE tier = 1 AND random() >= 0)', false, true, false, false, false)
)
SELECT case_name,
       NOT want_hoist OR (sift_agg + sift_two >= 2 + second_reader::int AND cte_scan_cnt = 0) AS sift_ok,
       hoisted_ctes = want_hoist::int AS hoist_ok,
       parity_ok
FROM cases
CROSS JOIN LATERAL pg_temp.plan_probe(label, format($query$
  %s
  %s %s
  f_base AS (
    %s
    SELECT f.id, f.entity_id, f.items
    FROM sibling_facts f
    WHERE f.ts >= DATE '2025-01-01' AND f.ts <= DATE '2025-12-31'
      AND f.entity_id IN (
        SELECT ranked.entity_id FROM (
          SELECT f2.entity_id, row_number() OVER (ORDER BY count(*) DESC, f2.entity_id) AS rn
          FROM sibling_facts f2
          WHERE f2.ts >= DATE '2025-01-01' AND f2.ts <= DATE '2025-12-31'
            AND f2.entity_id IN (SELECT id FROM selected_entities %s)
          GROUP BY f2.entity_id
        ) ranked WHERE ranked.rn <= 5
      )
  ),
  %s
  mapped_rows AS (
    SELECT b.entity_id, b.id, e.cat, e.sub
    FROM f_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
  )
  SELECT entity_id, cat, count(*) FROM (SELECT entity_id, id, cat FROM mapped_rows GROUP BY 1, 2, 3) a
  GROUP BY 1, 2
  UNION ALL
  SELECT entity_id, sub, count(*) FROM (SELECT entity_id, id, sub FROM mapped_rows GROUP BY 1, 2, 3) b
  GROUP BY 1, 2
  %s
  %s
  $query$,
  CASE WHEN outer_ids THEN 'WITH outer_ids AS MATERIALIZED (SELECT id FROM entities WHERE id <= 30) SELECT * FROM (' END,
  CASE WHEN forward_ref OR label = 'recursive_sibling' THEN 'WITH RECURSIVE' ELSE 'WITH' END,
  CASE WHEN NOT forward_ref THEN format('selected_entities(id) AS %s,', entities_sql) END,
  CASE WHEN body_with THEN 'WITH selected_entities AS (SELECT id FROM entities WHERE id <= 3)' END,
  CASE WHEN outer_ids THEN 'WHERE id IN (SELECT id FROM outer_ids)' END,
  CASE WHEN forward_ref THEN format('selected_entities(id) AS %s,', entities_sql) END,
  CASE WHEN second_reader THEN 'UNION ALL SELECT entity_id, ''__all__'', count(*) FROM f_base GROUP BY 1' END,
  CASE WHEN outer_ids THEN ') q' END
))
ORDER BY case_name;
\pset format aligned

ROLLBACK;
RESET sift.test_create_format1;
RESET sift.agg_force;
RESET jit;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
