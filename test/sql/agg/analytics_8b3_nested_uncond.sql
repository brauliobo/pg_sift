-- Track 8B-3 follow-up:
-- 1) Nested WITH shared CTE reading an outer-WITH inlined dep carrying a hoistable top-N ANY_SUBLINK
-- 2) Materialized downstream CTE (cterefcount >= 2) read unconditionally
-- 3) 2-reader c_base with hoistable WHERE ANY_SUBLINK + downstream division + error-parity guards
-- 4) User CTE named sift_hoisted_1 alongside a hoistable ANY_SUBLINK (no name collision)
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;
SET sift.test_create_format1 = off;

BEGIN;

CREATE TEMP TABLE entity_clusters (cluster_id int NOT NULL, entity_id int NOT NULL);
CREATE TEMP TABLE label_maps (src text NOT NULL, dst text NOT NULL);
CREATE TEMP TABLE facts (
  id bigserial PRIMARY KEY,
  entity_id int NOT NULL,
  ts date NOT NULL,
  doc jsonb NOT NULL,
  items jsonb NOT NULL
);

INSERT INTO entity_clusters SELECT 1, g FROM generate_series(1, 200) g;
INSERT INTO entity_clusters VALUES (4, 499);
INSERT INTO label_maps VALUES ('alpha', 'cat_a'), ('beta', 'cat_b'), ('gamma', 'cat_c');

INSERT INTO facts (entity_id, ts, doc, items)
SELECT
  CASE WHEN g <= 3000 THEN ((g - 1) % 15) + 1 ELSE ((g * 37) % 490) + 1 END,
  CASE WHEN g <= 3000 THEN DATE '2025-01-01' + ((g * 7) % 360) ELSE DATE '2024-01-01' + ((g * 13) % 360) END,
  jsonb_build_object('overall', ((g % 5) + 1)::text),
  jsonb_build_object(
    'entries',
    jsonb_build_array(
      jsonb_build_object(
        'cat', CASE g % 3 WHEN 0 THEN 'alpha' WHEN 1 THEN 'beta' ELSE 'gamma' END,
        'sub', CASE g % 2 WHEN 0 THEN 'sub_1' ELSE 'sub_2' END,
        'score', (g % 5) + 1
      )
    )
  )
FROM generate_series(1, 10000) g;

INSERT INTO facts (entity_id, ts, doc, items)
VALUES (499, DATE '2025-06-15', '{"overall":"bad_float"}'::jsonb, '{"entries":[{"cat":"alpha","sub":"sub_1","score":1}]}'::jsonb);

CREATE INDEX facts_sift_idx ON facts USING sift_col (id, entity_id, ts, doc, items);
CREATE INDEX ec_cluster_entity_idx ON entity_clusters (cluster_id, entity_id);
ANALYZE entity_clusters, label_maps, facts;

CREATE FUNCTION pg_temp.plan_probe(label text, sql_text text, force_agg bool DEFAULT false)
RETURNS TABLE(
  case_name text,
  sift_agg int,
  sift_two int,
  pg_fact_scan int,
  base_cte_scan int,
  hoisted_ctes int,
  parity_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
  plan_txt text := '';
  ln text;
  sift_res text;
  pg_res text;
BEGIN
  IF force_agg THEN
    SET LOCAL sift.agg_force = on;
  END IF;
  FOR ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP
    plan_txt := plan_txt || ln || E'\n';
  END LOOP;

  SELECT
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'Sift (Join Key )?Aggregate', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'Sift Two-Level Aggregate', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, '(Seq Scan|Bitmap Heap Scan|Index Scan|Index Only Scan)[^\n]* on facts', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE Scan on (f_base|c_base|c_inner)', 'g')),
    (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE sift_hoisted_', 'g'))
  INTO sift_agg, sift_two, pg_fact_scan, base_cte_scan, hoisted_ctes;

  EXECUTE format('SELECT coalesce(jsonb_agg(t)::text, ''[]'') FROM (SELECT * FROM (%s) q ORDER BY 1, 2) t', sql_text)
    INTO sift_res;
  SET LOCAL sift.enable_agg = off;
  EXECUTE format('SELECT coalesce(jsonb_agg(t)::text, ''[]'') FROM (SELECT * FROM (%s) q ORDER BY 1, 2) t', sql_text)
    INTO pg_res;
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.agg_force = off;

  case_name := label;
  parity_ok := (sift_res = pg_res);
  RETURN NEXT;
END;
$$;

CREATE FUNCTION pg_temp.err_probe(label text, sql_text text, force_agg bool DEFAULT false)
RETURNS TABLE(
  case_name text,
  base_cte_scan int,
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
  base_cte_scan := (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE Scan on (f_base|c_base|c_inner)', 'g'));
  hoisted_ctes := (SELECT count(*)::int FROM regexp_matches(plan_txt, 'CTE sift_hoisted_', 'g'));

  BEGIN
    EXECUTE format('SELECT count(q::text) FROM (%s) q', sql_text);
    s_out := 'OK';
  EXCEPTION WHEN OTHERS THEN
    s_out := 'ERR:' || SQLSTATE;
  END;

  SET LOCAL sift.enable_agg = off;
  BEGIN
    EXECUTE format('SELECT count(q::text) FROM (%s) q', sql_text);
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

-- 1. Nested WITH shared CTE (c_inner) reading outer-WITH inlined dep (f_base) with hoistable top-N ANY_SUBLINK
SELECT case_name,
       (sift_agg + sift_two >= 2) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       base_cte_scan = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS one_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'G1_nested_with_outer_dep',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  f_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  )
  SELECT period_id, cat, fact_cnt FROM (
    WITH c_inner AS (
      SELECT b.period_id, b.id, coalesce(lm.dst, e.cat) AS cat, e.sub
      FROM f_base b
      CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, sub text)
      LEFT JOIN label_maps lm ON lm.src = e.cat
    )
    SELECT period_id, cat, count(*) AS fact_cnt
    FROM (SELECT period_id, id, cat FROM c_inner GROUP BY period_id, id, cat) a1
    GROUP BY period_id, cat
    UNION ALL
    SELECT period_id, sub, count(*) AS fact_cnt
    FROM (SELECT period_id, id, sub FROM c_inner GROUP BY period_id, id, sub) a2
    GROUP BY period_id, sub
  ) q
  $$
);

-- 1b. Multiple nested WITH shared CTEs sharing outer NOT MATERIALIZED dep: hoisted once (no duplicates)
SELECT case_name,
       (sift_agg + sift_two >= 2) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       base_cte_scan = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS single_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'G1b_multi_nested_no_dup_hoist',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
  ),
  f_base AS NOT MATERIALIZED (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  )
  SELECT period_id, cat, fact_cnt FROM (
    WITH c_inner AS (
      SELECT b.period_id, b.id, e.cat
      FROM f_base b
      CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text)
    )
    SELECT period_id, cat, count(*) AS fact_cnt FROM c_inner GROUP BY period_id, cat
    UNION ALL
    SELECT period_id, '__all__', count(*) FROM c_inner GROUP BY period_id
  ) q1
  UNION ALL
  SELECT period_id, sub, fact_cnt FROM (
    WITH c_inner AS (
      SELECT b.period_id, b.id, e.sub
      FROM f_base b
      CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(sub text)
    )
    SELECT period_id, sub, count(*) AS fact_cnt FROM c_inner GROUP BY period_id, sub
    UNION ALL
    SELECT period_id, '__all2__', count(*) FROM c_inner GROUP BY period_id
  ) q2
  $$
);

-- 2. Materialized downstream CTE (c_out, cterefcount = 2) read unconditionally by outer query
SELECT case_name,
       (sift_agg + sift_two >= 2) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       base_cte_scan = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS one_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'G2_mat_downstream_uncond',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  c_base AS (
    SELECT f.id, p.period_id, f.entity_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  c_out AS (
    SELECT b.period_id, e.cat, count(*) AS cnt
    FROM c_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text)
    GROUP BY b.period_id, e.cat
    UNION ALL
    SELECT b.period_id, '__all__', count(*)
    FROM c_base b
    GROUP BY b.period_id
  ),
  c_sib AS (
    SELECT period_id, sum(cnt) AS tot
    FROM c_out
    GROUP BY period_id
  )
  SELECT o.period_id, o.cat, o.cnt, s.tot
  FROM c_out o
  LEFT JOIN c_sib s ON s.period_id = o.period_id
  $$
);

-- 3. 2-reader c_base with hoistable WHERE ANY_SUBLINK + downstream division (clean + error parity)
SELECT case_name,
       sift_agg >= 1 AS inner_sift,
       base_cte_scan = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS one_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'G3_clean_hoist_downstream_div',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  c_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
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
        ) _ranked WHERE _ranked._rn <= 5
      )
  ),
  c_out AS (
    SELECT b.period_id, e.cat, sum(e.score) AS sum_s, count(*) AS cnt
    FROM c_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text, score int)
    GROUP BY b.period_id, e.cat
    UNION ALL
    SELECT b.period_id, '__all__', sum(b.id), count(*)
    FROM c_base b
    GROUP BY b.period_id
  ),
  c_sib AS (
    SELECT period_id, round((100.0 * sum(sum_s) / nullif(sum(cnt), 0))::numeric, 4) AS pct
    FROM c_out
    GROUP BY period_id
  )
  SELECT o.period_id, o.cat, round((100.0 * o.sum_s / nullif(o.cnt, 0))::numeric, 4) AS avg_pct, s.pct
  FROM c_out o
  LEFT JOIN c_sib s ON s.period_id = o.period_id
  $$,
  true
);

SELECT case_name,
       (sift_agg + sift_two >= 2) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       base_cte_scan = 0 AS no_cte_scan,
       hoisted_ctes = 1 AS one_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'G3f_quiet_sublink_full_sift_div',
  $$
  WITH periods (period_id, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
  ),
  c_base AS (
    SELECT f.id, p.period_id, f.items
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  c_out AS (
    SELECT b.period_id, e.cat, count(*) AS cnt
    FROM c_base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text)
    GROUP BY b.period_id, e.cat
    UNION ALL
    SELECT b.period_id, '__all__', count(*)
    FROM c_base b
    GROUP BY b.period_id
  ),
  c_sib AS (
    SELECT period_id, round((100.0 * sum(cnt) / nullif(count(*), 0))::numeric, 4) AS pct
    FROM c_out
    GROUP BY period_id
  )
  SELECT o.period_id, o.cat, round((100.0 * o.cnt / nullif(s.pct, 0))::numeric, 4) AS avg_pct, s.pct
  FROM c_out o
  LEFT JOIN c_sib s ON s.period_id = o.period_id
  $$
);

-- 3a. Error parity: raising ANY_SUBLINK (22P02) + raising downstream division (22012) -> both raise 22P02
SELECT case_name, base_cte_scan = 0 AS no_cte_scan, hoisted_ctes = 1 AS one_hoist, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'G3a_raising_sublink_vs_div',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  c_base AS (
    SELECT f.id, p.period_id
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
  c_out AS (
    SELECT b.period_id, count(*) AS cnt FROM c_base b GROUP BY b.period_id
    UNION ALL
    SELECT b.period_id, sum(b.id) FROM c_base b GROUP BY b.period_id
  ),
  c_sib AS (
    SELECT period_id, 100 / (sum(cnt) - sum(cnt)) AS bad_div FROM c_out GROUP BY period_id
  )
  SELECT o.period_id, 100 / (o.cnt - o.cnt) AS r1, s.bad_div
  FROM c_out o LEFT JOIN c_sib s ON s.period_id = o.period_id
  $$,
  true
);

-- 3b. Error parity: clean ANY_SUBLINK + raising downstream division (22012) -> both raise 22012
SELECT case_name, base_cte_scan = 0 AS no_cte_scan, hoisted_ctes = 1 AS one_hoist, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'G3b_clean_sublink_raising_div',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  c_base AS (
    SELECT f.id, p.period_id
    FROM facts f
    JOIN periods p ON f.ts <@ p.rng
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  c_out AS (
    SELECT b.period_id, count(*) AS cnt FROM c_base b GROUP BY b.period_id
    UNION ALL
    SELECT b.period_id, sum(b.id) FROM c_base b GROUP BY b.period_id
  ),
  c_sib AS (
    SELECT period_id, 100 / (sum(cnt) - sum(cnt)) AS bad_div FROM c_out GROUP BY period_id
  )
  SELECT o.period_id, 100 / (o.cnt - o.cnt) AS r1, s.bad_div
  FROM c_out o LEFT JOIN c_sib s ON s.period_id = o.period_id
  $$,
  true
);

-- 3c. Negative guard: LIMIT 0 outer guard keeps c_base materialized and matches PG OK
SELECT case_name, base_cte_scan > 0 AS kept_materialized, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'G3c_limit0_outer_guard',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  c_base AS (
    SELECT f.id, p.period_id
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
  c_out AS (
    SELECT b.period_id, count(*) AS cnt FROM c_base b GROUP BY b.period_id
    UNION ALL
    SELECT b.period_id, sum(b.id) FROM c_base b GROUP BY b.period_id
  ),
  c_sib AS (
    SELECT period_id, 100 / (sum(cnt) - sum(cnt)) AS bad_div FROM c_out GROUP BY period_id
  )
  SELECT o.period_id, 100 / (o.cnt - o.cnt) AS r1, s.bad_div
  FROM c_out o LEFT JOIN c_sib s ON s.period_id = o.period_id
  LIMIT 0
  $$,
  true
);

-- 3d. Negative guard: materialized c_out ONLY read on LEFT JOIN nullable side keeps c_base materialized
SELECT case_name, base_cte_scan > 0 AS kept_materialized, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'G3d_mat_under_left_join_guard',
  $$
  WITH periods (period_id, rng) AS (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))),
  c_base AS (
    SELECT f.id, p.period_id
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
  c_out AS (
    SELECT b.period_id, count(*) AS cnt FROM c_base b GROUP BY b.period_id
    UNION ALL
    SELECT b.period_id, sum(b.id) FROM c_base b GROUP BY b.period_id
  )
  SELECT p.period_id, o1.cnt AS c1, o2.cnt AS c2
  FROM periods p
  LEFT JOIN c_out o1 ON o1.period_id = p.period_id AND p.period_id = 'none'
  LEFT JOIN c_out o2 ON o2.period_id = p.period_id AND p.period_id = 'none'
  $$,
  true
);

-- 3e. Negative guard: conditional filtered reader with raising div before unconditional reader stays refused
SELECT case_name, base_cte_scan > 0 AS kept_materialized, sift_out, pg_out, match_ok
FROM pg_temp.err_probe(
  'G3e_cond_div_reader_guard',
  $$
  WITH c_base AS (
    SELECT f.id, f.entity_id
    FROM facts f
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
      ) _ranked WHERE _ranked._rn <= 5
    )
  )
  SELECT 100 / (count(*) - count(*)) AS v FROM c_base WHERE id < 0
  UNION ALL
  SELECT count(*) FROM c_base
  $$,
  true
);

-- 4. User CTE named sift_hoisted_1 alongside hoistable ANY_SUBLINK (referenced + unreferenced): no collision
SELECT case_name,
       (sift_agg + sift_two >= 2) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       base_cte_scan = 0 AS no_cte_scan,
       hoisted_ctes >= 1 AS has_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'G4_user_sift_hoisted_1_ref',
  $$
  WITH sift_hoisted_1 AS MATERIALIZED (
    SELECT 42 AS tag
  ),
  c_base AS (
    SELECT f.id, f.entity_id, f.items
    FROM facts f
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  )
  SELECT (SELECT tag FROM sift_hoisted_1) AS tag, e.cat, count(*) AS cnt
  FROM c_base b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text)
  GROUP BY e.cat
  UNION ALL
  SELECT (SELECT tag FROM sift_hoisted_1) AS tag, '__all__', count(*)
  FROM c_base b
  $$
);

SELECT case_name,
       (sift_agg + sift_two >= 2) AS sift_ok,
       pg_fact_scan = 0 AS no_pg_fact,
       base_cte_scan = 0 AS no_cte_scan,
       hoisted_ctes >= 1 AS has_hoist,
       parity_ok
FROM pg_temp.plan_probe(
  'G4b_user_sift_hoisted_1_unref',
  $$
  WITH sift_hoisted_1 AS (
    SELECT 99 AS tag
  ),
  c_base AS (
    SELECT f.id, f.entity_id, f.items
    FROM facts f
    WHERE f.entity_id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.cluster_id = 1)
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
  )
  SELECT e.cat, count(*) AS cnt
  FROM c_base b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items -> 'entries') AS e(cat text)
  GROUP BY e.cat
  UNION ALL
  SELECT '__all__', count(*)
  FROM c_base b
  $$
);

ROLLBACK;
RESET sift.test_create_format1;
RESET sift.agg_force;
RESET jit;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
