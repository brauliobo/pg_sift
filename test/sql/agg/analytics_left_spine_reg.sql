-- Regression suite for two-level UNION ALL + LEFT JOIN / materialized-barrier CTE inlining
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;

CREATE TABLE left_spine_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  items jsonb NOT NULL,
  denom int NOT NULL DEFAULT 1
) WITH (autovacuum_enabled = false);

INSERT INTO left_spine_facts
SELECT i,
       (i % 8) + 1,
       DATE '2023-01-01' + ((i * 7) % 730),
       jsonb_build_array(
         jsonb_build_object('cat', 'c' || (i % 3), 'sub', 's' || (i % 2), 'score', (i % 10) + 1)
       ),
       1
FROM generate_series(1, 2000) i;

CREATE INDEX left_spine_facts_col ON left_spine_facts USING sift_col (id, entity_id, event_date, items, denom);
VACUUM (FREEZE, ANALYZE) left_spine_facts;
SET seq_page_cost = 1000;

-- Warmup ensures sift planner_hook is loaded on fresh sessions without shared_preload_libraries
SELECT 1 FROM left_spine_facts WHERE false;

CREATE FUNCTION pg_temp.plan_probe(q text)
RETURNS TABLE(sifts int, heaps int, cte_base int) LANGUAGE plpgsql AS $$
DECLARE
  line text;
  s int := 0;
  h int := 0;
  c int := 0;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF line ~ 'Custom Scan \(Sift' THEN s := s + 1; END IF;
    IF line ~ '(Seq Scan|Index( Only)? Scan|Bitmap Heap Scan).* on left_spine_facts\y' THEN h := h + 1; END IF;
    IF line ~ 'CTE (base_rows|mapped_rows)\y' THEN c := c + 1; END IF;
  END LOOP;
  RETURN QUERY SELECT s, h, c;
END;
$$;

CREATE FUNCTION pg_temp.outcome(q text, sift_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  res text;
BEGIN
  PERFORM set_config('sift.enable_agg', CASE WHEN sift_on THEN 'on' ELSE 'off' END, true);
  EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), ''<empty>'') FROM (%s) t', q) INTO res;
  RETURN 'ok:' || md5(res);
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END;
$$;

CREATE TABLE reg_cases (label text PRIMARY KEY, kind text NOT NULL, q text NOT NULL);
INSERT INTO reg_cases VALUES
-- C1: 2-period VALUES spine + unwrapped 3-arm grouped UNION ALL
('C1_ctrl_unwrapped_2p', 'CTRL_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval),
                        ('prev', daterange('2023-01-01', '2023-12-31', '[]'), '1 year'::interval)) p(period, rng, iv)
),
all_dates AS (
  SELECT period::text AS period, d::date AS d
  FROM (VALUES ('cur', DATE '2024-01-01'), ('cur', DATE '2024-07-01'),
               ('prev', DATE '2024-01-01'), ('prev', DATE '2024-07-01')) v(period, d)
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, p.period AS b_period,
         (CASE WHEN f.event_date < DATE '2024-07-01' THEN DATE '2024-01-01' ELSE DATE '2024-07-01' END) AS b_date
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.b_period, b.b_date, it.cat, it.sub, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
grouped_union AS (
  (SELECT b_period, b_date, cat, sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3,4
   UNION ALL
   SELECT b_period, b_date, cat, NULL::text AS sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3)
  UNION ALL
  SELECT b.b_period, b.b_date, NULL::text AS cat, NULL::text AS sub, sum(it.score)::bigint AS sc
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
  GROUP BY 1,2
)
SELECT coalesce(u.cat, 'all') AS cat, ad.period, ad.d, sum(u.sc)::bigint AS val
FROM all_dates ad LEFT JOIN grouped_union u ON ad.period = u.b_period AND ad.d = u.b_date
GROUP BY 1,2,3
$q$),

-- C2: 1-period tautological spine + unwrapped 3-arm grouped UNION ALL
('C2_ctrl_unwrapped_1p', 'CTRL_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval)) p(period, rng, iv)
),
all_dates AS (
  SELECT period, NULL::date AS d FROM periods
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, p.period AS b_period, NULL::date AS b_date
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.b_period, b.b_date, it.cat, it.sub, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
grouped_union AS (
  (SELECT b_period, b_date, cat, sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3,4
   UNION ALL
   SELECT b_period, b_date, cat, NULL::text AS sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3)
  UNION ALL
  SELECT b.b_period, b.b_date, NULL::text AS cat, NULL::text AS sub, sum(it.score)::bigint AS sc
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
  GROUP BY 1,2
)
SELECT coalesce(u.cat, 'all') AS cat, ad.period, sum(u.sc)::bigint AS val
FROM all_dates ad LEFT JOIN grouped_union u ON ad.period = u.b_period
GROUP BY 1,2
$q$),

-- C3: Materialized barrier with IS NOT NULL
('C3_ctrl_mat_barrier_is_not_null', 'CTRL_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval)) p(period, rng, iv)
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, CASE WHEN f.entity_id <= 4 THEN 'base' ELSE 'peer' END AS grp_tag
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.grp_tag, it.cat, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
mat_summary AS MATERIALIZED (
  SELECT coalesce(cat, 'all') AS cat, grp_tag, entity_id, sum(sc)::bigint AS n
  FROM (
    SELECT entity_id, grp_tag, cat, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3
    UNION ALL
    SELECT NULL::int AS entity_id, grp_tag, cat, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 2,3
  ) u
  GROUP BY 1,2,3
),
peer_agg AS MATERIALIZED (
  SELECT cat, sum(n)::bigint AS peer_n FROM mat_summary WHERE grp_tag = 'peer' GROUP BY 1
)
SELECT m.cat, m.n, p.peer_n
FROM mat_summary m LEFT JOIN peer_agg p ON p.cat = m.cat
WHERE m.grp_tag = 'base' AND m.entity_id IS NOT NULL
$q$),

-- T1a (Gap 1): 2-level SELECT * FROM (...) wrapper around grouped UNION ALL, 2-period spine
('T1a_gap1_wrapped_2p', 'TARGET_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval),
                        ('prev', daterange('2023-01-01', '2023-12-31', '[]'), '1 year'::interval)) p(period, rng, iv)
),
all_dates AS (
  SELECT period::text AS period, d::date AS d
  FROM (VALUES ('cur', DATE '2024-01-01'), ('cur', DATE '2024-07-01'),
               ('prev', DATE '2024-01-01'), ('prev', DATE '2024-07-01')) v(period, d)
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, p.period AS b_period,
         (CASE WHEN f.event_date < DATE '2024-07-01' THEN DATE '2024-01-01' ELSE DATE '2024-07-01' END) AS b_date
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.b_period, b.b_date, it.cat, it.sub, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
grouped_union AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT b_period, b_date, cat, sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3,4
      UNION ALL
      (SELECT b_period, b_date, cat, NULL::text AS sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3)
    ) t1
    UNION ALL
    (SELECT b.b_period, b.b_date, NULL::text AS cat, NULL::text AS sub, sum(it.score)::bigint AS sc
     FROM base_rows b
     CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
     GROUP BY 1,2)
  ) t1
)
SELECT coalesce(u.cat, 'all') AS cat, ad.period, ad.d, sum(u.sc)::bigint AS val
FROM all_dates ad LEFT JOIN grouped_union u ON ad.period = u.b_period AND ad.d = u.b_date
GROUP BY 1,2,3
$q$),

-- T1b (Gap 1): 2-level SELECT * FROM (...) wrapper around grouped UNION ALL, 1-period tautological spine
('T1b_gap1_wrapped_1p', 'TARGET_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval)) p(period, rng, iv)
),
all_dates AS (
  SELECT period, NULL::date AS d FROM periods
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, p.period AS b_period, NULL::date AS b_date
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.b_period, b.b_date, it.cat, it.sub, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
grouped_union AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT b_period, b_date, cat, sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3,4
      UNION ALL
      (SELECT b_period, b_date, cat, NULL::text AS sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3)
    ) t1
    UNION ALL
    (SELECT b.b_period, b.b_date, NULL::text AS cat, NULL::text AS sub, sum(it.score)::bigint AS sc
     FROM base_rows b
     CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
     GROUP BY 1,2)
  ) t1
)
SELECT coalesce(u.cat, 'all') AS cat, ad.period, sum(u.sc)::bigint AS val
FROM all_dates ad LEFT JOIN grouped_union u ON ad.period = u.b_period
GROUP BY 1,2
$q$),

-- T2a (Gap 1 + Gap 2): 2-row periods + CAST(generate_series(..., '1 month') AS date) spine
('T2a_gap2_month_2p', 'TARGET_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval),
                        ('prev', daterange('2023-01-01', '2023-12-31', '[]'), '1 year'::interval)) p(period, rng, iv)
),
all_dates AS (
  SELECT period,
         CAST(generate_series(
           CAST(date_trunc('month', CAST(lower(rng) AS date)) AS date) + iv,
           CAST(date_trunc('month', CAST((upper(rng) - '1 day'::interval) AS date)) AS date) + iv,
           '1 month'::interval
         ) AS date) AS d
  FROM periods
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, p.period AS b_period,
         CAST(CAST(date_trunc('month', f.event_date) AS date) + p.iv AS date) AS b_date
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.b_period, b.b_date, it.cat, it.sub, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
grouped_union AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT b_period, b_date, cat, sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3,4
      UNION ALL
      (SELECT b_period, b_date, cat, NULL::text AS sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3)
    ) t1
    UNION ALL
    (SELECT b.b_period, b.b_date, NULL::text AS cat, NULL::text AS sub, sum(it.score)::bigint AS sc
     FROM base_rows b
     CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
     GROUP BY 1,2)
  ) t1
)
SELECT coalesce(u.cat, 'all') AS cat, ad.period, ad.d, sum(u.sc)::bigint AS val
FROM all_dates ad LEFT JOIN grouped_union u ON ad.period = u.b_period AND ad.d = u.b_date
GROUP BY 1,2,3
$q$),

-- T2b (Gap 1 + Gap 2 + unified tautological conjunct): 1-row periods ('cur') + 12-month generate_series
('T2b_gap2_month_1p', 'TARGET_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval)) p(period, rng, iv)
),
all_dates AS (
  SELECT period,
         CAST(generate_series(
           CAST(date_trunc('month', CAST(lower(rng) AS date)) AS date) + iv,
           CAST(date_trunc('month', CAST((upper(rng) - '1 day'::interval) AS date)) AS date) + iv,
           '1 month'::interval
         ) AS date) AS d
  FROM periods
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, p.period AS b_period,
         CAST(CAST(date_trunc('month', f.event_date) AS date) + p.iv AS date) AS b_date
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.b_period, b.b_date, it.cat, it.sub, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
grouped_union AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT b_period, b_date, cat, sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3,4
      UNION ALL
      (SELECT b_period, b_date, cat, NULL::text AS sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3)
    ) t1
    UNION ALL
    (SELECT b.b_period, b.b_date, NULL::text AS cat, NULL::text AS sub, sum(it.score)::bigint AS sc
     FROM base_rows b
     CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
     GROUP BY 1,2)
  ) t1
)
SELECT coalesce(u.cat, 'all') AS cat, ad.period, ad.d, sum(u.sc)::bigint AS val
FROM all_dates ad LEFT JOIN grouped_union u ON ad.period = u.b_period AND ad.d = u.b_date
GROUP BY 1,2,3
$q$),

-- T2c (Gap 1 + Gap 2): 2-row periods + 1-year generate_series
('T2c_gap2_year_2p', 'TARGET_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval),
                        ('prev', daterange('2023-01-01', '2023-12-31', '[]'), '1 year'::interval)) p(period, rng, iv)
),
all_dates AS (
  SELECT period,
         CAST(generate_series(
           CAST(date_trunc('year', CAST(lower(rng) AS date)) AS date) + iv,
           CAST(date_trunc('year', CAST((upper(rng) - '1 day'::interval) AS date)) AS date) + iv,
           '1 year'::interval
         ) AS date) AS d
  FROM periods
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, p.period AS b_period,
         CAST(CAST(date_trunc('year', f.event_date) AS date) + p.iv AS date) AS b_date
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.b_period, b.b_date, it.cat, it.sub, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
grouped_union AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT b_period, b_date, cat, sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3,4
      UNION ALL
      (SELECT b_period, b_date, cat, NULL::text AS sub, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3)
    ) t1
    UNION ALL
    (SELECT b.b_period, b.b_date, NULL::text AS cat, NULL::text AS sub, sum(it.score)::bigint AS sc
     FROM base_rows b
     CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
     GROUP BY 1,2)
  ) t1
)
SELECT coalesce(u.cat, 'all') AS cat, ad.period, ad.d, sum(u.sc)::bigint AS val
FROM all_dates ad LEFT JOIN grouped_union u ON ad.period = u.b_period AND ad.d = u.b_date
GROUP BY 1,2,3
$q$),

-- T3 (Gap 3): Materialized barrier outer WHERE with IS NULL on distinct Var
('T3_gap3_mat_barrier_is_null', 'TARGET_GREEN', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2024-01-01', '2024-12-31', '[]'), '0 day'::interval)) p(period, rng, iv)
),
base_rows AS (
  SELECT f.id, f.entity_id, f.items, CASE WHEN f.entity_id <= 4 THEN 'base' ELSE 'peer' END AS grp_tag
  FROM left_spine_facts f INNER JOIN periods p ON f.event_date <@ p.rng
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, b.grp_tag, it.cat, it.score
  FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, sub text, score int)
),
mat_summary AS MATERIALIZED (
  SELECT coalesce(cat, 'all') AS cat, grp_tag, entity_id, sum(sc)::bigint AS n
  FROM (
    SELECT entity_id, grp_tag, cat, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 1,2,3
    UNION ALL
    SELECT NULL::int AS entity_id, grp_tag, cat, sum(score)::bigint AS sc FROM mapped_rows GROUP BY 2,3
  ) u
  GROUP BY 1,2,3
),
peer_agg AS MATERIALIZED (
  SELECT cat, sum(n)::bigint AS peer_n FROM mat_summary WHERE grp_tag = 'peer' GROUP BY 1
)
SELECT m.cat, m.n, p.peer_n
FROM mat_summary m LEFT JOIN peer_agg p ON p.cat = m.cat
WHERE m.grp_tag = 'base' AND m.entity_id IS NULL
$q$),

-- N1: Wrapper with WHERE false MUST NOT peel
('N1_neg_wrapped_where_false', 'NEG_KEEP_CTE', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.items, (1 / f.denom) AS y FROM left_spine_facts f
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.y, it.cat, it.score FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, score int)
),
ad(p) AS (VALUES ('a'), ('b'))
SELECT ad.p, g.cat, g.s
FROM ad LEFT JOIN (
  SELECT * FROM (
    SELECT 'a'::text AS p, cat, sum(y)::bigint AS s FROM mapped_rows GROUP BY 1,2
    UNION ALL
    SELECT 'b'::text AS p, NULL::text AS cat, sum(y)::bigint AS s FROM mapped_rows GROUP BY 1
  ) t1 WHERE false
) g ON g.p = ad.p
$q$),

-- N2: Wrapper with LIMIT 1 MUST NOT peel
('N2_neg_wrapped_limit_1', 'NEG_KEEP_CTE', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.items, (1 / f.denom) AS y FROM left_spine_facts f
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.y, it.cat, it.score FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, score int)
),
ad(p) AS (VALUES ('a'), ('b'))
SELECT ad.p, g.cat, g.s
FROM ad LEFT JOIN (
  SELECT * FROM (
    SELECT 'a'::text AS p, cat, sum(y)::bigint AS s FROM mapped_rows GROUP BY 1,2
    UNION ALL
    SELECT 'b'::text AS p, NULL::text AS cat, sum(y)::bigint AS s FROM mapped_rows GROUP BY 1
  ) t1 LIMIT 1
) g ON g.p = ad.p
$q$),

-- N3: Contradictory x = 1 AND x IS NULL on materialized barrier MUST stay materialized
('N3_neg_mat_barrier_contradict_eq_null', 'NEG_KEEP_CTE', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.items FROM left_spine_facts f WHERE 1 / f.denom = 1
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, it.cat, it.score FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, score int)
),
mat_summary AS MATERIALIZED (
  SELECT cat, entity_id, count(*) AS n FROM mapped_rows GROUP BY 1,2
)
SELECT cat, n FROM mat_summary WHERE entity_id = 1 AND entity_id IS NULL
UNION ALL
SELECT NULL::text, count(*) FROM mapped_rows WHERE id < 0
$q$),

-- N4: Contradictory x IS NULL AND x IS NOT NULL on materialized barrier MUST stay materialized
('N4_neg_mat_barrier_contradict_nulls', 'NEG_KEEP_CTE', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.items FROM left_spine_facts f WHERE 1 / f.denom = 1
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.entity_id, it.cat, it.score FROM base_rows b
  CROSS JOIN LATERAL jsonb_to_recordset(b.items) AS it(cat text, score int)
),
mat_summary AS MATERIALIZED (
  SELECT cat, entity_id, count(*) AS n FROM mapped_rows GROUP BY 1,2
)
SELECT cat, n FROM mat_summary WHERE entity_id IS NULL AND entity_id IS NOT NULL
UNION ALL
SELECT NULL::text, count(*) FROM mapped_rows WHERE id < 0
$q$),

-- N5: Neon constant join key beside multi-row generate_series MUST stay materialized
('N5_neg_const_key_series', 'NEG_KEEP_CTE', $q$
WITH v(a) AS (VALUES (1), (2)),
p AS (SELECT 1 AS k, generate_series(1, 2) AS d FROM v),
base_rows AS (SELECT f.id, f.entity_id, (1 / f.denom) AS y FROM left_spine_facts f)
SELECT p.k, g.tag, g.sv FROM p
LEFT JOIN (
  SELECT 1 AS k, 1 AS d, 'a'::text AS tag, count(*) AS sv FROM base_rows WHERE id <= 100 GROUP BY entity_id
  UNION ALL
  SELECT 2 AS k, 2 AS d, 'b'::text AS tag, sum(y) AS sv FROM base_rows GROUP BY entity_id
) g ON g.k = p.k AND g.d = p.d
$q$),

-- N6: Neon 2-row VALUES where 1 row has empty generate_series (only 1 emitted row) MUST stay materialized
('N6_neg_empty_row_series', 'NEG_KEEP_CTE', $q$
WITH v(lo, hi) AS (VALUES (1, 1), (5, 1)),
p AS (SELECT generate_series(lo, hi) AS k FROM v),
base_rows AS (SELECT f.id, f.entity_id, (1 / f.denom) AS y FROM left_spine_facts f)
SELECT p.k, g.tag, g.sv FROM p
LEFT JOIN (
  SELECT 1 AS k, 'a'::text AS tag, count(*) AS sv FROM base_rows WHERE id <= 100 GROUP BY entity_id
  UNION ALL
  SELECT 2 AS k, 'b'::text AS tag, sum(y) AS sv FROM base_rows GROUP BY entity_id
) g ON g.k = p.k
$q$),

-- N7: Folded constant SRF expression (generate_series(1,2) * 0) MUST stay materialized
('N7_neg_zero_series_const_key', 'NEG_KEEP_CTE', $q$
WITH v(a) AS (VALUES (1), (2)),
p AS (SELECT generate_series(1, 2) * 0 AS k FROM v),
base_rows AS (SELECT f.id, f.entity_id, (1 / f.denom) AS y FROM left_spine_facts f)
SELECT p.k, g.tag, g.sv FROM p
LEFT JOIN (
  SELECT 0 AS k, 'a'::text AS tag, count(*) AS sv FROM base_rows WHERE id <= 100 GROUP BY entity_id
  UNION ALL
  SELECT 1 AS k, 'b'::text AS tag, sum(y) AS sv FROM base_rows GROUP BY entity_id
) g ON g.k = p.k
$q$),

-- N8: All-NULL VALUES spine MUST stay materialized
('N8_neg_null_values_spine', 'NEG_KEEP_CTE', $q$
WITH p(k) AS (VALUES (NULL::int), (NULL::int)),
base_rows AS (SELECT f.id, f.entity_id, (1 / f.denom) AS y FROM left_spine_facts f)
SELECT p.k, g.tag, g.sv FROM p
LEFT JOIN (
  SELECT 1 AS k, 'a'::text AS tag, count(*) AS sv FROM base_rows WHERE id <= 100 GROUP BY entity_id
  UNION ALL
  SELECT 2 AS k, 'b'::text AS tag, sum(y) AS sv FROM base_rows GROUP BY entity_id
) g ON g.k = p.k
$q$),

-- N9: Duplicate VALUES spine MUST stay materialized
('N9_neg_dup_values_spine', 'NEG_KEEP_CTE', $q$
WITH p(k) AS (VALUES (1), (1)),
base_rows AS (SELECT f.id, f.entity_id, (1 / f.denom) AS y FROM left_spine_facts f)
SELECT p.k, g.tag, g.sv FROM p
LEFT JOIN (
  SELECT 1 AS k, 'a'::text AS tag, count(*) AS sv FROM base_rows WHERE id <= 100 GROUP BY entity_id
  UNION ALL
  SELECT 2 AS k, 'b'::text AS tag, sum(y) AS sv FROM base_rows GROUP BY entity_id
) g ON g.k = p.k
$q$);

SELECT label, kind, p.sifts >= 2 AS used_sift, p.heaps, p.cte_base,
       pg_temp.outcome(q, false) = pg_temp.outcome(q, true) AS parity_ok
FROM reg_cases, LATERAL pg_temp.plan_probe(q) p
ORDER BY label COLLATE "C";

INSERT INTO left_spine_facts
VALUES (99999, 1, DATE '2024-06-01', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 5)), 0);

SELECT label, kind,
       pg_temp.outcome(q, false) AS pg_out,
       pg_temp.outcome(q, true) AS sift_out,
       pg_temp.outcome(q, false) = pg_temp.outcome(q, true) AS same_err
FROM reg_cases
WHERE kind = 'NEG_KEEP_CTE'
ORDER BY label COLLATE "C";

RESET seq_page_cost;
DROP TABLE reg_cases, left_spine_facts;
