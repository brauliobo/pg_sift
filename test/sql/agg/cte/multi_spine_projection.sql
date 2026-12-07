\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;

CREATE TABLE multi_spine_facts (event_date date NOT NULL, set_id int NOT NULL, items int[] NOT NULL);
INSERT INTO multi_spine_facts VALUES (DATE '5874897-12-31', 1, ARRAY[1]);
INSERT INTO multi_spine_facts
SELECT CASE WHEN i % 2 = 0 THEN DATE '2025-01-01' ELSE DATE '2024-01-01' END, 1 + i / 2 % 2, ARRAY[1, 2]
FROM generate_series(1, 128) i;
CREATE INDEX ON multi_spine_facts USING sift_col (event_date, set_id, items);
VACUUM (FREEZE, ANALYZE) multi_spine_facts;

CREATE FUNCTION pg_temp.multi_spine_plans(q text) RETURNS int
LANGUAGE plpgsql SET sift.enable_agg = on AS $$
DECLARE line text; plans int := 0;
BEGIN
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF line ~ 'Custom Scan \(Sift (Streaming )?Aggregate\)' THEN
      plans := plans + 1;
    END IF;
  END LOOP;
  RETURN plans;
END $$;

CREATE FUNCTION pg_temp.multi_spine_result(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE result text;
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE 'SELECT jsonb_agg(r ORDER BY to_jsonb(r))::text FROM (' || q || ') r' INTO result;
  RETURN result;
EXCEPTION WHEN datetime_field_overflow THEN
  RETURN SQLSTATE;
END $$;

SELECT shape, grain, pg_temp.multi_spine_plans(q) AS plans,
       pg_temp.multi_spine_result(q, false) LIKE '[%' AND
       pg_temp.multi_spine_result(q, false) = pg_temp.multi_spine_result(q, true) AS parity
FROM (VALUES ('full', 'day', '1 day'), ('full', 'week', '1 week'), ('full', 'month', '1 month'),
             ('full', 'quarter', '3 months'), ('full', 'year', '1 year'),
             ('sets', 'month', '1 month'), ('filtered', 'month', '1 month'), ('reduced', 'month', '1 month'))
  cases(shape, grain, step)
CROSS JOIN LATERAL (SELECT format($q$
  WITH sets(set_id) AS (VALUES (1), (2)),
  periods(period, rng, iv) AS NOT MATERIALIZED (
    VALUES ('current', daterange('2025-01-01', '2025-01-02'), INTERVAL '0'),
           ('previous', daterange('2024-01-01', '2024-01-02'), INTERVAL '1 year')
  ),
  all_dates AS NOT MATERIALIZED (
    SELECT period, generate_series(date_trunc(%1$L, lower(rng)) + iv,
      date_trunc(%1$L, lower(rng)) + iv + INTERVAL %2$L, INTERVAL %2$L)::date AS dt %3$s
    FROM periods
  ),
  facts AS MATERIALIZED (
    SELECT period, (date_trunc(%1$L, event_date::timestamp)::date + %4$s)::date AS dt, %5$s AS set_id, items
    FROM multi_spine_facts JOIN periods ON event_date <@ rng
    WHERE event_date >= DATE '2024-01-01'
  ),
  mapped AS (SELECT period, dt, set_id, item FROM facts CROSS JOIN LATERAL unnest(items) AS i(item)),
  mapped_agg AS (SELECT period, dt, set_id, sum(item) AS n FROM mapped GROUP BY 1, 2, 3),
  branch_a AS (
    SELECT period, dt, set_id, sum(n) AS n FROM (
      SELECT period, dt, set_id, a.n
      FROM all_dates d %6$s LEFT JOIN mapped_agg a USING (period, dt, set_id)
    ) s GROUP BY 1, 2, 3
  ),
  branch_b AS (
    SELECT period, dt, set_id, b.n FROM all_dates d %6$s LEFT JOIN (
      SELECT period, dt, set_id, count(*) AS n FROM facts CROSS JOIN LATERAL unnest(items) AS i(item) GROUP BY 1, 2, 3
    ) b USING (period, dt, set_id)
  ),
  blended AS (
    SELECT %7$s AS period, coalesce(a.dt, b.dt) AS dt, coalesce(a.set_id, b.set_id) AS set_id, a.n, b.n AS m
    FROM branch_a a FULL JOIN branch_b b
      ON a.period = b.period AND a.dt = b.dt AND a.set_id = b.set_id AND a.n IS NOT NULL %8$s
  ),
  windowed AS (SELECT *, lag(m) OVER (PARTITION BY dt, set_id ORDER BY period DESC) AS prior FROM blended)
  SELECT dt, set_id, n, m, prior FROM windowed WHERE period = 'current' %9$s
$q$, grain, step,
     CASE WHEN shape = 'sets' THEN '' ELSE ', 1 AS set_id' END,
     CASE WHEN shape = 'reduced' THEN 'INTERVAL ''0 days''' ELSE 'iv' END,
     CASE WHEN shape = 'sets' THEN 'set_id' ELSE '1' END,
     CASE WHEN shape = 'sets' THEN 'CROSS JOIN sets' ELSE '' END,
     CASE WHEN shape = 'reduced' THEN 'b.period' ELSE 'coalesce(a.period, b.period)' END,
     CASE WHEN shape = 'reduced' THEN 'AND a.dt = DATE ''2025-01-01'' WHERE b.period = ''current''' ELSE '' END,
     CASE WHEN shape = 'filtered' THEN 'AND dt = DATE ''2025-01-01''' ELSE '' END) AS q) stmt
ORDER BY shape, grain;

DROP TABLE multi_spine_facts;
RESET seq_page_cost;
