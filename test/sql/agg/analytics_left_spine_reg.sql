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
    IF line ~ 'Input Aggregate Count: ([0-9]+)' THEN s := s + (regexp_match(line, 'Input Aggregate Count: ([0-9]+)'))[1]::int - 1; END IF;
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

-- Neon review regressions (6e07843b62, 76a6c7901f, 6568fe1491) across F2/F1 sift_col & sift_table
CREATE FUNCTION pg_temp.const_one(int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT 1; $$;
CREATE FUNCTION pg_temp.plan_has(q text, pat text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF line ~ pat THEN RETURN true; END IF;
  END LOOP;
  RETURN false;
END;
$$;

CREATE TABLE nreg_dim (id int PRIMARY KEY, kind text NOT NULL, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO nreg_dim VALUES (1, 'k0', NULL), (2, 'k1', NULL);
ANALYZE nreg_dim;

CREATE TABLE nreg_f2_col (
  id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
  denom int NOT NULL, txt text NOT NULL, pat text NOT NULL, payload jsonb NOT NULL,
  metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO nreg_f2_col
SELECT g, 1 + (g % 20), DATE '2024-01-01' + (g % 60),
       CASE WHEN g = 1000 THEN 0 ELSE 1 END,
       'abc', CASE WHEN g = 1000 THEN '[bad_re' ELSE 'a' END,
       CASE WHEN g = 1000 THEN '{"items":"not_an_array","extra":"not_an_array"}'::jsonb
            ELSE '{"items":[{"k":"k0","v":1}],"extra":[{"x":1}]}'::jsonb END,
       CASE WHEN g = 1000 THEN '{"m1":"abc"}'::jsonb
            ELSE jsonb_build_object('m1', ((g % 10) + 1)::text) END
FROM generate_series(1, 1000) g;
INSERT INTO nreg_f2_col VALUES
  (10000, 999999, DATE '2024-02-01', 1, 'abc', '[bad_re', '{"items":[{"k":"k0","v":1}],"extra":"not_an_array"}'::jsonb, '{"m1":"abc"}'::jsonb),
  (10001, 999999, DATE '2024-02-01', 1, 'abc', '[bad_re', '{"items":[{"k":"k0","v":1}],"extra":"not_an_array"}'::jsonb, '"not_an_object"'::jsonb);
CREATE INDEX nreg_f2_col_idx ON nreg_f2_col USING sift_col (id, entity_id, event_date, denom, txt, pat, payload, metrics)
  WITH (paths = 'payload.items[]{k text, v int}, payload.extra[]{x int}, metrics.* float8');
ANALYZE nreg_f2_col;

DO $$
DECLARE
  orig_f1 text := current_setting('sift.test_create_format1', true);
BEGIN
  IF orig_f1 IS NOT NULL THEN
    PERFORM set_config('sift.test_create_format1', 'off', false);
  END IF;
  CREATE TABLE nreg_f2_tbl (LIKE nreg_f2_col) USING sift_table WITH (autovacuum_enabled = false);
  INSERT INTO nreg_f2_tbl SELECT * FROM nreg_f2_col;
  IF orig_f1 IS NOT NULL THEN
    PERFORM set_config('sift.test_create_format1', 'on', false);
  END IF;
  CREATE TABLE nreg_f1_col (LIKE nreg_f2_col) WITH (autovacuum_enabled = false);
  INSERT INTO nreg_f1_col SELECT * FROM nreg_f2_col;
  CREATE INDEX nreg_f1_col_idx ON nreg_f1_col USING sift_col (id, entity_id, event_date, denom, txt, pat, payload, metrics)
    WITH (paths = 'payload.items[]{k text, v int}, payload.extra[]{x int}, metrics.* float8');
  CREATE TABLE nreg_f1_tbl (LIKE nreg_f2_col) USING sift_table WITH (autovacuum_enabled = false);
  INSERT INTO nreg_f1_tbl SELECT * FROM nreg_f2_col;
  IF orig_f1 IS NOT NULL THEN
    PERFORM set_config('sift.test_create_format1', orig_f1, false);
  END IF;
END $$;
VACUUM (FREEZE, ANALYZE) nreg_f2_tbl, nreg_f1_col, nreg_f1_tbl;

CREATE TABLE nreg_cases (label text PRIMARY KEY, tpl text NOT NULL);
INSERT INTO nreg_cases VALUES
('R1a_uncorr_jrs_lateral', $q$
WITH base_rows AS (SELECT f.id, f.entity_id, f.payload FROM %I f WHERE f.id < 0)
SELECT count(*) FROM base_rows
UNION ALL
SELECT count(*) FROM base_rows b CROSS JOIN LATERAL (SELECT x FROM jsonb_to_recordset('"not_an_array"'::jsonb) AS s(x int)) l
$q$),
('R1b_uncorr_gs_from', $q$
WITH base_rows AS (SELECT f.id, f.entity_id, f.payload FROM %I f WHERE f.id < 0)
SELECT count(*) FROM base_rows
UNION ALL
SELECT count(*) FROM base_rows b, generate_series(1, 2, 0) g
$q$),
('R1c_uncorr_jrs_from_hoist', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.payload FROM %I f
  WHERE f.entity_id IN (SELECT r.entity_id FROM (SELECT f1.entity_id, row_number() OVER (ORDER BY f1.entity_id) AS rn FROM %I f1 GROUP BY f1.entity_id) r WHERE r.rn <= 0)
)
SELECT count(*) FROM base_rows
UNION ALL
SELECT count(*) FROM base_rows b, jsonb_to_recordset('"not_an_array"'::jsonb) AS s(x int)
$q$),
('R2_two_level_const_proj', $q$
WITH base_rows AS (SELECT f.id, f.entity_id, f.payload FROM %I f WHERE 1 / f.denom = 1)
SELECT count(*) FROM base_rows
UNION ALL
SELECT count(*) FROM base_rows b
INNER JOIN LATERAL (SELECT y.j FROM (SELECT x.j FROM (SELECT '"not_an_array"'::jsonb AS j FROM base_rows b2) x) y, jsonb_to_recordset(y.j) s(a int)) l ON true
$q$),
('R3a_semi_join_lat_regexp', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.txt, f.pat FROM %I f
  WHERE f.id <> 1000 AND f.entity_id IN (
    SELECT r.entity_id FROM (
      SELECT f1.entity_id, row_number() OVER (ORDER BY count(*) DESC, f1.entity_id) AS rn
      FROM %I f1 WHERE f1.id <> 1000 AND f1.entity_id <= 20 GROUP BY f1.entity_id
    ) r WHERE r.rn <= 20
  )
)
SELECT count(*) FROM base_rows
UNION ALL
SELECT count(*) FROM base_rows b CROSS JOIN LATERAL (SELECT m FROM regexp_matches(b.txt, b.pat) m) s
$q$),
('R3b_semi_join_lat_jrs_extra', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.payload FROM %I f
  WHERE f.id <> 1000 AND f.entity_id IN (
    SELECT r.entity_id FROM (
      SELECT f1.entity_id, row_number() OVER (ORDER BY count(*) DESC, f1.entity_id) AS rn
      FROM %I f1 WHERE f1.id <> 1000 AND f1.entity_id <= 20 GROUP BY f1.entity_id
    ) r WHERE r.rn <= 20
  )
)
SELECT count(*) FROM base_rows
UNION ALL
SELECT count(*) FROM base_rows b CROSS JOIN LATERAL (SELECT x FROM jsonb_to_recordset(b.payload -> 'extra') AS s(x int)) l
$q$),
('R4a_unfolded_join_case', $q$
WITH p(a, b) AS (VALUES (1, 1), (2, 2)),
bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT p.a, g.sv FROM p
LEFT JOIN (SELECT 1 AS k, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.k = CASE WHEN false THEN p.a ELSE 1 END
$q$),
('R4b_unfolded_join_coalesce', $q$
WITH p(a, b) AS (VALUES (1, 1), (2, 2)),
bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT p.a, g.sv FROM p
LEFT JOIN (SELECT 1 AS k, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.k = COALESCE(1, p.a)
$q$),
('R4c_unfolded_join_sql_fn', $q$
WITH p(a, b) AS (VALUES (1, 1), (2, 2)),
bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT p.a, g.sv FROM p
LEFT JOIN (SELECT 1 AS k, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.k = pg_temp.const_one(p.a)
$q$),
('R5a_exists_left_rhs_ec', $q$
WITH bf AS (
  SELECT f.id, f.entity_id, f.payload FROM %I f
  WHERE f.id = 1000 AND EXISTS (
    SELECT 1 FROM LATERAL (SELECT it.k FROM jsonb_to_recordset(f.payload -> 'items') AS it(k text, v int)) o
    LEFT JOIN nreg_dim d2 ON d2.kind = o.k
    WHERE o.k = 'k0' AND d2.kind = 'k1'
  )
)
SELECT count(*) FROM bf
UNION ALL
SELECT count(*) FROM bf b CROSS JOIN LATERAL (SELECT it.v FROM jsonb_to_recordset(b.payload -> 'items') AS it(k text, v int)) l
$q$),
('R5b_exists_dup_alias_ec', $q$
WITH bf AS (
  SELECT f.id, f.entity_id, f.payload FROM %I f
  WHERE f.id = 1000 AND EXISTS (
    SELECT 1 FROM (SELECT it.k AS k1, it.k AS k2 FROM jsonb_to_recordset(f.payload -> 'items') AS it(k text, v int)) o
    WHERE o.k1 = 'k0' AND o.k2 = 'k1'
  )
)
SELECT count(*) FROM bf
UNION ALL
SELECT count(*) FROM bf b CROSS JOIN LATERAL (SELECT it.v FROM jsonb_to_recordset(b.payload -> 'items') AS it(k text, v int)) l
$q$),
('R6_mid_two_table_cte', $q$
WITH c_mid AS (
  SELECT f.id, f.denom, d.items FROM %I f INNER JOIN nreg_dim d ON d.id = f.entity_id
),
c1 AS MATERIALIZED (
  SELECT m.id, m.items FROM c_mid m WHERE 1 / m.denom = 1
)
SELECT it.k, count(c1.id) FROM c1 INNER JOIN LATERAL jsonb_to_recordset(c1.items) AS it(k text, v int) ON true GROUP BY it.k
UNION ALL
SELECT NULL::text, count(c1.id) FROM c1 WHERE c1.id < 500
$q$),
('R7a_barrier_null_col', $q$
WITH p(k) AS (VALUES (1), (2)),
bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT p.k, g.sv FROM p
LEFT JOIN (SELECT NULL::int AS k, s AS sv FROM (SELECT 1 AS k, sum(y) AS s FROM bad GROUP BY entity_id) x) g ON g.k = p.k
$q$),
('R7b_unfolded_coalesce_srf', $q$
WITH p AS (SELECT COALESCE(1, generate_series(1, 2)) AS k),
bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT p.k, g.sv FROM p
LEFT JOIN (SELECT 1 AS k, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.k = p.k
$q$),
('R7c_unfolded_case_srf', $q$
WITH p AS (SELECT CASE WHEN true THEN 1 ELSE generate_series(1, 2) END AS k),
bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT p.k, g.sv FROM p
LEFT JOIN (SELECT 1 AS k, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.k = p.k
$q$),
('R8a_tlist_raise_in_sublink', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.denom FROM %I f
  WHERE f.id <> 999999 AND f.entity_id IN (SELECT d.id FROM nreg_dim d WHERE d.kind = 'k1' GROUP BY d.id)
)
SELECT count(*)::bigint AS c FROM base_rows
UNION ALL SELECT sum(entity_id)::bigint FROM base_rows
UNION ALL SELECT count(*)::bigint FROM (SELECT 1 / br.denom AS x FROM base_rows br) s WHERE s.x = 1
$q$),
('R8b_tlist_raise_inner_join', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.denom FROM %I f
  INNER JOIN nreg_dim d ON d.id = f.entity_id
  WHERE f.id <> 999999 AND d.id = 2
)
SELECT count(*)::bigint AS c FROM base_rows
UNION ALL SELECT sum(entity_id)::bigint FROM base_rows
UNION ALL SELECT count(*)::bigint FROM (SELECT 1 / br.denom AS x FROM base_rows br) s WHERE s.x = 1
$q$),
('R9a_limit_neg_raising_cte', $q$
WITH bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT count(*) FROM (SELECT * FROM bad LIMIT -1) s
UNION ALL SELECT sum(y) FROM bad
$q$),
('R9b_limit_neg_sublink', $q$
WITH bad AS (SELECT id, entity_id, (1 / denom) AS y FROM %I)
SELECT sum(y) FROM bad WHERE EXISTS (SELECT 1 LIMIT -1)
UNION ALL SELECT sum(y) FROM bad
$q$),
('R10a_parsed_metrics_sift_agg', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', DATE '2024-01-01', DATE '2024-03-01')) p(period, d0, d1)
),
all_dates AS (
  SELECT d::date AS d FROM (VALUES (DATE '2024-01-01'), (DATE '2024-01-02')) v(d)
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.metrics, p.period
  FROM %I f
  JOIN periods p ON f.event_date BETWEEN p.d0 AND p.d1
  JOIN nreg_dim d ON d.id = f.entity_id
  WHERE f.id <> 1000
),
parsed_metrics AS (
  SELECT bf.id, bf.event_date, d2.kind, CAST((m.v #>> '{}') AS float8) AS val
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_each(bf.metrics) AS m(k, v)
  LEFT JOIN nreg_dim d2 ON d2.id = bf.entity_id AND d2.kind = m.k
),
agg_metrics AS (
  SELECT ad.d, agg.kind, agg.avg_val
  FROM all_dates ad
  LEFT JOIN (
    SELECT event_date, kind, avg(val) AS avg_val
    FROM parsed_metrics
    GROUP BY event_date, kind
  ) agg ON agg.event_date = ad.d
)
SELECT d::text, coalesce(kind, ''), round(avg_val::numeric, 4) FROM agg_metrics
UNION ALL
SELECT 'cnt', NULL::text, count(*)::numeric FROM base_facts
$q$),
('R10b_parsed_metrics_pg_fallback', $q$
WITH periods AS (SELECT * FROM (VALUES ('cur', DATE '2024-01-01', DATE '2024-03-01')) p(period, d0, d1)),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.metrics, p.period
  FROM %I f JOIN periods p ON f.event_date BETWEEN p.d0 AND p.d1 JOIN nreg_dim d ON d.id = f.entity_id WHERE f.id <> 1000
),
parsed_metrics AS (
  SELECT bf.id, bf.event_date, d2.kind, CAST((m.v #>> '{}') AS float8) AS val
  FROM base_facts bf CROSS JOIN LATERAL jsonb_each(bf.metrics) AS m(k, v)
  LEFT JOIN nreg_dim d2 ON d2.id = bf.entity_id AND d2.kind = m.k WHERE bf.id > 0
)
SELECT 'cnt'::text, NULL::text, count(*)::numeric FROM base_facts
UNION ALL SELECT 'sum_e', NULL::text, sum(entity_id)::numeric FROM base_facts
UNION ALL SELECT 'pm', coalesce(pm.kind, ''), count(*)::numeric
FROM parsed_metrics pm JOIN (VALUES (1.0::float8), (2.0::float8)) v(x) ON v.x = pm.val GROUP BY 1, 2
$q$),
('R10c_parsed_metrics_direct_div', $q$
WITH base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.denom, f.metrics
  FROM %I f
  JOIN nreg_dim d ON d.id = f.entity_id
  WHERE f.id <> 1000
),
parsed_metrics AS (
  SELECT bf.id, bf.event_date, (1.0 / bf.denom)::float8 AS val
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_each(bf.metrics) AS m(k, v)
)
SELECT count(*)::bigint AS c, NULL::numeric AS s FROM base_facts
UNION ALL
SELECT count(*)::bigint, round(sum(val)::numeric, 4) FROM parsed_metrics
$q$),
('R10d_parsed_metrics_postagg_nps', $q$
WITH periods AS (SELECT * FROM (VALUES ('cur', DATE '2024-01-01', DATE '2024-03-01')) p(period, d0, d1)),
base_facts AS (SELECT f.id, f.entity_id, f.event_date, f.metrics, p.period FROM %I f JOIN periods p ON f.event_date BETWEEN p.d0 AND p.d1 JOIN nreg_dim d ON d.id = f.entity_id WHERE f.id <> 1000),
parsed_metrics AS (SELECT bf.id, bf.event_date, bf.period, d2.kind, CAST((m.v #>> '{}') AS float8) AS val FROM base_facts bf CROSS JOIN LATERAL jsonb_each(bf.metrics) AS m(k, v) LEFT JOIN nreg_dim d2 ON d2.id = bf.entity_id AND d2.kind = m.k),
agg_metrics AS (
  SELECT event_date, kind, period, avg(val) AS avg_val, count(DISTINCT id) AS cnt,
         json_build_object('v', 100 * (CAST(count(DISTINCT id) FILTER (WHERE val >= 8.0) AS float8) / nullif(count(DISTINCT id), 0)
                                     - CAST(count(DISTINCT id) FILTER (WHERE val < 6.0) AS float8) / nullif(count(DISTINCT id), 0))) AS nps
  FROM parsed_metrics GROUP BY event_date, kind, period)
SELECT event_date::text, coalesce(kind, ''), round(avg_val::numeric, 4), cnt::bigint, nps::text FROM agg_metrics
UNION ALL SELECT 'cnt', NULL::text, NULL::numeric, count(*)::bigint, NULL::text FROM base_facts
$q$),
('R10e_preagg_div_plus_count', $q$
WITH base_rows AS (SELECT f.id, f.entity_id, f.denom FROM %I f WHERE f.id <> 999999)
SELECT count(*)::bigint FROM base_rows WHERE id < 0 UNION ALL SELECT ((1 / denom) + count(*))::bigint FROM base_rows GROUP BY denom
$q$),
('R10f_preagg_count_filter_div', $q$
WITH base_rows AS (SELECT f.id, f.entity_id, f.denom FROM %I f WHERE f.id <> 999999)
SELECT count(*)::bigint FROM base_rows WHERE id < 0 UNION ALL SELECT count(*) FILTER (WHERE 1 / denom > 0)::bigint FROM base_rows GROUP BY entity_id
$q$),
('R10g_preagg_filtered_safe', $q$
WITH base_rows AS (SELECT f.id, f.entity_id, f.denom FROM %I f JOIN nreg_dim d ON d.id = f.entity_id WHERE f.id <> 1000)
SELECT count(*)::bigint FROM base_rows UNION ALL SELECT ((1 / denom) + count(*) FILTER (WHERE 1 / denom > 0))::bigint FROM base_rows GROUP BY denom
$q$),
('R11a_qbar_window_pushdown', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.denom FROM %I f
  JOIN nreg_dim d ON d.id = f.entity_id
  WHERE f.id <> 1000
)
SELECT count(*)::bigint FROM base_rows
UNION ALL
SELECT count(*)::bigint FROM (
  SELECT entity_id, denom, count(*) OVER (PARTITION BY entity_id, denom) AS c FROM base_rows
) m WHERE 1 / m.denom = 1
UNION ALL
SELECT count(*)::bigint FROM (
  SELECT entity_id, denom FROM base_rows GROUP BY entity_id, denom
) g WHERE 1 / g.denom = 1
$q$),
('R11b_mat_mid_nested_with', $q$
WITH base_rows AS (SELECT f.id, f.entity_id, (1 / f.denom) AS y FROM %I f WHERE f.id < 0),
m2 AS MATERIALIZED (SELECT 'bad'::int AS z),
mid AS MATERIALIZED (SELECT z FROM m2)
SELECT sum(y)::bigint FROM base_rows
UNION ALL
SELECT count(*)::bigint FROM (
  WITH inner_c AS (SELECT z FROM mid)
  SELECT * FROM base_rows, inner_c
) s
$q$),
('R11c_left_join_b2_reduce_outer', $q$
WITH base_rows AS (
  SELECT f.id, f.entity_id, f.denom FROM %I f
  JOIN nreg_dim d ON d.id = f.entity_id
  WHERE f.id <> 1000
)
SELECT count(*)::bigint FROM base_rows
UNION ALL
SELECT count(*)::bigint FROM base_rows b1
LEFT JOIN base_rows b2 ON b1.id + 1 = b2.id
WHERE (1 / b2.denom) + b1.id * 0 = 1
$q$);

SELECT tbl, label,
       pg_temp.outcome(replace(tpl, '%I', tbl), false) = pg_temp.outcome(replace(tpl, '%I', tbl), true) AS parity_ok
FROM unnest(ARRAY['nreg_f2_col', 'nreg_f2_tbl', 'nreg_f1_col', 'nreg_f1_tbl']) tbl,
     nreg_cases
ORDER BY tbl COLLATE "C", label COLLATE "C";

-- Verify Arm 1 still gets Sift Aggregate on R3a / R3b / R8a / R8b even while raising arm is fenced,
-- and R10a keeps Sift Aggregate on parsed_metrics with no Subquery Scan fence
BEGIN;
SET LOCAL sift.agg_force = on;
SELECT (SELECT p.sifts >= 2 FROM pg_temp.plan_probe(replace((SELECT tpl FROM nreg_cases WHERE label = 'R3a_semi_join_lat_regexp'), '%I', 'nreg_f2_col')) p) AS r3a_arm1_sifts_ok,
       (SELECT p.sifts >= 2 FROM pg_temp.plan_probe(replace((SELECT tpl FROM nreg_cases WHERE label = 'R3b_semi_join_lat_jrs_extra'), '%I', 'nreg_f2_col')) p) AS r3b_arm1_sifts_ok,
       (SELECT p.sifts >= 2 FROM pg_temp.plan_probe(replace((SELECT tpl FROM nreg_cases WHERE label = 'R8a_tlist_raise_in_sublink'), '%I', 'nreg_f2_col')) p) AS r8a_arm1_sifts_ok,
       (SELECT p.sifts >= 2 FROM pg_temp.plan_probe(replace((SELECT tpl FROM nreg_cases WHERE label = 'R8b_tlist_raise_inner_join'), '%I', 'nreg_f2_col')) p) AS r8b_arm1_sifts_ok,
       (SELECT p.sifts >= 2 AND p.heaps = 0 FROM pg_temp.plan_probe(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10a_parsed_metrics_sift_agg'), '%I', 'nreg_f2_col')) p) AS r10a_sifts_ok,
       NOT pg_temp.plan_has(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10a_parsed_metrics_sift_agg'), '%I', 'nreg_f2_col'), 'Subquery Scan on (bf|base_facts|parsed_metrics)|CTE Scan') AS r10a_no_subq_ok,
       pg_temp.plan_has(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10a_parsed_metrics_sift_agg'), '%I', 'nreg_f2_col'), 'Expansion: Lateral jsonb_each') AS r10a_lat_sift_ok,
       pg_temp.outcome(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10a_parsed_metrics_sift_agg'), '%I', 'nreg_f2_col'), true) LIKE 'ok:%' AS r10a_no_err_ok,
       pg_temp.outcome(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10b_parsed_metrics_pg_fallback'), '%I', 'nreg_f2_col'), true) LIKE 'ok:%' AS r10b_no_err_ok,
       pg_temp.outcome(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10c_parsed_metrics_direct_div'), '%I', 'nreg_f2_col'), true) LIKE 'ok:%' AS r10c_no_err_ok,
       (SELECT p.sifts >= 2 AND p.heaps = 0 FROM pg_temp.plan_probe(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10d_parsed_metrics_postagg_nps'), '%I', 'nreg_f2_col')) p) AS r10d_sifts_ok,
       NOT pg_temp.plan_has(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10d_parsed_metrics_postagg_nps'), '%I', 'nreg_f2_col'), 'Subquery Scan on parsed_metrics|CTE Scan') AS r10d_no_subq_ok,
       pg_temp.plan_has(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10d_parsed_metrics_postagg_nps'), '%I', 'nreg_f2_col'), 'Expansion: Lateral jsonb_each') AS r10d_lat_sift_ok,
       pg_temp.outcome(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10d_parsed_metrics_postagg_nps'), '%I', 'nreg_f2_col'), true) LIKE 'ok:%' AS r10d_no_err_ok,
       pg_temp.outcome(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10e_preagg_div_plus_count'), '%I', 'nreg_f2_col'), true) = '22012' AS r10e_err_ok,
       pg_temp.outcome(replace((SELECT tpl FROM nreg_cases WHERE label = 'R10f_preagg_count_filter_div'), '%I', 'nreg_f2_col'), true) = '22012' AS r10f_err_ok;
SELECT tbl,
       (SELECT p.sifts >= 2 FROM pg_temp.plan_probe(replace(tpl, '%I', tbl)) p) AS r10b_sifts_ok,
       pg_temp.plan_has(replace(tpl, '%I', tbl), 'Subquery Scan on bf') AS r10b_subq_bf_ok,
       pg_temp.outcome(replace(tpl, '%I', tbl), true) LIKE 'ok:%' AS r10b_no_err_ok,
       pg_temp.outcome(replace(replace(tpl, '%I', tbl), 'f.id <> 1000', 'f.id > 0'), false) = '22P02' AND pg_temp.outcome(replace(replace(tpl, '%I', tbl), 'f.id <> 1000', 'f.id > 0'), true) = '22P02' AS r10b_22p02_ok,
       pg_temp.outcome(replace(replace(replace(tpl, '%I', tbl), 'JOIN nreg_dim d ON', 'LEFT JOIN nreg_dim d ON'), 'f.id <> 1000', 'f.id = 10001'), false) = '22023' AND pg_temp.outcome(replace(replace(replace(tpl, '%I', tbl), 'JOIN nreg_dim d ON', 'LEFT JOIN nreg_dim d ON'), 'f.id <> 1000', 'f.id = 10001'), true) = '22023' AS r10b_22023_ok
FROM unnest(ARRAY['nreg_f2_col', 'nreg_f2_tbl', 'nreg_f1_col', 'nreg_f1_tbl']) tbl,
     (SELECT tpl FROM nreg_cases WHERE label = 'R10b_parsed_metrics_pg_fallback') c
ORDER BY tbl COLLATE "C";
-- cte_owner_correlated() hoisted/subplan CTE with ctelevelsup == 1 (EXPLAIN + execution, no 54001)
SELECT (SELECT p.sifts >= 1 FROM pg_temp.plan_probe($q$
  SELECT (WITH c AS MATERIALIZED (SELECT 2 AS id)
          SELECT count(*) FROM nreg_f2_col f WHERE f.entity_id IN (SELECT id FROM c))
$q$) p) AS cte_corr_explain_ok,
       pg_temp.outcome($q$
  SELECT (WITH c AS MATERIALIZED (SELECT 2 AS id)
          SELECT count(*) FROM nreg_f2_col f WHERE f.entity_id IN (SELECT id FROM c))
$q$, false) = pg_temp.outcome($q$
  SELECT (WITH c AS MATERIALIZED (SELECT 2 AS id)
          SELECT count(*) FROM nreg_f2_col f WHERE f.entity_id IN (SELECT id FROM c))
$q$, true) AS cte_corr_parity_ok;
COMMIT;

-- Plan-time EXPLAIN overflow / SQLValueFunction safety (must not error)
SELECT (SELECT p.sifts >= 0 FROM pg_temp.plan_probe($q$
  WITH p AS (SELECT generate_series(timestamp '294276-12-31', timestamp '294276-12-31', interval '100 years') AS d),
       bad AS (SELECT id, entity_id, (1 / denom) AS y FROM nreg_f2_col)
  SELECT p.d, g.sv FROM p LEFT JOIN (SELECT timestamp '294276-12-31' AS d, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.d = p.d
$q$) p) AS ts_ovf_explain_ok,
       (SELECT p.sifts >= 0 FROM pg_temp.plan_probe($q$
  -- 1-row numeric_add overflow boundary test (test-budget)
  WITH p AS (SELECT generate_series(1e131071::numeric, 1e131071::numeric, 1e131071::numeric) AS n),
       bad AS (SELECT id, entity_id, (1 / denom) AS y FROM nreg_f2_col)
  SELECT p.n, g.sv FROM p LEFT JOIN (SELECT 1::numeric AS n, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.n = p.n
$q$) p) AS num_ovf_explain_ok,
       (SELECT p.sifts >= 0 FROM pg_temp.plan_probe($q$
  -- 1-row max numeric stop+step overflow boundary test (test-budget)
  WITH p AS (SELECT generate_series(9e131071::numeric, 9e131071::numeric, 9e131071::numeric) AS n),
       bad AS (SELECT id, entity_id, (1 / denom) AS y FROM nreg_f2_col)
  SELECT p.n, g.sv FROM p LEFT JOIN (SELECT 1::numeric AS n, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.n = p.n
$q$) p) AS num_max_ovf_explain_ok,
       pg_temp.outcome($q$
  -- 1-row max numeric stop+step overflow parity test (test-budget)
  WITH p AS (SELECT generate_series(9e131071::numeric, 9e131071::numeric, 9e131071::numeric) AS n),
       bad AS (SELECT id, entity_id, (1 / denom) AS y FROM nreg_f2_col)
  SELECT p.n, g.sv FROM p LEFT JOIN (SELECT 1::numeric AS n, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.n = p.n
$q$, false) = pg_temp.outcome($q$
  -- 1-row max numeric stop+step overflow parity test (test-budget)
  WITH p AS (SELECT generate_series(9e131071::numeric, 9e131071::numeric, 9e131071::numeric) AS n),
       bad AS (SELECT id, entity_id, (1 / denom) AS y FROM nreg_f2_col)
  SELECT p.n, g.sv FROM p LEFT JOIN (SELECT 1::numeric AS n, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.n = p.n
$q$, true) AS num_max_ovf_parity_ok,
       (SELECT p.sifts >= 0 FROM pg_temp.plan_probe($q$
  WITH p AS (SELECT CURRENT_DATE + generate_series(0, 1) AS d),
       bad AS (SELECT id, entity_id, (1 / denom) AS y FROM nreg_f2_col)
  SELECT p.d, g.sv FROM p LEFT JOIN (SELECT CURRENT_DATE AS d, sum(y) AS sv FROM bad GROUP BY entity_id) g ON g.d = p.d
$q$) p) AS sqlval_explain_ok;

DROP TABLE nreg_cases, nreg_f2_col, nreg_f2_tbl, nreg_f1_col, nreg_f1_tbl, nreg_dim;
DROP FUNCTION pg_temp.const_one(int);
RESET seq_page_cost;
DROP TABLE reg_cases, left_spine_facts;
